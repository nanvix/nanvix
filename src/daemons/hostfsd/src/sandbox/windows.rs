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
            FILE_OPEN,
            FILE_OPEN_REPARSE_POINT,
            FILE_SYNCHRONOUS_IO_NONALERT,
            NtCreateFile,
            SYMLINK_FLAG_RELATIVE,
        },
    },
    Win32::{
        Foundation::{
            HANDLE,
            OBJ_CASE_INSENSITIVE,
            RtlNtStatusToDosError,
            TRUE,
            UNICODE_STRING,
        },
        Globalization::{
            CSTR_EQUAL,
            CompareStringOrdinal,
        },
        Storage::FileSystem::{
            FILE_ATTRIBUTE_NORMAL,
            FILE_FLAG_BACKUP_SEMANTICS,
            FILE_READ_ATTRIBUTES,
            FILE_SHARE_DELETE,
            FILE_SHARE_READ,
            FILE_SHARE_WRITE,
            GetFinalPathNameByHandleW,
            MAXIMUM_REPARSE_DATA_BUFFER_SIZE,
            SYNCHRONIZE,
        },
        System::{
            IO::{
                DeviceIoControl,
                IO_STATUS_BLOCK,
            },
            Ioctl::FSCTL_GET_REPARSE_POINT,
            SystemServices::{
                IO_REPARSE_TAG_MOUNT_POINT,
                IO_REPARSE_TAG_SYMLINK,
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

/// The NT object-manager prefix of an absolute reparse target (`\??\`).
const NT_PREFIX: [u16; 4] = [b'\\' as u16, b'?' as u16, b'?' as u16, b'\\' as u16];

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
    // The walk passes single names only; anything else would let the system parse a path.
    if name.encode_wide().any(|unit| unit == u16::from(b'\\')) || name == "." || name == ".." {
        return Err(ErrorKind::InvalidInput.into());
    }
    let mut name: Vec<u16> = name.encode_wide().collect();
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
        Attributes: OBJ_CASE_INSENSITIVE,
        SecurityDescriptor: ptr::null(),
        SecurityQualityOfService: ptr::null(),
    };
    let mut status_block: IO_STATUS_BLOCK = IO_STATUS_BLOCK::default();
    let mut handle: HANDLE = ptr::null_mut();
    // SAFETY: every pointer refers to a live local, and `dir` is an open directory handle.
    let status: i32 = unsafe {
        NtCreateFile(
            &mut handle,
            FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            &attributes,
            &mut status_block,
            ptr::null(),
            FILE_ATTRIBUTE_NORMAL,
            SHARE_ALL,
            FILE_OPEN,
            FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
            ptr::null(),
            0,
        )
    };
    if status < 0 {
        // SAFETY: the conversion only reads its argument.
        let error: u32 = unsafe { RtlNtStatusToDosError(status) };
        return Err(io::Error::from_raw_os_error(error as i32));
    }
    // SAFETY: the call succeeded, so `handle` is a new handle that the `File` now owns.
    Ok(unsafe { File::from_raw_handle(handle) })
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
fn same_name(expected: &OsStr, actual: &OsStr) -> bool {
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
