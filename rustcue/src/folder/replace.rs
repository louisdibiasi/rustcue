//! Replaces a subtitle file only after a backup of it was made.

use std::ffi::OsString;
use std::fs;
use std::io;
#[cfg(not(windows))]
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::Context;
#[cfg(not(windows))]
use tempfile::NamedTempFile;

#[cfg(windows)]
use crate::console_interrupt::{Publication, check_interrupted};
use crate::read_file_to_bytes;
#[cfg(windows)]
pub(super) use crate::windows_replace::move_noreplace;

/// Replaces the content of a file and keeps the file itself as the backup. Returns the path of the
/// backup, or `None` if the file already has this content.
///
/// Another program may save the file at any moment. The original is therefore renamed to the backup
/// name instead of being overwritten, and the new content only takes a name that is free, so no
/// step can erase a version that rustcue has not read. Whenever this is interrupted, the complete
/// previous content exists in `path` or in the backup.
pub(super) fn replace_keeping_backup(path: &Path, original: &[u8], data: &[u8]) -> anyhow::Result<Option<PathBuf>> {
    if original == data {
        return Ok(None);
    }

    replace_file(path, original, data)
        .map(Some)
        .with_context(|| format!("failed to replace '{}'", path.display()))
}

pub(super) fn replace_file(path: &Path, original: &[u8], data: &[u8]) -> anyhow::Result<PathBuf> {
    let metadata = fs::symlink_metadata(path)?;
    anyhow::ensure!(metadata.is_file(), "subtitle is no longer a regular file");
    anyhow::ensure!(!metadata.permissions().readonly(), "subtitle is read-only");
    #[cfg(windows)]
    {
        let destination = parent_folder(path)
            .canonicalize()?
            .join(path.file_name().context("missing subtitle name")?);
        // Keep this alive through the backup, install and any rollback.
        let _publication = Publication::start()?;
        let replacement = crate::windows_replace::Replacement::prepare(&destination, data, true)?;
        let backup = move_to_backup_using(&destination, original, |candidate| {
            check_interrupted()?;
            replacement.back_up(&destination, candidate)
        })?;
        replacement
            .install(&destination, false)
            .map_err(|error| put_back(&backup, &destination, error.into()))?;
        Ok(path.with_file_name(backup.file_name().expect("backup filename")))
    }
    #[cfg(not(windows))]
    {
        let replacement = stage_file(parent_folder(path), data)?;
        replacement.as_file().set_permissions(metadata.permissions())?;
        replacement.as_file().sync_all()?;

        let backup = move_to_backup(path, original)?;
        install(replacement, path, &backup)?;
        Ok(backup)
    }
}

fn parent_folder(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

/// Renames the file to a new backup name. If its content is not `original` it stays where it is.
#[cfg(any(not(windows), test))]
pub(super) fn move_to_backup(path: &Path, original: &[u8]) -> anyhow::Result<PathBuf> {
    move_to_backup_with_hook(path, original, |_| {})
}

#[cfg(not(windows))]
pub(super) fn move_noreplace(source: &Path, destination: &Path) -> io::Result<()> {
    let mut source = tempfile::TempPath::try_from_path(source)?;
    source.disable_cleanup(true);
    source.persist_noclobber(destination).map_err(|error| error.error)
}

#[cfg(any(not(windows), test))]
pub(super) fn move_to_backup_with_hook(path: &Path, original: &[u8], hook: impl Fn(&Path)) -> anyhow::Result<PathBuf> {
    move_to_backup_using(path, original, |candidate| {
        hook(candidate);
        move_noreplace(path, candidate)
    })
}

fn move_to_backup_using(
    path: &Path,
    original: &[u8],
    rename: impl Fn(&Path) -> io::Result<()>,
) -> anyhow::Result<PathBuf> {
    let metadata = fs::symlink_metadata(path)?;
    anyhow::ensure!(metadata.is_file(), "subtitle is no longer a regular file");
    anyhow::ensure!(!metadata.permissions().readonly(), "subtitle is read-only");
    anyhow::ensure!(
        read_file_to_bytes(path)? == original,
        "subtitle changed during synchronization"
    );
    let backup = 'choose: {
        for number in 1_u64.. {
            let suffix = if number == 1 {
                ".bak".to_string()
            } else {
                format!(".bak{number}")
            };
            let candidate = with_suffix(path, &suffix);
            match rename(&candidate) {
                Ok(()) => break 'choose candidate,
                Err(error) => {
                    if error.kind() != io::ErrorKind::AlreadyExists
                        && (error.raw_os_error().is_none() || candidate.symlink_metadata().is_err())
                    {
                        return Err(error.into());
                    }
                }
            }
        }
        unreachable!("ran out of backup file names")
    };
    let verified = (|| -> anyhow::Result<()> {
        #[cfg(unix)]
        fs::File::open(parent_folder(path))?.sync_all()?;
        anyhow::ensure!(
            fs::symlink_metadata(&backup)?.is_file(),
            "subtitle is no longer a regular file"
        );
        anyhow::ensure!(
            read_file_to_bytes(&backup)? == original,
            "subtitle changed before replacement"
        );
        Ok(())
    })();
    match verified {
        Ok(()) => Ok(backup),
        Err(error) => Err(put_back(&backup, path, error)),
    }
}

#[cfg(test)]
pub(super) fn finish_failed_backup_rename(backup: &Path, rename_error: io::Error) -> anyhow::Error {
    match fs::remove_file(backup) {
        Ok(()) => rename_error.into(),
        Err(error) => anyhow::Error::from(rename_error).context(format!(
            "empty backup placeholder '{}' could not be removed ({error})",
            backup.display()
        )),
    }
}

/// Gives the new content its final name, unless another program has saved a file there.
#[cfg(not(windows))]
pub(super) fn install(replacement: NamedTempFile, path: &Path, backup: &Path) -> anyhow::Result<()> {
    replacement
        .persist_noclobber(path)
        .map(drop)
        .map_err(|error| put_back(backup, path, error.error.into()))
}

/// Undoes the rename to the backup name after `error`. A file saved to `path` in the meantime stays,
/// and then so does the backup.
pub(super) fn put_back(backup: &Path, path: &Path, error: anyhow::Error) -> anyhow::Error {
    let restored = move_noreplace(backup, path);
    match restored {
        Ok(()) => error,
        Err(_) if path.symlink_metadata().is_ok() => error.context(format!(
            "another program saved the subtitle at the same time; its version was kept and the one before it is in '{}'",
            backup.display()
        )),
        Err(restore_error) => error.context(format!(
            "the subtitle is now in '{}' and could not be renamed back ({restore_error})",
            backup.display()
        )),
    }
}

#[cfg(not(windows))]
pub(super) fn stage_file(parent: &Path, data: &[u8]) -> io::Result<NamedTempFile> {
    let mut file = tempfile::Builder::new().prefix(".rustcue-").tempfile_in(parent)?;
    file.write_all(data)?;
    Ok(file)
}

pub(super) fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
        let mut name = OsString::from(path);
        name.push(suffix);
        return name.into();
    };
    // Leave room for the suffix on filesystems with a 255-unit filename limit.
    let mut length = suffix.len();
    let mut end = file_name.len();
    for (index, character) in file_name.char_indices() {
        length += if cfg!(windows) {
            character.len_utf16()
        } else {
            character.len_utf8()
        };
        if length > 255 {
            end = index;
            break;
        }
    }
    let mut name = OsString::from(&file_name[..end]);
    name.push(suffix);
    path.with_file_name(name)
}
