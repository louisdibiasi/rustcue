//! Reading subtitle files and publishing results without ever leaving half a file.

use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;

#[cfg(windows)]
use crate::console_interrupt::{Publication, check_interrupted};
use crate::errors::*;
#[cfg(windows)]
use crate::windows_replace;

pub fn read_file_to_bytes(path: &Path) -> std::result::Result<Vec<u8>, FileOperationError> {
    const MAX_SUBTITLE_BYTES: u64 = 64 * 1024 * 1024;
    let file = File::open(path).map_err(|source| {
        FileOperationErrorKind::FileOpen {
            path: path.to_path_buf(),
        }
        .with_source(source)
    })?;
    let read_error = |source| {
        FileOperationErrorKind::FileRead {
            path: path.to_path_buf(),
        }
        .with_source(source)
    };
    let meta = file.metadata().map_err(read_error)?;
    let size_error = || std::io::Error::other("subtitle exceeds the 64 MiB size limit");
    if !meta.is_file() {
        return Err(read_error(std::io::Error::other("expected a regular subtitle file")));
    }
    if meta.len() > MAX_SUBTITLE_BYTES {
        return Err(read_error(size_error()));
    }
    let mut data = Vec::with_capacity(meta.len() as usize);
    file.take(MAX_SUBTITLE_BYTES + 1)
        .read_to_end(&mut data)
        .map_err(read_error)?;
    if data.len() as u64 > MAX_SUBTITLE_BYTES {
        return Err(read_error(size_error()));
    }
    Ok(data)
}

pub fn write_data_to_file(path: &Path, d: Vec<u8>) -> std::result::Result<(), FileOperationError> {
    stage_output(path, d, true)
}

/// Publishes a new subtitle without replacing any existing directory entry.
#[doc(hidden)]
pub fn write_new_data_to_file(path: &Path, data: Vec<u8>) -> std::result::Result<(), FileOperationError> {
    stage_output(path, data, false)
}

fn stage_output(path: &Path, d: Vec<u8>, replace: bool) -> std::result::Result<(), FileOperationError> {
    let write_error = |source| {
        FileOperationErrorKind::FileWrite {
            path: path.to_path_buf(),
        }
        .with_source(source)
    };
    let parent = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let parent = parent.canonicalize().map_err(write_error)?;
    let name = path
        .file_name()
        .ok_or_else(|| write_error(std::io::Error::other("expected an output filename")))?;
    let output = parent.join(name);
    let existing = match std::fs::symlink_metadata(&output) {
        Ok(_) if !replace => return Err(write_error(std::io::ErrorKind::AlreadyExists.into())),
        Ok(meta) if meta.is_file() && !meta.permissions().readonly() => Some(meta.permissions()),
        Ok(_) => {
            return Err(write_error(std::io::Error::other(
                "output must be a writable, regular file",
            )));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(write_error(error)),
    };
    #[cfg(windows)]
    let _publication = Publication::start().map_err(write_error)?;
    #[cfg(windows)]
    if existing.is_some() {
        let staged = windows_replace::Replacement::prepare(&output, &d, false).map_err(write_error)?;
        check_interrupted().map_err(write_error)?;
        return staged.install(&output, true).map_err(write_error);
    }
    #[cfg_attr(not(unix), expect(unused_mut))]
    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    if existing.is_none() {
        use std::os::unix::fs::PermissionsExt;
        // The umask reduces this, as for any new file. A replacement stays private until it
        // has the permissions of the file it replaces.
        builder.permissions(std::fs::Permissions::from_mode(0o666));
    }
    let mut file = builder.tempfile_in(parent).map_err(write_error)?;
    file.write_all(&d).map_err(write_error)?;
    if let Some(permissions) = existing {
        file.as_file().set_permissions(permissions).map_err(write_error)?;
    }
    file.as_file().sync_all().map_err(write_error)?;
    #[cfg(windows)]
    check_interrupted().map_err(write_error)?;
    publish_output(file, &output, replace).map_err(write_error)
}

fn publish_output(file: tempfile::NamedTempFile, output: &Path, replace: bool) -> std::io::Result<()> {
    // An existing Windows destination must go through metadata-preserving replacement.
    let result = if replace && cfg!(not(windows)) {
        file.persist(output)
    } else {
        file.persist_noclobber(output)
    };
    result.map(drop).map_err(|error| error.error)
}

#[doc(hidden)]
pub fn file_identity(path: &Path) -> std::io::Result<impl Eq + std::hash::Hash + use<>> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        let file = File::options().access_mode(0).open(path)?;
        windows_replace::identity(&file)
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let metadata = path.metadata()?;
        Ok((metadata.dev(), metadata.ino()))
    }
    #[cfg(not(any(unix, windows)))]
    path.canonicalize()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batch_publication_does_not_replace_a_file_created_while_staging() {
        let scratch = tempfile::tempdir().unwrap();
        let mut stage = tempfile::NamedTempFile::new_in(scratch.path()).unwrap();
        stage.write_all(b"corrected").unwrap();
        let output = scratch.path().join("movie.srt");
        std::fs::write(&output, b"concurrent save").unwrap();
        assert_eq!(
            publish_output(stage, &output, false).unwrap_err().kind(),
            std::io::ErrorKind::AlreadyExists
        );
        assert_eq!(std::fs::read(&output).unwrap(), b"concurrent save");
    }

    #[cfg(windows)]
    #[test]
    fn new_output_does_not_overwrite_a_file_created_while_staging() {
        let scratch = tempfile::tempdir().unwrap();
        let mut stage = tempfile::NamedTempFile::new_in(scratch.path()).unwrap();
        stage.write_all(b"corrected").unwrap();
        let output = scratch.path().join("movie.srt");
        std::fs::write(&output, b"concurrent save").unwrap();
        let error = publish_output(stage, &output, true).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&output).unwrap(), b"concurrent save");
        assert_eq!(std::fs::read_dir(scratch.path()).unwrap().count(), 1);
    }
}
