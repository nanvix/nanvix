// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Integration test for several host mounts at once.
//!
//! The test runner gives `nanvixd` four host mounts of the directories that the build creates under
//! `bin/` before each run (`build/make/generic-guest-binaries.mk`):
//!
//! - `/mnt`: `host-mounts-root`, read-write, through the legacy `-mount` option. It holds
//!   `same.txt` and `ro/shadowed.txt`, which the mount at `/mnt/ro` hides.
//! - `/mnt/ro`: `host-mounts-ro`, read-only. It holds `same.txt` and `dir/inner.txt`.
//! - `/mnt/a/b`: `host-mounts-rw`, read-write, below the synthetic directory `/mnt/a`. It holds
//!   `same.txt`.
//! - `/mnt/ro/view`: `host-mounts-rw` again, read-only.
//!
//! Each `same.txt` holds the name of its directory without the `host-mounts-` prefix.
//!
//! The test checks that each path reaches the deepest mount that holds it, that synthetic
//! directories list the mounts beneath them and reject changes, that a read-only mount rejects
//! every change with `EROFS` whatever the permissions of the host, while a write through one of its
//! descriptors, which are only open for reading, fails with `EBADF`, that moves and links between
//! mounts fail with `EXDEV`, that a change through one mount is visible at once through another,
//! and that descriptors keep the mount and the access that they were opened with across `dup()`,
//! `fork()`, and descriptor reuse. It prints `ok` once every check passes.

//==================================================================================================
// Configuration
//==================================================================================================

#![no_std]
#![no_main]
#![deny(clippy::as_conversions)]
#![deny(clippy::unwrap_used)]
#![deny(clippy::expect_used)]

//==================================================================================================
// Modules
//==================================================================================================

extern crate alloc;
extern crate libc_string;
extern crate nvx;
extern crate nvx_crt0;

//==================================================================================================
// Imports
//==================================================================================================

use ::alloc::{
    string::{
        String,
        ToString,
    },
    vec::Vec,
};
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    kcall::pm,
};
use ::sysapi::{
    fcntl::{
        atflags::{
            AT_FDCWD,
            AT_REMOVEDIR,
        },
        file_access_mode::{
            O_RDONLY,
            O_RDWR,
            O_WRONLY,
        },
        file_creation_flags::{
            O_CREAT,
            O_DIRECTORY,
            O_TRUNC,
        },
        file_status_flags::O_APPEND,
    },
    ffi::c_int,
    sys_stat::{
        self,
        UTIME_NOW,
        file_mode::{
            S_IRUSR,
            S_IRWXU,
            S_IWUSR,
        },
        file_type::{
            S_ISDIR,
            S_ISLNK,
        },
    },
    sys_statvfs::ST_RDONLY,
    sys_types::{
        mode_t,
        pid_t,
    },
    sys_wait::{
        wexitstatus,
        wifexited,
    },
    time::timespec,
    unistd::{
        STDOUT_FILENO,
        access_mode::{
            R_OK,
            W_OK,
        },
        file_seek::SEEK_SET,
    },
};
use ::syscall::{
    fcntl::{
        open,
        openat,
        rename,
        unlinkat,
    },
    safe::{
        FileSystemPath,
        dir::{
            RawDirectory,
            closedir,
            opendir,
            readdir,
        },
    },
    sys::{
        mount::{
            mount,
            umount,
        },
        stat::{
            chmod,
            fchmod,
            futimens,
            lstat,
            mkdir,
            stat,
            utimensat,
        },
        statvfs::statvfs,
    },
    unistd::{
        bindings,
        close,
        dup,
        faccessat,
        fsync,
        linkat,
        lseek,
        read,
        readlink,
        symlinkat,
        truncate,
        unlink,
        write,
    },
};
use ::syslog::{
    info,
    warn,
};

//==================================================================================================
// Constants
//==================================================================================================

/// Error of a write through a descriptor that is not open for writing.
const EBADF: ErrorCode = ErrorCode::BadFile;

/// Error of a change to a read-only mount or to a synthetic directory.
const EROFS: ErrorCode = ErrorCode::ReadOnlyFileSystem;

/// Error of a move or of a link between two mounts.
const EXDEV: ErrorCode = ErrorCode::CrossDeviceLink;

/// Mode of the files that the test creates.
const FILE_MODE: mode_t = S_IRUSR | S_IWUSR;

/// Times that set both timestamps of a file to the current time.
const NOW: [timespec; 2] = [timespec {
    tv_sec: 0,
    tv_nsec: UTIME_NOW,
}; 2];

/// Upper bound on the attempts of a forked child to use an inherited descriptor, which vfsd
/// duplicates asynchronously.
const MAX_ATTEMPTS: u32 = 4096;

/// Files that the test creates in the read-write mounts, which a failed run may leave behind.
const CREATED_FILES: [&str; 9] = [
    "/mnt/a/b/live.txt",
    "/mnt/a/b/link",
    "/mnt/a/b/move.txt",
    "/mnt/a/b/moved.txt",
    "/mnt/a/b/linked.txt",
    "/mnt/a/b/fd.txt",
    "/mnt/a/b/dirfd.txt",
    "/mnt/legacy.txt",
    "/mnt/renamed.txt",
];

//==================================================================================================
// Main Function
//==================================================================================================

#[unsafe(no_mangle)]
pub fn main() -> Result<(), Error> {
    mount("", "/mnt", "hostfs", 0)?;
    for path in CREATED_FILES {
        let _ = unlink(path);
    }

    test_routing()?;
    test_synthetic_directories()?;
    test_read_only_mount()?;
    test_views_of_one_directory()?;
    test_moves_between_mounts()?;
    test_descriptors()?;

    umount("/mnt")?;
    info!("host-mounts: all tests passed");
    write(STDOUT_FILENO, b"ok")?;
    Ok(())
}

//==================================================================================================
// Tests
//==================================================================================================

/// Each path reaches the deepest mount that holds it, so files with the same name never cross
/// mounts, and `..` leaves a mount for the directory that holds its mount point.
fn test_routing() -> Result<(), Error> {
    for (path, contents) in [
        ("/mnt/same.txt", &b"root"[..]),
        ("/mnt/ro/same.txt", b"ro"),
        ("/mnt/a/b/same.txt", b"rw"),
        ("/mnt/ro/view/same.txt", b"rw"),
        ("/mnt/ro/dir/inner.txt", b"inner"),
        ("/mnt/a/b/../../same.txt", b"root"),
        ("/mnt/ro/view/../dir/inner.txt", b"inner"),
    ] {
        assert_eq!(read_file(path)?, contents, "contents of {path}");
    }
    // The read-only mount hides the directory of the root mount at its guest directory.
    expect_error(open("/mnt/ro/shadowed.txt", O_RDONLY, 0), ErrorCode::NoSuchEntry, "shadowed");
    info!("host-mounts: [PASS] routing");
    Ok(())
}

/// The directories between mounts are synthetic: they list the mounts beneath them, and reject
/// every change. Mount points keep their names.
fn test_synthetic_directories() -> Result<(), Error> {
    assert_eq!(list("/mnt")?, ["a", "ro", "same.txt"]);
    assert_eq!(list("/mnt/a")?, ["b"]);
    assert_eq!(list("/mnt/ro")?, ["dir", "same.txt", "view"]);
    let mut status: sys_stat::stat = sys_stat::stat::default();
    stat("/mnt/a", &mut status)?;
    assert!(S_ISDIR(status.st_mode), "/mnt/a is not a directory");

    expect_error(mkdir("/mnt/a/new", S_IRWXU), EROFS, "mkdir in /mnt/a");
    expect_error(open("/mnt/a/new.txt", O_CREAT | O_WRONLY, FILE_MODE), EROFS, "create in /mnt/a");
    expect_error(unlinkat(AT_FDCWD, "/mnt/a/b", AT_REMOVEDIR), ErrorCode::ResourceBusy, "rmdir");
    expect_error(unlinkat(AT_FDCWD, "/mnt/a", AT_REMOVEDIR), ErrorCode::ResourceBusy, "rmdir");
    expect_error(rename("/mnt/a/b", "/mnt/a/c"), ErrorCode::ResourceBusy, "rename /mnt/a/b");

    // `ST_RDONLY` is a `c_ulong`: the conversion widens it on x86 (`u32`) but is an identity on
    // x86_64 (`u64`).
    #[cfg_attr(target_arch = "x86_64", allow(clippy::useless_conversion))]
    let read_only_flag: u64 = u64::from(ST_RDONLY);
    for (path, read_only) in [
        ("/mnt", false),
        ("/mnt/a", true),
        ("/mnt/a/b", false),
        ("/mnt/ro", true),
        ("/mnt/ro/view", true),
    ] {
        let flags: u64 = statvfs(path)?.f_flag;
        assert_eq!(flags & read_only_flag != 0, read_only, "statvfs flags of {path}");
    }
    info!("host-mounts: [PASS] synthetic directories");
    Ok(())
}

/// A read-only mount rejects every change with `EROFS`, whatever the permissions of the host, but
/// may be read, listed, searched, and synced.
fn test_read_only_mount() -> Result<(), Error> {
    for flags in [
        O_WRONLY,
        O_RDWR,
        O_RDONLY | O_TRUNC,
        O_WRONLY | O_APPEND,
        O_WRONLY | O_CREAT,
    ] {
        expect_error(open("/mnt/ro/same.txt", flags, FILE_MODE), EROFS, "open for writing");
    }
    expect_error(open("/mnt/ro/new.txt", O_RDONLY | O_CREAT, FILE_MODE), EROFS, "create");
    expect_error(mkdir("/mnt/ro/new", S_IRWXU), EROFS, "mkdir");
    expect_error(unlinkat(AT_FDCWD, "/mnt/ro/dir", AT_REMOVEDIR), EROFS, "rmdir");
    expect_error(unlink("/mnt/ro/same.txt"), EROFS, "unlink");
    expect_error(rename("/mnt/ro/same.txt", "/mnt/ro/moved.txt"), EROFS, "rename");
    expect_error(symlink("same.txt", "/mnt/ro/symlink"), EROFS, "symlink");
    expect_error(link("/mnt/ro/same.txt", "/mnt/ro/link.txt"), EROFS, "link");
    expect_error(chmod("/mnt/ro/same.txt", S_IRUSR), EROFS, "chmod");
    expect_error(truncate("/mnt/ro/same.txt", 0), EROFS, "truncate");
    expect_error(utimensat(AT_FDCWD, "/mnt/ro/same.txt", &NOW, 0), EROFS, "utimensat");
    expect_error(faccessat(AT_FDCWD, "/mnt/ro/same.txt", W_OK, 0), EROFS, "access(W_OK)");

    // A descriptor of a read-only mount reads, seeks, and syncs its file, but cannot change it. It
    // is only open for reading, so its writes fail with `EBADF`, as on any other file.
    let fd: c_int = open("/mnt/ro/same.txt", O_RDONLY, 0)?;
    assert_eq!(read_fd(fd)?, b"ro");
    assert_eq!(lseek(fd, 0, SEEK_SET)?, 0);
    assert_eq!(read_fd(fd)?, b"ro");
    fsync(fd)?;
    expect_error(write(fd, b"x"), EBADF, "write");
    expect_error(fchmod(fd, S_IRUSR), EROFS, "fchmod");
    expect_error(futimens(fd, &NOW), EROFS, "futimens");
    close(fd)?;

    faccessat(AT_FDCWD, "/mnt/ro/same.txt", R_OK, 0)?;
    let mut status: sys_stat::stat = sys_stat::stat::default();
    lstat("/mnt/ro/dir", &mut status)?;
    assert!(S_ISDIR(status.st_mode), "/mnt/ro/dir is not a directory");
    assert_eq!(read_file("/mnt/ro/same.txt")?, b"ro");
    assert_eq!(list("/mnt/ro")?, ["dir", "same.txt", "view"]);
    info!("host-mounts: [PASS] read-only mount");
    Ok(())
}

/// Two mounts of one host directory are two views of it: a change through the read-write mount is
/// visible at once through the read-only one, which still rejects changes.
fn test_views_of_one_directory() -> Result<(), Error> {
    write_file("/mnt/a/b/live.txt", b"live")?;
    assert_eq!(read_file("/mnt/ro/view/live.txt")?, b"live");
    expect_error(open("/mnt/ro/view/live.txt", O_WRONLY, 0), EROFS, "open through the view");
    expect_error(unlink("/mnt/ro/view/live.txt"), EROFS, "unlink through the view");

    // Hosts that cannot create links, such as Windows without Developer Mode, skip these checks.
    match symlink("live.txt", "/mnt/a/b/link") {
        Ok(()) => {
            let mut target: [u8; 16] = [0; 16];
            let length: usize = count(readlink("/mnt/ro/view/link", &mut target)?)?;
            assert_eq!(&target[..length], b"live.txt");
            let mut status: sys_stat::stat = sys_stat::stat::default();
            lstat("/mnt/ro/view/link", &mut status)?;
            assert!(S_ISLNK(status.st_mode), "/mnt/ro/view/link is not a symbolic link");
            assert_eq!(read_file("/mnt/ro/view/link")?, b"live");
            unlink("/mnt/a/b/link")?;
        },
        Err(error) if error.code == ErrorCode::OperationNotSupported => {
            warn!("host-mounts: [SKIP] host does not support symlinks; skipping readlink()");
        },
        Err(error) => return Err(error),
    }

    unlink("/mnt/a/b/live.txt")?;
    expect_error(open("/mnt/ro/view/live.txt", O_RDONLY, 0), ErrorCode::NoSuchEntry, "removed");
    info!("host-mounts: [PASS] views of one directory");
    Ok(())
}

/// Entries move and link within a read-write mount, but not between mounts, not even between two
/// mounts of one host directory. The legacy `-mount` option still mounts its directory read-write at
/// `/mnt`.
fn test_moves_between_mounts() -> Result<(), Error> {
    write_file("/mnt/a/b/move.txt", b"move")?;
    for (from, to) in [
        ("/mnt/a/b/move.txt", "/mnt/move.txt"),
        ("/mnt/a/b/move.txt", "/mnt/ro/move.txt"),
        ("/mnt/a/b/move.txt", "/mnt/a/move.txt"),
        ("/mnt/same.txt", "/mnt/a/b/root.txt"),
        // Both mounts serve one host directory, but they are distinct mounts.
        ("/mnt/a/b/move.txt", "/mnt/ro/view/move.txt"),
    ] {
        expect_error(rename(from, to), EXDEV, "rename between mounts");
        expect_error(link(from, to), EXDEV, "link between mounts");
    }
    rename("/mnt/a/b/move.txt", "/mnt/a/b/moved.txt")?;
    assert_eq!(read_file("/mnt/a/b/moved.txt")?, b"move");
    link("/mnt/a/b/moved.txt", "/mnt/a/b/linked.txt")?;
    unlink("/mnt/a/b/moved.txt")?;
    assert_eq!(read_file("/mnt/a/b/linked.txt")?, b"move");
    unlink("/mnt/a/b/linked.txt")?;

    write_file("/mnt/legacy.txt", b"legacy")?;
    rename("/mnt/legacy.txt", "/mnt/renamed.txt")?;
    assert_eq!(read_file("/mnt/renamed.txt")?, b"legacy");
    unlink("/mnt/renamed.txt")?;
    info!("host-mounts: [PASS] moves between mounts");
    Ok(())
}

/// Descriptors keep the mount and the access that they were opened with: through `dup()`, as
/// directories of `openat()`, when the guest reuses the number of a closed descriptor, and in a
/// forked child.
fn test_descriptors() -> Result<(), Error> {
    write_file("/mnt/a/b/fd.txt", b"")?;
    let read_only: c_int = open("/mnt/ro/same.txt", O_RDONLY, 0)?;
    let read_write: c_int = open("/mnt/a/b/fd.txt", O_WRONLY, 0)?;
    let duplicate: c_int = dup(read_only)?;
    close(read_only)?;
    // The guest may give the number of the closed descriptor to a descriptor of another mount.
    let reused: c_int = open("/mnt/a/b/fd.txt", O_RDONLY, 0)?;
    expect_error(fchmod(duplicate, S_IRUSR), EROFS, "fchmod through a duplicate");
    fchmod(reused, FILE_MODE)?;
    close(reused)?;

    let directory: c_int = open("/mnt/ro", O_RDONLY | O_DIRECTORY, 0)?;
    let directory_duplicate: c_int = dup(directory)?;
    close(directory)?;
    expect_error(openat(directory_duplicate, "same.txt", O_RDWR, 0), EROFS, "openat for writing");
    let fd: c_int = openat(directory_duplicate, "same.txt", O_RDONLY, 0)?;
    assert_eq!(read_fd(fd)?, b"ro");
    close(fd)?;
    close(directory_duplicate)?;
    let directory: c_int = open("/mnt/a/b", O_RDONLY | O_DIRECTORY, 0)?;
    let fd: c_int = openat(directory, "dirfd.txt", O_CREAT | O_WRONLY | O_TRUNC, FILE_MODE)?;
    close(fd)?;
    unlinkat(directory, "dirfd.txt", 0)?;
    close(directory)?;

    let child: pid_t = bindings::fork::fork();
    assert!(child >= 0, "fork() failed");
    if child == 0 {
        let status: c_int = if inherited_descriptors_keep_access(duplicate, read_write) {
            0
        } else {
            1
        };
        pm::__kcall_exit(status)?;
    }
    let mut status: c_int = 0;
    // SAFETY: `status` is a valid `c_int`.
    let reaped: pid_t = unsafe { bindings::waitpid::waitpid(child, &raw mut status, 0) };
    assert!(
        reaped == child && wifexited(status) && wexitstatus(status) == 0,
        "child failed (status={status:#x})"
    );
    close(duplicate)?;
    close(read_write)?;
    assert_eq!(read_file("/mnt/a/b/fd.txt")?, b"child");
    assert_eq!(read_file("/mnt/ro/same.txt")?, b"ro");
    unlink("/mnt/a/b/fd.txt")?;
    info!("host-mounts: [PASS] descriptors");
    Ok(())
}

/// Returns whether, in a forked child, the inherited descriptor `read_only` still cannot change its
/// file, and the inherited descriptor `read_write` still writes to its own.
fn inherited_descriptors_keep_access(read_only: c_int, read_write: c_int) -> bool {
    // vfsd duplicates the descriptors of the parent asynchronously, so they may not exist yet.
    let mut attempts: u32 = 0;
    let result: Result<(), Error> = loop {
        match fchmod(read_only, S_IRUSR) {
            Err(error) if error.code == ErrorCode::BadFile && attempts < MAX_ATTEMPTS => {
                attempts += 1;
            },
            result => break result,
        }
    };
    result.err().map(|error| error.code) == Some(EROFS)
        && write(read_write, b"child").is_ok_and(|written| written == 5)
}

//==================================================================================================
// Helpers
//==================================================================================================

/// Checks that `result` failed with `expected`, and reports `what` otherwise.
#[track_caller]
fn expect_error<T>(result: Result<T, Error>, expected: ErrorCode, what: &str) {
    assert_eq!(result.err().map(|error| error.code), Some(expected), "{what}");
}

/// Creates `to` as a hard link to `from`.
fn link(from: &str, to: &str) -> Result<(), Error> {
    linkat(AT_FDCWD, from, AT_FDCWD, to, 0)
}

/// Creates `path` as a symbolic link to `target`.
fn symlink(target: &str, path: &str) -> Result<(), Error> {
    symlinkat(target, AT_FDCWD, path)
}

/// Converts a count that a system call returns into a length.
fn count<T: TryInto<usize>>(value: T) -> Result<usize, Error> {
    value
        .try_into()
        .map_err(|_| Error::new(ErrorCode::ValueOverflow, "count does not fit in usize"))
}

/// Reads up to 64 bytes from `fd`, from its current offset.
fn read_fd(fd: c_int) -> Result<Vec<u8>, Error> {
    let mut buffer: [u8; 64] = [0; 64];
    let length: usize = count(read(fd, &mut buffer)?)?;
    Ok(buffer[..length].to_vec())
}

/// Reads the file at `path`, which holds at most 64 bytes.
fn read_file(path: &str) -> Result<Vec<u8>, Error> {
    let fd: c_int = open(path, O_RDONLY, 0)?;
    let contents: Result<Vec<u8>, Error> = read_fd(fd);
    close(fd)?;
    contents
}

/// Creates or replaces the file at `path`, which then holds `contents`.
fn write_file(path: &str, contents: &[u8]) -> Result<(), Error> {
    let fd: c_int = open(path, O_CREAT | O_WRONLY | O_TRUNC, FILE_MODE)?;
    let written: Result<usize, Error> = write(fd, contents).and_then(count);
    close(fd)?;
    assert_eq!(written?, contents.len(), "short write to {path}");
    Ok(())
}

/// Returns the sorted names of the entries of the directory at `path`.
fn list(path: &str) -> Result<Vec<String>, Error> {
    let mut directory: RawDirectory = opendir(&FileSystemPath::new(path)?)?;
    let mut names: Vec<String> = Vec::new();
    while let Some(entry) = readdir(&mut directory)? {
        names.push(entry.file_name()?.to_string());
    }
    closedir(&directory)?;
    names.sort();
    Ok(names)
}
