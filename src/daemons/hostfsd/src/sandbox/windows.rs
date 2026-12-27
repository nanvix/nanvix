// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Windows lookups relative to pinned directory handles.
//!
//! Names are opened with `NtCreateFile()` relative to the handle of their directory, so the system
//! parses no path and follows no reparse point on the way to an entry.

use ::std::{
    ffi::{
        OsStr,
        OsString,
        c_void,
    },
    fs::{
        File,
        OpenOptions,
    },
    io::{
        self,
        ErrorKind,
    },
    mem,
    os::windows::{
        ffi::{
            OsStrExt,
            OsStringExt,
        },
        fs::OpenOptionsExt,
        io::{
            AsRawHandle,
            FromRawHandle,
            OwnedHandle,
        },
    },
    path::{
        Component,
        Path,
        PathBuf,
        Prefix,
    },
    ptr,
};
use ::windows_sys::{
    Wdk::{
        Foundation::OBJECT_ATTRIBUTES,
        Storage::FileSystem::{
            FILE_CREATE,
            FILE_DIRECTORY_FILE,
            FILE_DISPOSITION_DELETE,
            FILE_DISPOSITION_IGNORE_READONLY_ATTRIBUTE,
            FILE_DISPOSITION_INFORMATION,
            FILE_DISPOSITION_INFORMATION_EX,
            FILE_DISPOSITION_POSIX_SEMANTICS,
            FILE_INFORMATION_CLASS,
            FILE_NON_DIRECTORY_FILE,
            FILE_OPEN,
            FILE_OPEN_REPARSE_POINT,
            FILE_RENAME_INFORMATION,
            FILE_RENAME_INFORMATION_0,
            FILE_RENAME_POSIX_SEMANTICS,
            FILE_RENAME_REPLACE_IF_EXISTS,
            FILE_SYNCHRONOUS_IO_NONALERT,
            FileDispositionInformation,
            FileDispositionInformationEx,
            FileIdBothDirectoryInformation,
            FileLinkInformation,
            FileRenameInformation,
            FileRenameInformationEx,
            NtCreateFile,
            NtQueryDirectoryFile,
            NtSetInformationFile,
            SYMLINK_FLAG_RELATIVE,
        },
    },
    Win32::{
        Foundation::{
            ERROR_ACCESS_DENIED,
            ERROR_INVALID_FUNCTION,
            ERROR_INVALID_PARAMETER,
            ERROR_NO_MORE_FILES,
            ERROR_NOT_SUPPORTED,
            HANDLE,
            LUID,
            OBJ_CASE_INSENSITIVE,
            OBJ_DONT_REPARSE,
            RtlNtStatusToDosError,
            TRUE,
            UNICODE_STRING,
        },
        Globalization::{
            CSTR_EQUAL,
            CompareStringOrdinal,
        },
        Security::{
            AdjustTokenPrivileges,
            ImpersonateSelf,
            LUID_AND_ATTRIBUTES,
            LookupPrivilegeValueW,
            RevertToSelf,
            SE_CREATE_SYMBOLIC_LINK_NAME,
            SE_PRIVILEGE_ENABLED,
            SecurityImpersonation,
            TOKEN_ADJUST_PRIVILEGES,
            TOKEN_PRIVILEGES,
        },
        Storage::FileSystem::{
            DELETE,
            FILE_ATTRIBUTE_DIRECTORY,
            FILE_ATTRIBUTE_NORMAL,
            FILE_ATTRIBUTE_REPARSE_POINT,
            FILE_FLAG_BACKUP_SEMANTICS,
            FILE_ID_128,
            FILE_ID_BOTH_DIR_INFO,
            FILE_ID_INFO,
            FILE_INFO_BY_HANDLE_CLASS,
            FILE_LIST_DIRECTORY,
            FILE_READ_ATTRIBUTES,
            FILE_SHARE_DELETE,
            FILE_SHARE_READ,
            FILE_SHARE_WRITE,
            FILE_WRITE_ATTRIBUTES,
            FILE_WRITE_DATA,
            FileIdBothDirectoryInfo,
            FileIdBothDirectoryRestartInfo,
            FileIdInfo,
            GetFileInformationByHandleEx,
            GetFinalPathNameByHandleW,
            GetFullPathNameW,
            MAXIMUM_REPARSE_DATA_BUFFER_SIZE,
            SYNCHRONIZE,
        },
        System::{
            IO::{
                DeviceIoControl,
                IO_STATUS_BLOCK,
            },
            Ioctl::{
                FSCTL_GET_REPARSE_POINT,
                FSCTL_SET_REPARSE_POINT,
            },
            SystemServices::{
                IO_REPARSE_TAG_MOUNT_POINT,
                IO_REPARSE_TAG_SYMLINK,
            },
            Threading::{
                GetCurrentThread,
                OpenThreadToken,
            },
        },
    },
};

/// Byte offsets in a reparse data buffer: the substitute name's offset and length fields, the
/// symbolic-link flags, and the path buffers of symbolic links and mount points (junctions).
const SUBSTITUTE_NAME_OFFSET: usize = 8;
const SUBSTITUTE_NAME_LENGTH: usize = 10;
const SYMLINK_FLAGS_OFFSET: usize = 16;
const SYMLINK_PATH_OFFSET: usize = 20;
const MOUNT_POINT_PATH_OFFSET: usize = 16;

/// Length of the reparse data buffer header: the tag, the data length, and a reserved field.
const REPARSE_HEADER_LENGTH: usize = 8;

/// The reparse tag bit of name surrogates, such as symbolic links and junctions.
const NAME_SURROGATE: u64 = 0x2000_0000;

/// Buffer size for one batch of directory entries.
const DIRECTORY_BUFFER_SIZE: usize = 64 * 1024;

/// Buffer size for the record of one directory entry, whose name has at most 255 characters.
const RECORD_BUFFER_SIZE: usize = 1024;

/// The characters that make a name a pattern of names in a directory query, which no name holds.
const WILDCARDS: [u16; 5] = [
    b'*' as u16,
    b'?' as u16,
    b'<' as u16,
    b'>' as u16,
    b'"' as u16,
];

/// The legacy path limit, terminating NUL included, above which `std::fs::read_link()` keeps the
/// verbatim prefix of a target.
const LEGACY_MAX_PATH: usize = 260;

/// The NT object-manager prefix of an absolute reparse target (`\??\`).
const NT_PREFIX: [u16; 4] = [b'\\' as u16, b'?' as u16, b'?' as u16, b'\\' as u16];

/// The NT name of the UNC provider, after [`NT_PREFIX`] (`UNC\`).
const UNC: [u16; 4] = [b'U' as u16, b'N' as u16, b'C' as u16, b'\\' as u16];

/// Sharing that lets other users of an entry keep reading, writing, renaming, and deleting it.
const SHARE_ALL: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;

/// Opens the root directory that later lookups start from.
pub(super) fn open_root(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
}

/// Returns the current path of the directory that `dir` refers to, which follows it if it moves.
pub(super) fn current_path(dir: &File) -> io::Result<PathBuf> {
    let mut path: Vec<u16> = Vec::new();
    loop {
        // SAFETY: the buffer is valid for its length, and `dir` is an open handle.
        let length: usize = unsafe {
            GetFinalPathNameByHandleW(dir.as_raw_handle(), path.as_mut_ptr(), path.len() as u32, 0)
        } as usize;
        match length {
            0 => return Err(io::Error::last_os_error()),
            // On success, the length excludes the terminating NUL.
            length if length < path.len() => {
                return Ok(PathBuf::from(OsString::from_wide(&path[..length])));
            },
            // The buffer is too small, and the length counts the NUL.
            length => path.resize(length, 0),
        }
    }
}

/// Opens the entry `name` of `dir` without following it, so a link or junction yields itself.
pub(super) fn open_entry(dir: &File, name: &OsStr) -> io::Result<File> {
    create(dir, Some(name), 0, FILE_OPEN, FILE_OPEN_REPARSE_POINT)
}

/// Returns the names under which `dir` lists the entry that `name` reaches, its long name and its
/// short name, which is empty if it has none, or `None` if `dir` lists no such entry. The records
/// of the directory tell, so the entry itself is not opened.
pub(super) fn listed_names(dir: &File, name: &OsStr) -> io::Result<Option<(OsString, OsString)>> {
    let mut pattern: Vec<u16> = entry_name(name)?;
    if pattern.iter().any(|unit| WILDCARDS.contains(unit)) {
        return Ok(None);
    }
    let length: u16 = u16::try_from(pattern.len() * mem::size_of::<u16>())
        .map_err(|_| io::Error::from(ErrorKind::InvalidInput))?;
    let pattern: UNICODE_STRING = UNICODE_STRING {
        Length: length,
        MaximumLength: length,
        Buffer: pattern.as_mut_ptr(),
    };
    // A handle keeps the pattern of its first query, so each lookup lists through one of its own.
    let listing: File = create(dir, None, FILE_LIST_DIRECTORY, FILE_OPEN, FILE_DIRECTORY_FILE)?;
    // `u64` elements align the record that the system writes.
    let mut buffer: Vec<u64> = vec![0; RECORD_BUFFER_SIZE / mem::size_of::<u64>()];
    let mut status_block: IO_STATUS_BLOCK = IO_STATUS_BLOCK::default();
    // SAFETY: every pointer refers to a live local, and `listing` is an open directory handle.
    let status: i32 = unsafe {
        NtQueryDirectoryFile(
            listing.as_raw_handle(),
            ptr::null_mut(),
            None,
            ptr::null(),
            &mut status_block,
            buffer.as_mut_ptr().cast(),
            RECORD_BUFFER_SIZE as u32,
            FileIdBothDirectoryInformation,
            1,
            &pattern,
            1,
        )
    };
    if status < 0 {
        let error: io::Error = nt_error(status);
        if error.kind() == ErrorKind::NotFound
            || error.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32)
        {
            return Ok(None);
        }
        return Err(error);
    }
    // SAFETY: the buffer is initialized, and any byte pattern is a valid `u8`.
    let bytes: &[u8] =
        unsafe { ::std::slice::from_raw_parts(buffer.as_ptr().cast(), RECORD_BUFFER_SIZE) };
    let record: Record = read_record(bytes, 0)?;
    Ok(Some((record.name, record.short)))
}

/// Opens or creates the entry `name` of `dir` with `NtCreateFile()`, or, without a name, opens the
/// object that `dir` refers to again, which need not be a directory.
///
/// The name is relative to `dir`, so the system parses no path above it; whether the entry is
/// followed if it is a reparse point depends on `options`. Without a name, the system follows no
/// link or junction, even one that a host process made of the object in place: the open fails with
/// `ERROR_INVALID_REPARSE_DATA`, or, as `OBJ_DONT_REPARSE` guarantees, with
/// `ERROR_REPARSE_POINT_ENCOUNTERED`. A file system filter still handles its own reparse point.
pub(super) fn create(
    dir: &File,
    name: Option<&OsStr>,
    access: u32,
    disposition: u32,
    options: u32,
) -> io::Result<File> {
    let reparse: u32 = if name.is_none() { OBJ_DONT_REPARSE } else { 0 };
    let name: &OsStr = name.unwrap_or_default();
    let mut name: Vec<u16> = if name.is_empty() {
        Vec::new()
    } else {
        entry_name(name)?
    };
    let length: u16 = u16::try_from(name.len() * mem::size_of::<u16>())
        .map_err(|_| io::Error::from(ErrorKind::InvalidInput))?;
    let object_name: UNICODE_STRING = UNICODE_STRING {
        Length: length,
        MaximumLength: length,
        Buffer: name.as_mut_ptr(),
    };
    let attributes: OBJECT_ATTRIBUTES = OBJECT_ATTRIBUTES {
        Length: mem::size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: dir.as_raw_handle(),
        ObjectName: &object_name,
        Attributes: OBJ_CASE_INSENSITIVE | reparse,
        SecurityDescriptor: ptr::null(),
        SecurityQualityOfService: ptr::null(),
    };
    let mut status_block: IO_STATUS_BLOCK = IO_STATUS_BLOCK::default();
    let mut handle: HANDLE = ptr::null_mut();
    // SAFETY: every pointer refers to a live local, and `dir` is an open directory handle.
    let status: i32 = unsafe {
        NtCreateFile(
            &mut handle,
            access | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            &attributes,
            &mut status_block,
            ptr::null(),
            FILE_ATTRIBUTE_NORMAL,
            SHARE_ALL,
            disposition,
            options | FILE_SYNCHRONOUS_IO_NONALERT,
            ptr::null(),
            0,
        )
    };
    if status < 0 {
        return Err(nt_error(status));
    }
    // SAFETY: the call succeeded, so `handle` is a new handle that the `File` now owns.
    Ok(unsafe { File::from_raw_handle(handle) })
}

/// Converts a single name to UTF-16 for a lookup relative to a directory.
fn entry_name(name: &OsStr) -> io::Result<Vec<u16>> {
    // The walk passes single names only; anything else would let the system parse a path.
    if name.is_empty()
        || name.encode_wide().any(|unit| unit == u16::from(b'\\'))
        || name == "."
        || name == ".."
    {
        return Err(ErrorKind::InvalidInput.into());
    }
    Ok(name.encode_wide().collect())
}

/// Converts an `NTSTATUS` failure to the Win32 error that it maps to.
fn nt_error(status: i32) -> io::Error {
    // SAFETY: the conversion only reads its argument.
    let error: u32 = unsafe { RtlNtStatusToDosError(status) };
    io::Error::from_raw_os_error(error as i32)
}

/// Sets information of class `class`, at `info` and `length` bytes long, on `file`.
fn set_information(
    file: &File,
    class: FILE_INFORMATION_CLASS,
    info: *const c_void,
    length: usize,
) -> io::Result<()> {
    let mut status_block: IO_STATUS_BLOCK = IO_STATUS_BLOCK::default();
    // SAFETY: the caller passes `length` valid bytes at `info`, and `file` is an open handle.
    let status: i32 = unsafe {
        NtSetInformationFile(file.as_raw_handle(), &mut status_block, info, length as u32, class)
    };
    if status < 0 {
        return Err(nt_error(status));
    }
    Ok(())
}

/// Whether a failure means that the file system does not support a newer information class.
fn unsupported(error: &io::Error) -> bool {
    error.raw_os_error().is_some_and(|code| {
        [
            ERROR_INVALID_PARAMETER,
            ERROR_NOT_SUPPORTED,
            ERROR_INVALID_FUNCTION,
        ]
        .contains(&(code as u32))
    })
}

/// Deletes the entry that `file` refers to, with POSIX semantics, which remove its name at once,
/// where the file system supports them, as `std::fs` does.
fn delete(file: &File, ignore_readonly: bool) -> io::Result<()> {
    let mut flags: u32 = FILE_DISPOSITION_DELETE | FILE_DISPOSITION_POSIX_SEMANTICS;
    if ignore_readonly {
        flags |= FILE_DISPOSITION_IGNORE_READONLY_ATTRIBUTE;
    }
    let info: FILE_DISPOSITION_INFORMATION_EX = FILE_DISPOSITION_INFORMATION_EX { Flags: flags };
    let class: FILE_INFORMATION_CLASS = FileDispositionInformationEx;
    match set_information(file, class, (&raw const info).cast(), mem::size_of_val(&info)) {
        Err(error) if unsupported(&error) => {
            let info: FILE_DISPOSITION_INFORMATION = FILE_DISPOSITION_INFORMATION {
                DeleteFile: u8::from(true),
            };
            let class: FILE_INFORMATION_CLASS = FileDispositionInformation;
            set_information(file, class, (&raw const info).cast(), mem::size_of_val(&info))
        },
        result => result,
    }
}

/// Gives the entry that `file` refers to the name `name` in `dir`: a rename, or a hard link,
/// whose information classes share their layout.
fn set_name(
    file: &File,
    class: FILE_INFORMATION_CLASS,
    flags: u32,
    dir: &File,
    name: &OsStr,
) -> io::Result<()> {
    let name: Vec<u16> = entry_name(name)?;
    let header: usize = mem::offset_of!(FILE_RENAME_INFORMATION, FileName);
    let length: usize =
        (header + mem::size_of_val(name.as_slice())).max(mem::size_of::<FILE_RENAME_INFORMATION>());
    // `u64` elements align the structure.
    let mut buffer: Vec<u64> = vec![0; length.div_ceil(mem::size_of::<u64>())];
    let info: *mut FILE_RENAME_INFORMATION = buffer.as_mut_ptr().cast();
    // SAFETY: the buffer is aligned for the structure and holds its header and the name.
    unsafe {
        (&raw mut (*info).Anonymous).write(FILE_RENAME_INFORMATION_0 { Flags: flags });
        (&raw mut (*info).RootDirectory).write(dir.as_raw_handle());
        (&raw mut (*info).FileNameLength).write(mem::size_of_val(name.as_slice()) as u32);
        ptr::copy_nonoverlapping(name.as_ptr(), (&raw mut (*info).FileName).cast(), name.len());
    }
    set_information(file, class, buffer.as_ptr().cast(), length)
}

/// Creates the directory `name` in `dir`; Windows has no mode bits.
pub(super) fn create_dir(dir: &File, name: &OsStr, _mode: u32) -> io::Result<()> {
    let options: u32 = FILE_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT;
    create(dir, Some(name), 0, FILE_CREATE, options).map(drop)
}

/// Opens the object that `file` refers to again, without following it, to write its attributes.
pub(super) fn open_attributes(file: &File) -> io::Result<File> {
    create(file, None, FILE_WRITE_ATTRIBUTES, FILE_OPEN, FILE_OPEN_REPARSE_POINT)
}

/// Removes the entry `name` of `dir`, which must not be a directory, as `DeleteFileW()` does: a
/// link or junction to a directory is removed, a directory is refused.
pub(super) fn unlink(dir: &File, name: &OsStr) -> io::Result<()> {
    let file: File = create(dir, Some(name), DELETE, FILE_OPEN, FILE_OPEN_REPARSE_POINT)?;
    if file.metadata()?.is_dir() {
        return Err(io::Error::from_raw_os_error(ERROR_ACCESS_DENIED as i32));
    }
    delete(&file, true)
}

/// Removes the entry `name` of `dir`, which must be an empty directory or a link to a directory,
/// as `RemoveDirectoryW()` does.
pub(super) fn remove_dir(dir: &File, name: &OsStr) -> io::Result<()> {
    let options: u32 = FILE_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT;
    let file: File = create(dir, Some(name), DELETE, FILE_OPEN, options)?;
    delete(&file, false)
}

/// Renames the entry `from` of `from_dir` to `to` in `to_dir`, replacing an existing entry, and
/// only if `from` is a directory, not a link to one, if `directory` is set (`ENOTDIR`), as the
/// handle that moves the entry tells.
pub(super) fn rename(
    from_dir: &File,
    from: &OsStr,
    directory: bool,
    to_dir: &File,
    to: &OsStr,
) -> io::Result<()> {
    // The handle that moves the entry is opened as a directory if the entry must be one.
    let options: u32 = match directory {
        true => FILE_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT,
        false => FILE_OPEN_REPARSE_POINT,
    };
    let file: File = create(from_dir, Some(from), DELETE, FILE_OPEN, options)?;
    // A link or a junction to a directory opens as a directory too, but it is not one.
    if directory && !file.metadata()?.is_dir() {
        return Err(ErrorKind::NotADirectory.into());
    }
    let flags: u32 = FILE_RENAME_REPLACE_IF_EXISTS | FILE_RENAME_POSIX_SEMANTICS;
    match set_name(&file, FileRenameInformationEx, flags, to_dir, to) {
        Err(error) if unsupported(&error) => {
            set_name(&file, FileRenameInformation, FILE_RENAME_REPLACE_IF_EXISTS, to_dir, to)
        },
        result => result,
    }
}

/// Creates `to` in `to_dir` as a hard link to the entry `from` of `from_dir` itself, which needs
/// write access to its attributes, as for `CreateHardLinkW()`.
pub(super) fn link(from_dir: &File, from: &OsStr, to_dir: &File, to: &OsStr) -> io::Result<()> {
    let access: u32 = FILE_WRITE_ATTRIBUTES;
    let file: File = create(from_dir, Some(from), access, FILE_OPEN, FILE_OPEN_REPARSE_POINT)?;
    set_name(&file, FileLinkInformation, 0, to_dir, to)
}

/// Returns the full path that a link to `target` stores, as `CreateSymbolicLinkW()` does for a
/// target with a drive, share, or device prefix, or `None` for a relative or rooted target, which a
/// link stores as it is.
pub(super) fn full_target(target: &OsStr) -> io::Result<Option<OsString>> {
    if !matches!(Path::new(target).components().next(), Some(Component::Prefix(_))) {
        return Ok(None);
    }
    let mut input: Vec<u16> = target.encode_wide().collect();
    input.push(0);
    let mut full: Vec<u16> = Vec::new();
    loop {
        // SAFETY: `input` is NUL-terminated, and `full` is valid for its length.
        let length: usize = unsafe {
            GetFullPathNameW(input.as_ptr(), full.len() as u32, full.as_mut_ptr(), ptr::null_mut())
        } as usize;
        if length == 0 {
            return Err(io::Error::last_os_error());
        }
        if length < full.len() {
            full.truncate(length);
            return Ok(Some(OsString::from_wide(&full)));
        }
        // The buffer was too small: `length` counts the terminating NUL.
        full.resize(length, 0);
    }
}

/// Creates the entry `name` of `dir` as a symbolic link to `target`, typed as a link to a
/// directory if `directory` is set, and stored as `CreateSymbolicLinkW()` stores it, given `full`,
/// the [`full_target()`] of `target`.
pub(super) fn symlink(
    target: &OsStr,
    full: Option<&OsStr>,
    directory: bool,
    dir: &File,
    name: &OsStr,
) -> io::Result<()> {
    let data: Vec<u8> = symlink_data(target, full)?;
    let kind: u32 = if directory {
        FILE_DIRECTORY_FILE
    } else {
        FILE_NON_DIRECTORY_FILE
    };
    let access: u32 = FILE_WRITE_DATA | FILE_WRITE_ATTRIBUTES | DELETE;
    let link: File = create(dir, Some(name), access, FILE_CREATE, kind | FILE_OPEN_REPARSE_POINT)?;
    let set: io::Result<()> = {
        let _privilege: Option<SymlinkPrivilege> = SymlinkPrivilege::acquire();
        let mut returned: u32 = 0;
        // SAFETY: the input buffer is valid for its length, and `link` is an open handle.
        let succeeded: i32 = unsafe {
            DeviceIoControl(
                link.as_raw_handle(),
                FSCTL_SET_REPARSE_POINT,
                data.as_ptr().cast(),
                data.len() as u32,
                ptr::null_mut(),
                0,
                &mut returned,
                ptr::null_mut(),
            )
        };
        // Read the error before the privilege is released.
        if succeeded == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    };
    if let Err(error) = set {
        // Remove the entry that was created to hold the link.
        let _ = delete(&link, true);
        return Err(error);
    }
    Ok(())
}

/// Enables `SeCreateSymbolicLinkPrivilege` for the calling thread while it lives, if the process
/// holds it, as `CreateSymbolicLinkW()` does: an elevated process holds the privilege, but
/// disabled. Without it, Developer Mode still lets the file system create links.
struct SymlinkPrivilege;

impl SymlinkPrivilege {
    /// Impersonates the process with the privilege enabled if it holds it, or returns `None` if
    /// the thread cannot impersonate the process.
    fn acquire() -> Option<Self> {
        // SAFETY: the call gives the calling thread a copy of the token of the process.
        if unsafe { ImpersonateSelf(SecurityImpersonation) } == 0 {
            return None;
        }
        let privilege: Self = Self;
        let mut token: HANDLE = ptr::null_mut();
        // SAFETY: `token` is valid for writes.
        if unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_ADJUST_PRIVILEGES, TRUE, &mut token) }
            == 0
        {
            return Some(privilege);
        }
        // SAFETY: the call succeeded, so `token` is a new handle that the `OwnedHandle` now owns.
        let token: OwnedHandle = unsafe { OwnedHandle::from_raw_handle(token) };
        let mut privileges: TOKEN_PRIVILEGES = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [LUID_AND_ATTRIBUTES {
                Luid: LUID {
                    LowPart: 0,
                    HighPart: 0,
                },
                Attributes: SE_PRIVILEGE_ENABLED,
            }],
        };
        let luid: *mut LUID = &raw mut privileges.Privileges[0].Luid;
        // SAFETY: the name is NUL-terminated, and `luid` is valid for writes.
        if unsafe { LookupPrivilegeValueW(ptr::null(), SE_CREATE_SYMBOLIC_LINK_NAME, luid) } != 0 {
            // SAFETY: `token` may adjust its privileges, and `privileges` is valid. A token
            // without the privilege stays as it is.
            unsafe {
                AdjustTokenPrivileges(
                    token.as_raw_handle(),
                    0,
                    &privileges,
                    0,
                    ptr::null_mut(),
                    ptr::null_mut(),
                )
            };
        }
        Some(privilege)
    }
}

impl Drop for SymlinkPrivilege {
    fn drop(&mut self) {
        // SAFETY: the thread impersonates the process since `acquire()`, and impersonates nothing
        // else in hostfsd.
        unsafe { RevertToSelf() };
    }
}

/// Builds the reparse data of a symbolic link to `target`, as `CreateSymbolicLinkW()` does: the
/// print name `target`, then the substitute name, the NT path of `full` if set, or else `target`,
/// relative to the directory of the link.
fn symlink_data(target: &OsStr, full: Option<&OsStr>) -> io::Result<Vec<u8>> {
    let print: Vec<u16> = target.encode_wide().collect();
    let (substitute, flags): (Vec<u16>, u32) = match full {
        Some(full) => (nt_path(full), 0),
        None => (print.clone(), SYMLINK_FLAG_RELATIVE),
    };
    let print_length: u16 = u16::try_from(mem::size_of_val(print.as_slice()))
        .map_err(|_| io::Error::from(ErrorKind::InvalidInput))?;
    let substitute_length: u16 = u16::try_from(mem::size_of_val(substitute.as_slice()))
        .map_err(|_| io::Error::from(ErrorKind::InvalidInput))?;
    let data_length: u16 = (SYMLINK_PATH_OFFSET - REPARSE_HEADER_LENGTH) as u16;
    let data_length: u16 = [print_length, substitute_length]
        .into_iter()
        .try_fold(data_length, u16::checked_add)
        .ok_or_else(|| io::Error::from(ErrorKind::InvalidInput))?;
    let mut data: Vec<u8> = Vec::with_capacity(REPARSE_HEADER_LENGTH + usize::from(data_length));
    data.extend(IO_REPARSE_TAG_SYMLINK.to_le_bytes());
    data.extend(data_length.to_le_bytes());
    // The reserved field, then the offsets and lengths of the substitute and print names.
    for field in [0, print_length, substitute_length, 0, print_length] {
        data.extend(field.to_le_bytes());
    }
    data.extend(flags.to_le_bytes());
    data.extend(
        print
            .iter()
            .chain(&substitute)
            .flat_map(|unit| unit.to_le_bytes()),
    );
    Ok(data)
}

/// Converts the full path of a link target to the NT path that it names: with the `\??\` prefix
/// for a drive or a device, and `\??\UNC\` for a share.
fn nt_path(full: &OsStr) -> Vec<u16> {
    const SEP: u16 = b'\\' as u16;
    const QUERY: u16 = b'?' as u16;
    const DOT: u16 = b'.' as u16;
    let full: Vec<u16> = full.encode_wide().collect();
    let (provider, rest): (&[u16], &[u16]) = match full.as_slice() {
        // `\\?\X` and `\\.\X` name `\??\X`.
        [SEP, SEP, QUERY | DOT, SEP, rest @ ..] => (&[], rest),
        // `\\server\share` names `\??\UNC\server\share`.
        [SEP, SEP, rest @ ..] => (&UNC, rest),
        rest => (&[], rest),
    };
    NT_PREFIX
        .iter()
        .chain(provider)
        .chain(rest)
        .copied()
        .collect()
}

/// Identifies the object that `file` refers to by its volume and file identifier.
pub(super) fn file_id(file: &File) -> io::Result<(u64, u128)> {
    let mut info: FILE_ID_INFO = FILE_ID_INFO {
        VolumeSerialNumber: 0,
        FileId: FILE_ID_128 {
            Identifier: [0; 16],
        },
    };
    // SAFETY: `info` is valid for its size, and `file` is an open handle.
    let succeeded: i32 = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileIdInfo,
            (&raw mut info).cast(),
            mem::size_of::<FILE_ID_INFO>() as u32,
        )
    };
    if succeeded == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((info.VolumeSerialNumber, u128::from_le_bytes(info.FileId.Identifier)))
}

/// Lists an open directory through its handle, without the entries that `hidden` names, and with a
/// size of zero for the entries that `denied` names, by their names or their short names, which the
/// directory records with them.
pub(super) fn read_dir(
    dir: &File,
    hidden: impl Fn(&OsStr) -> bool,
    denied: impl Fn(&OsStr) -> bool,
) -> io::Result<Vec<(OsString, bool, u64)>> {
    let mut entries: Vec<(OsString, bool, u64)> = Vec::new();
    // `u64` elements align the records that the system writes.
    let mut buffer: Vec<u64> = vec![0; DIRECTORY_BUFFER_SIZE / mem::size_of::<u64>()];
    let mut class: FILE_INFO_BY_HANDLE_CLASS = FileIdBothDirectoryRestartInfo;
    loop {
        // SAFETY: the buffer is valid for its size, and `dir` is an open directory handle.
        let succeeded: i32 = unsafe {
            GetFileInformationByHandleEx(
                dir.as_raw_handle(),
                class,
                buffer.as_mut_ptr().cast(),
                DIRECTORY_BUFFER_SIZE as u32,
            )
        };
        if succeeded == 0 {
            let error: io::Error = io::Error::last_os_error();
            if error.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
                return Ok(entries);
            }
            return Err(error);
        }
        class = FileIdBothDirectoryInfo;
        // SAFETY: the buffer is initialized, and any byte pattern is a valid `u8`.
        let bytes: &[u8] =
            unsafe { ::std::slice::from_raw_parts(buffer.as_ptr().cast(), DIRECTORY_BUFFER_SIZE) };
        let mut offset: usize = 0;
        loop {
            let record: Record = read_record(bytes, offset)?;
            let listed: bool = record.name != "." && record.name != "..";
            if listed && !hidden(&record.name) && !hidden(&record.short) {
                let is_denied: bool = denied(&record.name) || denied(&record.short);
                entries.push((record.name, record.is_dir, if is_denied { 0 } else { record.size }));
            }
            match record.next {
                0 => break,
                next => offset += next,
            }
        }
    }
}

/// An entry of a directory, as a `FILE_ID_BOTH_DIR_INFO` record describes it.
struct Record {
    /// The offset of the next record from this one, or zero if this one is the last.
    next: usize,
    /// The name of the entry.
    name: OsString,
    /// The short name of the entry, or an empty name if it has none.
    short: OsString,
    /// Whether the entry is a directory, and not a link to one.
    is_dir: bool,
    /// The size of the entry.
    size: u64,
}

/// Reads the record at `offset` of `bytes`, a buffer of `FILE_ID_BOTH_DIR_INFO` records.
fn read_record(bytes: &[u8], offset: usize) -> io::Result<Record> {
    let field = |at: usize, size: usize| -> io::Result<u64> {
        bytes
            .get(offset + at..offset + at + size)
            .map(|bytes| {
                bytes
                    .iter()
                    .rev()
                    .fold(0, |value, byte| value << 8 | u64::from(*byte))
            })
            .ok_or_else(|| io::Error::from(ErrorKind::InvalidData))
    };
    let wide = |at: usize, length: usize| -> io::Result<OsString> {
        let start: usize = offset + at;
        let units: Vec<u16> = bytes
            .get(start..start + length)
            .ok_or_else(|| io::Error::from(ErrorKind::InvalidData))?
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_le_bytes(*pair))
            .collect();
        Ok(OsString::from_wide(&units))
    };
    let attributes: u64 = field(mem::offset_of!(FILE_ID_BOTH_DIR_INFO, FileAttributes), 4)?;
    // For a reparse point, `EaSize` holds the tag; a name surrogate is a link.
    let tag: u64 = field(mem::offset_of!(FILE_ID_BOTH_DIR_INFO, EaSize), 4)?;
    let link: bool =
        attributes & u64::from(FILE_ATTRIBUTE_REPARSE_POINT) != 0 && tag & NAME_SURROGATE != 0;
    let name_length: u64 = field(mem::offset_of!(FILE_ID_BOTH_DIR_INFO, FileNameLength), 4)?;
    let short_length: u64 = field(mem::offset_of!(FILE_ID_BOTH_DIR_INFO, ShortNameLength), 1)?;
    Ok(Record {
        next: field(mem::offset_of!(FILE_ID_BOTH_DIR_INFO, NextEntryOffset), 4)? as usize,
        name: wide(mem::offset_of!(FILE_ID_BOTH_DIR_INFO, FileName), name_length as usize)?,
        short: wide(mem::offset_of!(FILE_ID_BOTH_DIR_INFO, ShortName), short_length as usize)?,
        is_dir: attributes & u64::from(FILE_ATTRIBUTE_DIRECTORY) != 0 && !link,
        size: field(mem::offset_of!(FILE_ID_BOTH_DIR_INFO, EndOfFile), 8)?,
    })
}

/// Reads the target of a symbolic link or junction that [`open_entry`] opened.
///
/// An absolute target keeps its verbatim (`\\?\`) form, which names the object that the system
/// follows.
pub(super) fn read_link(link: &File) -> io::Result<PathBuf> {
    let mut data: Vec<u8> = vec![0; MAXIMUM_REPARSE_DATA_BUFFER_SIZE as usize];
    let mut length: u32 = 0;
    // SAFETY: the output buffer is valid for its length, and `link` is an open handle.
    let succeeded: i32 = unsafe {
        DeviceIoControl(
            link.as_raw_handle(),
            FSCTL_GET_REPARSE_POINT,
            ptr::null(),
            0,
            data.as_mut_ptr().cast(),
            data.len() as u32,
            &mut length,
            ptr::null_mut(),
        )
    };
    if succeeded == 0 {
        return Err(io::Error::last_os_error());
    }
    data.truncate(length as usize);
    // Reads a little-endian field of the reparse data buffer.
    let field = |offset: usize, size: usize| -> io::Result<u32> {
        data.get(offset..offset + size)
            .map(|bytes| {
                bytes
                    .iter()
                    .rev()
                    .fold(0, |value, byte| value << 8 | u32::from(*byte))
            })
            .ok_or_else(|| io::Error::from(ErrorKind::InvalidData))
    };
    let (start, relative): (usize, bool) = match field(0, 4)? {
        IO_REPARSE_TAG_SYMLINK => {
            (SYMLINK_PATH_OFFSET, field(SYMLINK_FLAGS_OFFSET, 4)? & SYMLINK_FLAG_RELATIVE != 0)
        },
        IO_REPARSE_TAG_MOUNT_POINT => (MOUNT_POINT_PATH_OFFSET, false),
        _ => return Err(io::Error::other("unsupported reparse point")),
    };
    // The substitute name is the one that the system follows.
    let offset: usize = start + field(SUBSTITUTE_NAME_OFFSET, 2)? as usize;
    let bytes: &[u8] = data
        .get(offset..offset + field(SUBSTITUTE_NAME_LENGTH, 2)? as usize)
        .ok_or_else(|| io::Error::from(ErrorKind::InvalidData))?;
    let mut target: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .collect();
    if !relative && target.starts_with(&NT_PREFIX) {
        // `\??\C:\dir` names the same object as the verbatim path `\\?\C:\dir`.
        target[1] = u16::from(b'\\');
    }
    Ok(PathBuf::from(OsString::from_wide(&target)))
}

/// Windows resolves trailing separators natively, so they impose no directory requirement.
pub(super) fn names_directory(_path: &Path) -> bool {
    false
}

/// Reads the target of a symbolic link or junction for the guest, as `std::fs::read_link()`
/// spells it: an absolute target drops its verbatim prefix if that does not change its meaning.
pub(super) fn link_text(link: &File) -> io::Result<PathBuf> {
    const SEP: u16 = b'\\' as u16;
    const QUERY: u16 = b'?' as u16;
    const COLON: u16 = b':' as u16;
    const VERBATIM_UNC: [u16; 8] = [
        SEP,
        SEP,
        QUERY,
        SEP,
        b'U' as u16,
        b'N' as u16,
        b'C' as u16,
        SEP,
    ];
    let target: PathBuf = read_link(link)?;
    let wide: Vec<u16> = target.as_os_str().encode_wide().collect();
    let user: Vec<u16> = if wide.len() + 1 > LEGACY_MAX_PATH {
        return Ok(target);
    } else if let [SEP, SEP, QUERY, SEP, _, COLON, SEP, ..] = wide.as_slice() {
        // `\\?\C:\dir` becomes `C:\dir`.
        wide[4..].to_vec()
    } else if wide.starts_with(&VERBATIM_UNC) {
        // `\\?\UNC\server\share` becomes `\\server\share`.
        [SEP].into_iter().chain(wide[7..].iter().copied()).collect()
    } else {
        return Ok(target);
    };
    let mut input: Vec<u16> = user.clone();
    input.push(0);
    let mut full: Vec<u16> = vec![0; LEGACY_MAX_PATH + 1];
    // SAFETY: `input` is NUL-terminated, and `full` is valid for its length.
    let length: usize = unsafe {
        GetFullPathNameW(input.as_ptr(), full.len() as u32, full.as_mut_ptr(), ptr::null_mut())
    } as usize;
    // Keep the prefix unless the remainder is already the normalized path that it names.
    if length == 0 || length >= full.len() || full[..length] != user[..] {
        return Ok(target);
    }
    Ok(PathBuf::from(OsString::from_wide(&user)))
}

/// Whether two components of absolute paths name the same directory by spelling alone. Names
/// compare as Windows file names do, without case; root paths keep no `.` or `..` to compare.
pub(super) fn same_component(expected: Component<'_>, actual: Component<'_>) -> bool {
    match (expected, actual) {
        (Component::Prefix(expected), Component::Prefix(actual)) => {
            same_prefix(expected.kind(), actual.kind())
        },
        (Component::RootDir, Component::RootDir) => true,
        (Component::Normal(expected), Component::Normal(actual)) => same_name(expected, actual),
        _ => false,
    }
}

/// Whether two prefixes select the same volume, treating verbatim and DOS spellings alike.
fn same_prefix(expected: Prefix<'_>, actual: Prefix<'_>) -> bool {
    match (expected, actual) {
        (
            Prefix::Disk(expected) | Prefix::VerbatimDisk(expected),
            Prefix::Disk(actual) | Prefix::VerbatimDisk(actual),
        ) => expected.eq_ignore_ascii_case(&actual),
        (
            Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share),
            Prefix::UNC(actual_server, actual_share)
            | Prefix::VerbatimUNC(actual_server, actual_share),
        ) => same_name(server, actual_server) && same_name(share, actual_share),
        (Prefix::Verbatim(expected), Prefix::Verbatim(actual))
        | (Prefix::DeviceNS(expected), Prefix::DeviceNS(actual)) => same_name(expected, actual),
        _ => false,
    }
}

/// Compares file names as the file system does, ignoring case.
pub(crate) fn same_name(expected: &OsStr, actual: &OsStr) -> bool {
    let expected: Vec<u16> = expected.encode_wide().collect();
    let actual: Vec<u16> = actual.encode_wide().collect();
    let (Ok(expected_length), Ok(actual_length)) =
        (i32::try_from(expected.len()), i32::try_from(actual.len()))
    else {
        return false;
    };
    // SAFETY: both buffers are valid for the lengths passed with them.
    unsafe {
        CompareStringOrdinal(
            expected.as_ptr(),
            expected_length,
            actual.as_ptr(),
            actual_length,
            TRUE,
        ) == CSTR_EQUAL
    }
}
