//! Stages Windows replacements on the destination volume, with metadata verified before rename.

use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::mem::{offset_of, size_of};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Security::Authorization::*;
use windows_sys::Win32::Security::*;
use windows_sys::Win32::Storage::FileSystem::*;

const SHARE_GUARD: u32 = FILE_SHARE_READ | FILE_SHARE_DELETE;
const DOS_FLAGS: u32 = FILE_ATTRIBUTE_HIDDEN
    | FILE_ATTRIBUTE_SYSTEM
    | FILE_ATTRIBUTE_ARCHIVE
    | FILE_ATTRIBUTE_NOT_CONTENT_INDEXED
    | FILE_ATTRIBUTE_TEMPORARY;
const SECURITY_FIELDS: u32 = OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;
// GetVolumeInformationByHandleW filesystem capability flags.
const PERSISTENT_ACLS: u32 = 0x8;
const NAMED_STREAMS: u32 = 0x40000;

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtSetSecurityObject(file: HANDLE, fields: u32, descriptor: PSECURITY_DESCRIPTOR) -> i32;
    fn RtlNtStatusToDosError(status: i32) -> u32;
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}

fn check(success: i32) -> io::Result<()> {
    if success == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn status(code: u32) -> io::Result<()> {
    if code == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(code as i32))
    }
}

fn metadata_error(message: &str) -> io::Error {
    io::Error::other(format!("cannot preserve Windows subtitle metadata: {message}"))
}

fn with_metadata_context(error: io::Error) -> io::Error {
    metadata_error(&error.to_string())
}

fn get_info<T: Default>(file: &File, class: FILE_INFO_BY_HANDLE_CLASS) -> io::Result<T> {
    let mut info = T::default();
    // Each caller supplies the structure corresponding to the information class.
    check(unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            class,
            (&mut info as *mut T).cast(),
            size_of::<T>() as u32,
        )
    })?;
    Ok(info)
}

fn volume_capabilities(file: &File) -> io::Result<u32> {
    let mut flags = 0;
    let handle = file.as_raw_handle();
    if unsafe {
        GetVolumeInformationByHandleW(handle, null_mut(), 0, null_mut(), null_mut(), &mut flags, null_mut(), 0)
    } != 0
    {
        return Ok(flags);
    }
    // Some SMB providers do not expose the Win32 volume management call. Query the
    // file system attributes of the same open file (SMB2 QUERY_INFO on a share).
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtQueryVolumeInformationFile(
            file: HANDLE,
            status: *mut usize,
            info: *mut u32,
            length: u32,
            class: i32,
        ) -> i32;
    }
    const FILE_FS_ATTRIBUTE_INFORMATION: i32 = 5;
    // IO_STATUS_BLOCK is two pointer-sized slots. The first field of
    // FILE_FS_ATTRIBUTE_INFORMATION is the flags; allow space for the file system name.
    let mut io_status = [0_usize; 2];
    let mut response = [0_u32; 256];
    let result = unsafe {
        NtQueryVolumeInformationFile(
            handle,
            io_status.as_mut_ptr(),
            response.as_mut_ptr(),
            size_of_val(&response) as u32,
            FILE_FS_ATTRIBUTE_INFORMATION,
        )
    };
    if result != 0 {
        status(unsafe { RtlNtStatusToDosError(result) })?;
        return Err(io::Error::other("volume attribute query did not complete"));
    }
    if io_status[1] < 3 * size_of::<u32>() {
        return Err(io::Error::other("volume attribute query returned incomplete data"));
    }
    Ok(response[0])
}

#[derive(PartialEq, Eq)]
enum Identity {
    Extended(u64, [u8; 16]),
    Legacy(u32, u32, u32),
}

fn identity(file: &File) -> io::Result<Identity> {
    match get_info::<FILE_ID_INFO>(file, FileIdInfo) {
        Ok(info) if info.FileId.Identifier != [0; 16] => {
            Ok(Identity::Extended(info.VolumeSerialNumber, info.FileId.Identifier))
        }
        Ok(_) => legacy_identity(file),
        Err(error) if unsupported(&error) => legacy_identity(file),
        Err(error) => Err(error),
    }
}

fn legacy_identity(file: &File) -> io::Result<Identity> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    check(unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) })?;
    if (info.nFileIndexHigh, info.nFileIndexLow) == (0, 0) {
        return Err(metadata_error("the filesystem did not report a file identity"));
    }
    Ok(Identity::Legacy(
        info.dwVolumeSerialNumber,
        info.nFileIndexHigh,
        info.nFileIndexLow,
    ))
}

fn unsupported(error: &io::Error) -> bool {
    matches!(
        error.raw_os_error().map(|code| code as u32),
        Some(
            ERROR_INVALID_FUNCTION
                | ERROR_NOT_SUPPORTED
                | ERROR_INVALID_PARAMETER
                | ERROR_INVALID_LEVEL
                | ERROR_CALL_NOT_IMPLEMENTED
        )
    )
}

fn attributes(file: &File) -> io::Result<u32> {
    let attributes = get_info::<FILE_ATTRIBUTE_TAG_INFO>(file, FileAttributeTagInfo)
        .map(|info| info.FileAttributes)
        .or_else(|error| {
            if unsupported(&error) {
                file.metadata().map(|metadata| metadata.file_attributes())
            } else {
                Err(error)
            }
        })?;
    if unsafe { GetFileType(file.as_raw_handle()) } != FILE_TYPE_DISK
        || attributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_READONLY) != 0
    {
        return Err(metadata_error(
            "expected a writable regular file without a reparse point",
        ));
    }
    if attributes & !(DOS_FLAGS | FILE_ATTRIBUTE_NORMAL) != 0 {
        return Err(metadata_error(
            "unsupported file attributes (such as encryption, compression or offline data)",
        ));
    }
    Ok(attributes & DOS_FLAGS)
}

fn set_attributes(file: &File, flags: u32) -> io::Result<()> {
    let basic = FILE_BASIC_INFO {
        FileAttributes: if flags == 0 { FILE_ATTRIBUTE_NORMAL } else { flags },
        ..Default::default()
    };
    check(unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileBasicInfo,
            (&basic as *const FILE_BASIC_INFO).cast(),
            size_of::<FILE_BASIC_INFO>() as u32,
        )
    })
}

#[derive(Default)]
struct Descriptor(PSECURITY_DESCRIPTOR);

impl Drop for Descriptor {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // Both descriptor-producing APIs allocate with LocalAlloc.
            unsafe { LocalFree(self.0) };
        }
    }
}

struct Security {
    _descriptor: Descriptor,
    owner: PSID,
    group: PSID,
    dacl: *mut ACL,
    control: u16,
}

impl Security {
    fn read(file: &File) -> io::Result<Self> {
        let mut descriptor = Descriptor::default();
        let (mut owner, mut group, mut dacl) = (null_mut(), null_mut(), null_mut());
        let (mut control, mut revision) = (0, 0);
        unsafe {
            status(GetSecurityInfo(
                file.as_raw_handle(),
                SE_FILE_OBJECT,
                SECURITY_FIELDS,
                &mut owner,
                &mut group,
                &mut dacl,
                null_mut(),
                &mut descriptor.0,
            ))?;
            check(GetSecurityDescriptorControl(descriptor.0, &mut control, &mut revision))?;
        }
        Ok(Self {
            _descriptor: descriptor,
            owner,
            group,
            dacl,
            control,
        })
    }

    fn apply(&self, file: &File) -> io::Result<()> {
        let stage = Self::read(file)?;
        let mut fields = DACL_SECURITY_INFORMATION
            | if self.control & SE_DACL_PROTECTED != 0 {
                PROTECTED_DACL_SECURITY_INFORMATION
            } else {
                UNPROTECTED_DACL_SECURITY_INFORMATION
            };
        if !same_sid(self.owner, stage.owner) {
            fields |= OWNER_SECURITY_INFORMATION;
        }
        if !same_sid(self.group, stage.group) {
            fields |= GROUP_SECURITY_INFORMATION;
        }
        if !self.matches(&stage)? {
            // The stage's handle retained WRITE_DAC and WRITE_OWNER at creation.
            status(unsafe {
                SetSecurityInfo(
                    file.as_raw_handle(),
                    SE_FILE_OBJECT,
                    fields,
                    self.owner,
                    self.group,
                    self.dacl,
                    null(),
                )
            })?;
        }
        let actual = Self::read(file)?;
        if self.control & SE_DACL_AUTO_INHERITED != actual.control & SE_DACL_AUTO_INHERITED {
            // SetSecurityInfo can set AUTO_INHERITED even when the original only
            // records inherited ACEs. Apply the saved descriptor to the open stage
            // so a directory rename cannot redirect the ACL update.
            let result = unsafe { NtSetSecurityObject(file.as_raw_handle(), fields, self._descriptor.0) };
            status(unsafe { RtlNtStatusToDosError(result) })?;
        }
        if !self.matches(&Self::read(file)?)? {
            return Err(io::Error::other(
                "the staged owner, group or DACL differs from the destination",
            ));
        }
        Ok(())
    }

    fn matches(&self, other: &Self) -> io::Result<bool> {
        const DACL_STATE: u16 = SE_DACL_PRESENT | SE_DACL_PROTECTED | SE_DACL_AUTO_INHERITED;
        Ok(same_sid(self.owner, other.owner)
            && same_sid(self.group, other.group)
            && self.control & DACL_STATE == other.control & DACL_STATE
            && self.aces()? == other.aces()?)
    }

    fn aces(&self) -> io::Result<Option<&[u8]>> {
        acl_aces(self.dacl, &self._descriptor)
    }
}

fn acl_aces(acl: *mut ACL, _owner: &Descriptor) -> io::Result<Option<&[u8]>> {
    if acl.is_null() {
        return Ok(None);
    }
    let mut info = ACL_SIZE_INFORMATION::default();
    unsafe {
        check(GetAclInformation(
            acl,
            (&mut info as *mut ACL_SIZE_INFORMATION).cast(),
            size_of::<ACL_SIZE_INFORMATION>() as u32,
            AclSizeInformation,
        ))?;
        // Ignore unused ACL padding; compare the ordered ACEs including their inherited flags.
        let start = acl.add(1).cast::<u8>();
        Ok(Some(std::slice::from_raw_parts(
            start,
            info.AclBytesInUse as usize - size_of::<ACL>(),
        )))
    }
}

fn same_sid(first: PSID, second: PSID) -> bool {
    if first.is_null() || second.is_null() {
        first == second
    } else {
        unsafe { EqualSid(first, second) != 0 }
    }
}

struct FindStream(HANDLE);

impl Drop for FindStream {
    fn drop(&mut self) {
        unsafe { FindClose(self.0) };
    }
}

fn streams(path: &Path) -> io::Result<Vec<(OsString, u64)>> {
    let mut data = WIN32_FIND_STREAM_DATA::default();
    let first = unsafe {
        FindFirstStreamW(
            wide(path).as_ptr(),
            FindStreamInfoStandard,
            (&mut data as *mut WIN32_FIND_STREAM_DATA).cast(),
            0,
        )
    };
    let ended = |error: &io::Error| error.raw_os_error() == Some(ERROR_HANDLE_EOF as i32);
    if first == INVALID_HANDLE_VALUE {
        let error = io::Error::last_os_error();
        return if ended(&error) { Ok(Vec::new()) } else { Err(error) };
    }
    let find = FindStream(first);
    let mut result = Vec::new();
    loop {
        let end = data
            .cStreamName
            .iter()
            .position(|&unit| unit == 0)
            .ok_or_else(|| io::Error::other("unterminated Windows stream name"))?;
        let name = OsString::from_wide(&data.cStreamName[..end]);
        if name != "::$DATA" {
            if !name.as_encoded_bytes().ends_with(b":$DATA") || !name.as_encoded_bytes().starts_with(b":") {
                return Err(io::Error::other("unsupported Windows stream type"));
            }
            result.push((name, data.StreamSize as u64));
        }
        if let Err(error) = check(unsafe { FindNextStreamW(find.0, (&mut data as *mut WIN32_FIND_STREAM_DATA).cast()) })
        {
            if ended(&error) {
                break;
            }
            return Err(error);
        }
    }
    result.sort_unstable();
    Ok(result)
}

fn stream_path(path: &Path, name: &OsString) -> PathBuf {
    let mut result = path.as_os_str().to_owned();
    result.push(name);
    result.into()
}

fn open_target(path: &Path, access: u32) -> io::Result<File> {
    OpenOptions::new()
        .access_mode(access)
        .share_mode(SHARE_GUARD)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

pub(crate) struct Replacement {
    file: File,
    original: Option<File>,
    original_id: Identity,
    original_flags: u32,
    original_security: Option<Security>,
    stream_inventory: Option<Vec<(OsString, u64)>>,
    installed: bool,
    // Keep ADS readers open against writers until publication.
    _stream_guards: Vec<File>,
}

impl Replacement {
    pub(crate) fn prepare(path: &Path, data: &[u8], backup: bool) -> io::Result<Self> {
        Self::stage(path, data, backup).map_err(with_metadata_context)
    }

    fn stage(path: &Path, data: &[u8], backup: bool) -> io::Result<Self> {
        // FILE_READ_DATA participates in sharing checks, so the guard excludes writers.
        // READ_CONTROL is not needed on volumes which advertise no persistent ACL support.
        let access = FILE_READ_DATA | FILE_READ_ATTRIBUTES | if backup { DELETE } else { 0 };
        let original = open_target(path, access)?;
        let original_id = identity(&original)?;
        let flags = attributes(&original)?;
        // FileRenameInformation sets Archive on data files, even on a metadata-only
        // handle. Refuse before staging or moving the original if it would change.
        if flags & FILE_ATTRIBUTE_ARCHIVE == 0 {
            return Err(io::Error::other(
                "Windows rename sets the Archive attribute, but the destination has it cleared",
            ));
        }
        let capabilities = volume_capabilities(&original)?;
        let persistent_acls = capabilities & PERSISTENT_ACLS != 0;
        let original = if persistent_acls {
            let secured = open_target(path, access | READ_CONTROL)?;
            if identity(&secured)? != original_id {
                return Err(io::Error::other("destination changed while opening"));
            }
            secured
        } else {
            original
        };

        let security = persistent_acls.then(|| Security::read(&original)).transpose()?;
        let mut restrictive = Descriptor::default();
        if persistent_acls {
            let sddl: Vec<u16> = "D:P(A;;FA;;;OW)\0".encode_utf16().collect();
            check(unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), 1, &mut restrictive.0, null_mut())
            })?;
        }
        let parent = path
            .parent()
            .ok_or_else(|| io::Error::other("destination has no parent directory"))?;
        let stage = tempfile::Builder::new().prefix(".rustcue-").make_in(parent, |name| {
            let options = SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: restrictive.0,
                bInheritHandle: 0,
            };
            let access = FILE_WRITE_ATTRIBUTES
                | FILE_READ_ATTRIBUTES
                | DELETE
                | if persistent_acls {
                    READ_CONTROL | WRITE_DAC | WRITE_OWNER
                } else {
                    0
                };
            // CREATE_NEW establishes both exclusive ownership of the name and the DACL.
            let handle = unsafe {
                CreateFileW(
                    wide(name).as_ptr(),
                    access,
                    FILE_SHARE_READ | FILE_SHARE_WRITE,
                    if persistent_acls { &options } else { null() },
                    CREATE_NEW,
                    FILE_ATTRIBUTE_NORMAL,
                    null_mut(),
                )
            };
            if handle == INVALID_HANDLE_VALUE {
                Err(io::Error::last_os_error())
            } else {
                Ok(unsafe { File::from_raw_handle(handle) })
            }
        })?;
        let (file, mut stage_path) = stage.into_parts();
        stage_path.disable_cleanup(true);
        let mut replacement = Self {
            file,
            original: Some(original),
            original_id,
            original_flags: flags,
            original_security: security,
            stream_inventory: None,
            installed: false,
            _stream_guards: Vec::new(),
        };
        if persistent_acls {
            let stage_security = Security::read(&replacement.file)?;
            let (mut present, mut defaulted, mut acl) = (0, 0, null_mut());
            check(unsafe { GetSecurityDescriptorDacl(restrictive.0, &mut present, &mut acl, &mut defaulted) })?;
            if stage_security.control & SE_DACL_PROTECTED == 0 || stage_security.aces()? != acl_aces(acl, &restrictive)?
            {
                return Err(io::Error::other(
                    "the filesystem did not protect the staging file at creation",
                ));
            }
        }
        replacement.check_identity(path)?;
        if capabilities & NAMED_STREAMS != 0 {
            replacement.copy_streams(path, &stage_path)?;
        }
        {
            // A data handle can set Archive when closed. Close every writer before
            // restoring the original flags, and publish using the metadata handle.
            let mut writer = OpenOptions::new()
                .write(true)
                .share_mode(SHARE_GUARD)
                .open(&stage_path)?;
            if identity(&writer)? != identity(&replacement.file)? {
                return Err(io::Error::other("staging file identity changed"));
            }
            writer.write_all(data)?;
            writer.sync_all()?;
        }
        set_attributes(&replacement.file, flags)?;
        if let Some(security) = &replacement.original_security {
            security.apply(&replacement.file)?;
        }
        if attributes(&replacement.file)? != flags {
            return Err(io::Error::other(
                "the staged DOS attributes differ from the destination",
            ));
        }
        Ok(replacement)
    }

    fn copy_streams(&mut self, source: &Path, stage: &Path) -> io::Result<()> {
        let inventory = streams(source)?;
        self.check_identity(source)?;
        let stage_id = identity(&self.file)?;
        for (name, size) in &inventory {
            let mut reader = OpenOptions::new()
                .read(true)
                .share_mode(SHARE_GUARD)
                .open(stream_path(source, name))?;
            if identity(&reader)? != self.original_id {
                return Err(io::Error::other("source stream identity changed"));
            }
            let mut writer = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(stream_path(stage, name))?;
            if identity(&writer)? != stage_id || io::copy(&mut reader, &mut writer)? != *size {
                return Err(io::Error::other("a named stream changed while staging"));
            }
            writer.sync_all()?;
            self._stream_guards.push(reader);
        }
        self.check_identity(source)?;
        if streams(source)? != inventory || streams(stage)? != inventory {
            return Err(io::Error::other("the staged named streams differ from the destination"));
        }
        self.stream_inventory = Some(inventory);
        self.check_identity(source)
    }

    fn check_identity(&self, path: &Path) -> io::Result<()> {
        // This handle does not request data access; the original guard supplies it.
        let current = open_target(path, FILE_READ_ATTRIBUTES)?;
        if identity(&current)? != self.original_id || attributes(&current)? != self.original_flags {
            return Err(metadata_error("the destination changed during synchronization"));
        }
        Ok(())
    }

    fn verify_original(&self, path: &Path) -> io::Result<()> {
        let original = self.original.as_ref().expect("original guard held until installation");
        self.check_identity(path)?;
        if let Some(security) = &self.original_security
            && !security.matches(&Security::read(original)?)?
        {
            return Err(io::Error::other(
                "the destination security descriptor changed while staging",
            ));
        }
        if let Some(inventory) = &self.stream_inventory
            && &streams(path)? != inventory
        {
            return Err(io::Error::other(
                "the destination stream inventory changed while staging",
            ));
        }
        self.check_identity(path)
    }

    pub(crate) fn back_up(&self, path: &Path, backup: &Path) -> io::Result<()> {
        self.verify_original(path).map_err(with_metadata_context)?;
        rename(
            self.original.as_ref().expect("original guard"),
            backup,
            FileRenameInfo,
            0,
        )
    }

    pub(crate) fn install(mut self, path: &Path, replace: bool) -> io::Result<()> {
        if replace {
            self.verify_original(path).map_err(with_metadata_context)?;
            let result = rename(&self.file, path, FileRenameInfoEx, 3); // REPLACE_IF_EXISTS | POSIX_SEMANTICS
            match result {
                Ok(()) => {
                    self.installed = true;
                    return Ok(());
                }
                Err(error)
                    if unsupported(&error)
                        || matches!(
                            error.raw_os_error().map(|code| code as u32),
                            Some(ERROR_SHARING_VIOLATION | ERROR_ACCESS_DENIED)
                        ) => {}
                Err(error) => return Err(error),
            }
            // Older providers can require all destination handles to close before replacement.
            self.check_identity(path)?;
            self._stream_guards.clear();
            drop(self.original.take());
        }
        rename(&self.file, path, FileRenameInfo, u32::from(replace))?;
        self.installed = true;
        Ok(())
    }

    fn delete_stage(&self) -> io::Result<()> {
        let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
        let delete = || {
            // Use the retained DELETE access even if the cloned DACL denies reopening.
            check(unsafe {
                SetFileInformationByHandle(
                    self.file.as_raw_handle(),
                    FileDispositionInfo,
                    (&disposition as *const FILE_DISPOSITION_INFO).cast(),
                    size_of::<FILE_DISPOSITION_INFO>() as u32,
                )
            })
        };
        if let Err(error) = delete() {
            let flags = self.file.metadata()?.file_attributes();
            if flags & FILE_ATTRIBUTE_READONLY == 0 {
                return Err(error);
            }
            set_attributes(&self.file, flags & !FILE_ATTRIBUTE_READONLY)?;
            delete()?;
        }
        Ok(())
    }
}

impl Drop for Replacement {
    fn drop(&mut self) {
        if !self.installed
            && let Err(error) = self.delete_stage()
        {
            crate::log_stderr(format_args!("warn: could not remove the staged subtitle: {error}"));
        }
    }
}

fn rename(file: &File, path: &Path, class: FILE_INFO_BY_HANDLE_CLASS, flags: u32) -> io::Result<()> {
    let name = wide(path);
    let start = offset_of!(FILE_RENAME_INFO, FileName);
    let len = (start + name.len() * size_of::<u16>()).max(size_of::<FILE_RENAME_INFO>());
    // Vec<usize> guarantees the alignment of FILE_RENAME_INFO, which has a HANDLE.
    let mut buffer = vec![0_usize; len.div_ceil(size_of::<usize>())];
    let info = buffer.as_mut_ptr().cast::<FILE_RENAME_INFO>();
    unsafe {
        (*info).Anonymous.Flags = flags;
        (*info).FileNameLength = ((name.len() - 1) * size_of::<u16>()) as u32;
        std::ptr::copy_nonoverlapping(
            name.as_ptr(),
            buffer.as_mut_ptr().cast::<u8>().add(start).cast(),
            name.len(),
        );
        check(SetFileInformationByHandle(
            file.as_raw_handle(),
            class,
            info.cast(),
            len as u32,
        ))
    }
}

pub(crate) fn move_noreplace(source: &Path, destination: &Path) -> io::Result<()> {
    check(unsafe { MoveFileW(wide(source).as_ptr(), wide(destination).as_ptr()) })
}

#[cfg(test)]
#[test]
fn abandoned_stage_is_removed_even_if_it_becomes_read_only() {
    let scratch = tempfile::tempdir().unwrap();
    let path = scratch.path().canonicalize().unwrap().join("movie.srt");
    std::fs::write(&path, b"original").unwrap();
    let staged = Replacement::prepare(&path, b"updated", false).unwrap();
    let mut permissions = staged.file.metadata().unwrap().permissions();
    permissions.set_readonly(true);
    staged.file.set_permissions(permissions).unwrap();
    drop(staged);
    assert_eq!(std::fs::read(&path).unwrap(), b"original");
    assert_eq!(std::fs::read_dir(scratch.path()).unwrap().count(), 1);
}
