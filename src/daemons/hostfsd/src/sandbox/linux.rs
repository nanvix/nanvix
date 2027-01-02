// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Linux lookups relative to pinned directory descriptors.

use ::std::{
    ffi::{
        CString,
        OsStr,
        OsString,
    },
    fs::{
        self,
        File,
        Metadata,
    },
    io::{
        self,
        ErrorKind,
    },
    os::{
        fd::{
            AsRawFd,
            FromRawFd,
        },
        unix::{
            ffi::{
                OsStrExt,
                OsStringExt,
            },
            fs::MetadataExt,
        },
    },
    path::{
        Component,
        Path,
        PathBuf,
    },
};

/// Opens the root directory as a path descriptor that later lookups start from, which needs search
/// permission on the directory only.
pub(super) fn open_root(path: &Path) -> io::Result<File> {
    let path: CString = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::from(ErrorKind::InvalidInput))?;
    // Not with `OpenOptions`, which drops `O_PATH` with musl, whose `O_ACCMODE` includes it.
    // SAFETY: `path` is NUL-terminated.
    let fd: libc::c_int =
        unsafe { libc::open(path.as_ptr(), libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the call succeeded, so `fd` is a new descriptor that the `File` now owns.
    Ok(unsafe { File::from_raw_fd(fd) })
}

/// Returns the current path of the directory that `dir` refers to, which follows it if it moves.
///
/// Fails if the directory was removed: `/proc` then reports a name that leads to no directory, or
/// to another one. A removed directory never gets a link again, so checking after the read suffices.
pub(super) fn current_path(dir: &File) -> io::Result<PathBuf> {
    let path: PathBuf = fs::read_link(proc_path(dir))?;
    if dir.metadata()?.nlink() == 0 {
        return Err(ErrorKind::NotFound.into());
    }
    Ok(path)
}

/// Opens the entry `name` of `dir` without following it, so a link yields the link itself.
pub(super) fn open_entry(dir: &File, name: &OsStr) -> io::Result<File> {
    open_at(dir, Some(name), libc::O_PATH, 0)
}

/// Opens the entry `name` of `dir`, or `dir` itself, with `flags` and without following a link.
pub(super) fn open_at(
    dir: &File,
    name: Option<&OsStr>,
    flags: libc::c_int,
    mode: libc::mode_t,
) -> io::Result<File> {
    let (dir, name, flags): (libc::c_int, CString, libc::c_int) = match name {
        Some(name) => (dir.as_raw_fd(), entry_name(name)?, flags | libc::O_NOFOLLOW),
        // As on the host, opening `dir` itself needs no search permission on it, unlike a lookup of
        // `.` there: its `/proc/self/fd` entry, a link to `dir` itself, reopens it.
        None => (
            libc::AT_FDCWD,
            CString::new(format!("/proc/self/fd/{}", dir.as_raw_fd()))?,
            flags & !libc::O_NOFOLLOW,
        ),
    };
    // SAFETY: `name` is NUL-terminated, and `dir` is an open descriptor or `AT_FDCWD`. `name` is a
    // single component, which the kernel does not follow, or the `/proc/self/fd` entry of `dir`.
    let fd: libc::c_int =
        unsafe { libc::openat(dir, name.as_ptr(), flags | libc::O_CLOEXEC, mode) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `openat()` returned a new descriptor, and ownership moves to the `File`.
    Ok(unsafe { File::from_raw_fd(fd) })
}

/// Checks that names may be looked up in `dir`, which needs search permission on it: the kernel
/// checks it to look `.` up there, but not to open `dir` itself as a path descriptor.
pub(super) fn search(dir: &File) -> io::Result<()> {
    // SAFETY: the name is NUL-terminated, and `dir` is an open descriptor.
    let fd: libc::c_int =
        unsafe { libc::openat(dir.as_raw_fd(), c".".as_ptr(), libc::O_PATH | libc::O_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `openat()` returned a new descriptor, which the `File` closes.
    drop(unsafe { File::from_raw_fd(fd) });
    Ok(())
}

/// Reads the target of a symbolic link that [`open_entry`] opened.
pub(super) fn read_link(link: &File) -> io::Result<PathBuf> {
    // A target is shorter than `PATH_MAX`, so a full buffer means that it was truncated.
    let mut target: Vec<u8> = vec![0; libc::PATH_MAX as usize];
    // SAFETY: the buffer is valid for its length, and the empty path makes `readlinkat()` read
    // the link that the descriptor itself refers to.
    let length: isize = unsafe {
        libc::readlinkat(link.as_raw_fd(), c"".as_ptr(), target.as_mut_ptr().cast(), target.len())
    };
    let length: usize = usize::try_from(length).map_err(|_| io::Error::last_os_error())?;
    if length == target.len() {
        return Err(io::Error::from_raw_os_error(libc::ENAMETOOLONG));
    }
    target.truncate(length);
    Ok(PathBuf::from(OsString::from_vec(target)))
}

/// Reads the target of a symbolic link for the guest, which is its stored bytes on Linux.
pub(super) fn link_text(link: &File) -> io::Result<PathBuf> {
    read_link(link)
}

/// Calls `call` with the descriptor of `dir` and the entry `name`, for an `*at()` function that
/// acts on that entry without following it.
fn at(
    dir: &File,
    name: &OsStr,
    call: impl FnOnce(libc::c_int, *const libc::c_char) -> libc::c_int,
) -> io::Result<()> {
    let name: CString = entry_name(name)?;
    if call(dir.as_raw_fd(), name.as_ptr()) < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Creates the directory `name` in `dir` with `mode`, before the umask.
pub(super) fn create_dir(dir: &File, name: &OsStr, mode: u32) -> io::Result<()> {
    // SAFETY: `at()` passes an open descriptor and a NUL-terminated name.
    at(dir, name, |dir, name| unsafe { libc::mkdirat(dir, name, mode) })
}

/// Removes the entry `name` of `dir`, which must not be a directory.
pub(super) fn unlink(dir: &File, name: &OsStr) -> io::Result<()> {
    // SAFETY: `at()` passes an open descriptor and a NUL-terminated name.
    at(dir, name, |dir, name| unsafe { libc::unlinkat(dir, name, 0) })
}

/// Removes the entry `name` of `dir`, which must be an empty directory.
pub(super) fn remove_dir(dir: &File, name: &OsStr) -> io::Result<()> {
    // SAFETY: `at()` passes an open descriptor and a NUL-terminated name.
    at(dir, name, |dir, name| unsafe { libc::unlinkat(dir, name, libc::AT_REMOVEDIR) })
}

/// Renames the entry `from` of `from_dir` to `to` in `to_dir`, replacing an existing entry, and
/// only if `from` is a directory as the kernel moves it, if `directory` is set (`ENOTDIR`).
pub(super) fn rename(
    from_dir: &File,
    from: &OsStr,
    directory: bool,
    to_dir: &File,
    to: &OsStr,
) -> io::Result<()> {
    let to: CString = entry_name(to)?;
    let mut from: Vec<u8> = entry_name(from)?.into_bytes();
    // A trailing slash requires a directory, which the kernel checks as it moves the entry. The
    // slash names the entry itself: a rename follows no link, so it resolves no further path.
    if directory {
        from.push(b'/');
    }
    let from: CString = CString::new(from).map_err(|_| io::Error::from(ErrorKind::InvalidInput))?;
    // SAFETY: `from_dir` and `to_dir` are open descriptors, and `from` and `to` NUL-terminated names.
    let result: libc::c_int = unsafe {
        libc::renameat(from_dir.as_raw_fd(), from.as_ptr(), to_dir.as_raw_fd(), to.as_ptr())
    };
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Creates `to` in `to_dir` as a hard link to the entry `from` of `from_dir` itself.
pub(super) fn link(from_dir: &File, from: &OsStr, to_dir: &File, to: &OsStr) -> io::Result<()> {
    let to: CString = entry_name(to)?;
    // SAFETY: as for `rename()`. No flag, so a link at `from` is not followed.
    at(from_dir, from, |dir, name| unsafe {
        libc::linkat(dir, name, to_dir.as_raw_fd(), to.as_ptr(), 0)
    })
}

/// Creates the entry `name` of `dir` as a symbolic link to `target`, stored verbatim.
pub(super) fn symlink(target: &OsStr, dir: &File, name: &OsStr) -> io::Result<()> {
    let target: CString =
        CString::new(target.as_bytes()).map_err(|_| io::Error::from(ErrorKind::InvalidInput))?;
    // SAFETY: `at()` passes an open descriptor and a NUL-terminated name, and `target` is
    // NUL-terminated.
    at(dir, name, |dir, name| unsafe { libc::symlinkat(target.as_ptr(), dir, name) })
}

/// Returns the `/proc` path of the object that `file` refers to, for calls that only take paths: a
/// host process cannot replace that object, as it can replace any entry of a path.
pub(super) fn proc_path(file: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()))
}

/// Changes the owner and group of the object that `file` refers to, which may be a link itself.
pub(super) fn chown(file: &File, owner: Option<u32>, group: Option<u32>) -> io::Result<()> {
    // An id of `-1` stays unchanged, and an empty path acts on the descriptor itself.
    // SAFETY: the path is NUL-terminated, and `file` is an open descriptor.
    let result: libc::c_int = unsafe {
        libc::fchownat(
            file.as_raw_fd(),
            c"".as_ptr(),
            owner.unwrap_or(u32::MAX),
            group.unwrap_or(u32::MAX),
            libc::AT_EMPTY_PATH,
        )
    };
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Identifies the object that `file` refers to by its device and inode numbers.
pub(super) fn file_id(file: &File) -> io::Result<(u64, u128)> {
    let metadata: Metadata = file.metadata()?;
    Ok((metadata.dev(), u128::from(metadata.ino())))
}

/// Lists an open directory through its `/proc/self/fd` entry, which reopens that directory, without
/// the entries that `hidden` names, and with a size of zero for the entries that `denied` names,
/// whose type is all that it reads of them. Fails if the host fails to read the directory, even
/// after it read some of its entries.
pub(super) fn read_dir(
    dir: &File,
    hidden: impl Fn(&OsStr) -> bool,
    denied: impl Fn(&OsStr) -> bool,
) -> io::Result<Vec<(OsString, bool, u64)>> {
    let entries: fs::ReadDir = fs::read_dir(proc_path(dir))?;
    entries
        .filter(|entry| {
            !entry
                .as_ref()
                .is_ok_and(|listed| hidden(&listed.file_name()))
        })
        .map(|entry| {
            let entry: fs::DirEntry = entry?;
            let name: OsString = entry.file_name();
            if denied(&name) {
                // The type of the entry, which the directory records on most file systems.
                let is_dir: bool = entry.file_type().is_ok_and(|kind| kind.is_dir());
                return Ok((name, is_dir, 0));
            }
            // The metadata describes the entry itself, not the target of a link.
            let metadata: Option<Metadata> = entry.metadata().ok();
            let is_dir: bool = metadata.as_ref().is_some_and(Metadata::is_dir);
            Ok((name, is_dir, metadata.map_or(0, |metadata| metadata.len())))
        })
        .collect()
}

/// Whether a trailing separator or `/.` requires `path` to name a directory, as for the kernel.
pub(super) fn names_directory(path: &Path) -> bool {
    let bytes: &[u8] = path.as_os_str().as_bytes();
    bytes.ends_with(b"/") || bytes.ends_with(b"/.")
}

/// Whether two components of absolute paths are spelled alike, byte for byte. `..`, which the
/// configured root path may keep, matches only itself, and is never looked up on the host.
pub(super) fn same_component(expected: Component<'_>, actual: Component<'_>) -> bool {
    expected == actual
}

/// Whether two names of entries of a directory name the same entry: their bytes are the same.
pub(crate) fn same_name(name: &OsStr, other: &OsStr) -> bool {
    name == other
}

/// Converts a single path component to a C string for a lookup relative to a directory.
fn entry_name(name: &OsStr) -> io::Result<CString> {
    // The walk passes single names only; anything else would let the kernel resolve a path.
    if name.as_bytes().contains(&b'/') || name == "." || name == ".." {
        return Err(ErrorKind::InvalidInput.into());
    }
    CString::new(name.as_bytes()).map_err(|_| ErrorKind::InvalidInput.into())
}
