// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Positional I/O tests over hostfs: `pread()` and `pwrite()` read and write the bytes at their
//! offset, also across several requests and past the end of the file, leave the file offset
//! unchanged, fail with `EBADF`, as `read()` and `write()` do, on descriptors whose access mode does
//! not permit them, and `pread()` of a directory fails with `EISDIR`. Through a descriptor opened
//! with `O_APPEND`, `pwrite()` writes at its offset too, while `write()` appends wherever the file
//! offset is, and `F_SETFL` sets and clears `O_APPEND`.

use ::sys::error::{
    Error,
    ErrorCode,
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
        file_control_request::{
            F_GETFL,
            F_SETFL,
        },
        file_creation_flags::{
            O_CREAT,
            O_DIRECTORY,
            O_TRUNC,
        },
        file_status_flags::O_APPEND,
    },
    ffi::c_int,
    sys_stat::file_mode::S_IRWXU,
    sys_types::{
        c_size_t,
        mode_t,
        off_t,
    },
    unistd::file_seek::{
        SEEK_CUR,
        SEEK_SET,
    },
};
use ::syscall::{
    fcntl,
    unistd,
};

/// Path of the file that the build writes into the mounted directory, from the host.
const SEEDED_PATH: &str = "/mnt/input.txt";

/// Contents of the seeded file.
const SEEDED_DATA: &[u8] = b"mount-test-input\n";

/// Path of the scratch file.
const PATH: &str = "/mnt/test-positional-io.txt";

/// Path of the scratch directory.
const DIRECTORY: &str = "/mnt/test-positional-io.dir";

/// Permission bits for a user read/write scratch file (`0o600`).
const FILE_MODE: mode_t = 0o600;

/// Initial contents of the scratch file, longer than the data of one request.
const DATA: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";

/// Bytes that `pwrite()` writes into the scratch file, more than one request carries.
const PATCH: &[u8] = b"<positional-write-payload>";

/// Offset at which `PATCH` is written.
const PATCH_OFFSET: usize = 20;

/// Bytes that `pwrite()` writes past the end of the scratch file.
const TAIL: &[u8] = b"END";

/// Offset at which `TAIL` is written, past the end of `DATA`.
const TAIL_OFFSET: usize = 70;

/// File offset that the positional calls leave unchanged.
const FILE_OFFSET: usize = 5;

/// Offsets at which the I/O that the access mode does not permit starts: within the scratch file,
/// at its end, and past it.
const ACCESS_OFFSETS: [off_t; 4] = [0, 2, 4, 10];

/// Runs the test.
pub fn test() -> Result<(), Error> {
    test_seeded_file()?;
    test_scratch_file()?;
    test_access_modes()?;
    test_append_descriptor()?;
    test_append_flag_changes()?;
    ::syslog::info!(
        "mount-test: [PASS] pread() and pwrite() use their offset, not the file offset"
    );
    Ok(())
}

/// Reads with `pread()` a file that the host created.
fn test_seeded_file() -> Result<(), Error> {
    let fd: c_int = fcntl::open(SEEDED_PATH, O_RDONLY, 0)?;
    let mut buffer: [u8; 64] = [0u8; 64];
    let count: usize = unistd::pread(fd, &mut buffer, 6)? as usize;
    check(buffer[..count] == SEEDED_DATA[6..], "pread() of a host file")?;
    let count: usize = unistd::pread(fd, &mut buffer, SEEDED_DATA.len() as off_t)? as usize;
    check(count == 0, "pread() at the end of a host file")?;
    check(unistd::lseek(fd, 0, SEEK_CUR)? == 0, "file offset after pread() of a host file")?;
    unistd::close(fd)
}

/// Reads and writes a scratch file with `pread()` and `pwrite()`, then checks that `write()` and
/// `read()` still use the file offset.
fn test_scratch_file() -> Result<(), Error> {
    let fd: c_int = fcntl::open(PATH, O_RDWR | O_CREAT | O_TRUNC, FILE_MODE)?;
    check(unistd::write(fd, DATA)? as usize == DATA.len(), "write() of the scratch file")?;
    unistd::lseek(fd, FILE_OFFSET as off_t, SEEK_SET)?;

    // A read that spans several requests, one that crosses the end of the file, and one past it.
    let mut buffer: [u8; 48] = [0u8; 48];
    let count: usize = unistd::pread(fd, &mut buffer, 10)? as usize;
    check(buffer[..count] == DATA[10..58], "pread() across requests")?;
    let count: usize = unistd::pread(fd, &mut buffer, 50)? as usize;
    check(buffer[..count] == DATA[50..], "pread() across the end of the file")?;
    let count: usize = unistd::pread(fd, &mut buffer, 100)? as usize;
    check(count == 0, "pread() past the end of the file")?;

    // A write that spans several requests, and one past the end of the file.
    let count: usize = unistd::pwrite(fd, PATCH, PATCH_OFFSET as off_t)? as usize;
    check(count == PATCH.len(), "pwrite() across requests")?;
    let count: usize = unistd::pwrite(fd, TAIL, TAIL_OFFSET as off_t)? as usize;
    check(count == TAIL.len(), "pwrite() past the end of the file")?;

    // A negative offset is invalid.
    check(is_invalid(unistd::pread(fd, &mut buffer, -1)), "pread() at a negative offset")?;
    check(is_invalid(unistd::pwrite(fd, TAIL, -1)), "pwrite() at a negative offset")?;

    // The file offset did not move, so a write lands there.
    let offset: off_t = unistd::lseek(fd, 0, SEEK_CUR)?;
    check(offset == FILE_OFFSET as off_t, "file offset after positional I/O")?;
    check(unistd::write(fd, b"#")? == 1, "write() at the file offset")?;

    // The file holds every write at its offset, and zeros in the gap before the tail.
    let mut expected: [u8; TAIL_OFFSET + TAIL.len()] = [0u8; TAIL_OFFSET + TAIL.len()];
    expected[..DATA.len()].copy_from_slice(DATA);
    expected[FILE_OFFSET] = b'#';
    expected[PATCH_OFFSET..PATCH_OFFSET + PATCH.len()].copy_from_slice(PATCH);
    expected[TAIL_OFFSET..].copy_from_slice(TAIL);
    unistd::lseek(fd, 0, SEEK_SET)?;
    let mut contents: [u8; 128] = [0u8; 128];
    let count: usize = unistd::read(fd, &mut contents)? as usize;
    check(contents[..count] == expected, "contents after positional writes")?;

    unistd::close(fd)?;
    unistd::unlink(PATH)
}

/// Checks that `read()` and `pread()` fail with `EBADF` on a descriptor that is not open for
/// reading, and `write()` and `pwrite()` on one that is not open for writing, wherever they start,
/// also at and past the end of the file and through a duplicate, and leave the file and the file
/// offset unchanged, and that `pread()` of a directory fails with `EISDIR`.
fn test_access_modes() -> Result<(), Error> {
    let mut buffer: [u8; 4] = [0u8; 4];
    let fd: c_int = fcntl::open(PATH, O_WRONLY | O_CREAT | O_TRUNC, FILE_MODE)?;
    check(unistd::write(fd, b"abcd")? == 4, "write() of the scratch file")?;
    let duplicate: c_int = unistd::dup(fd)?;
    for offset in ACCESS_OFFSETS {
        for fd in [fd, duplicate] {
            unistd::lseek(fd, offset, SEEK_SET)?;
            check(is_bad_file(unistd::read(fd, &mut buffer)), "read() of a write-only host file")?;
            let result: Result<c_size_t, Error> = unistd::pread(fd, &mut buffer, offset);
            check(is_bad_file(result), "pread() of a write-only host file")?;
            check(unistd::lseek(fd, 0, SEEK_CUR)? == offset, "file offset after failed reads")?;
        }
    }
    unistd::close(duplicate)?;
    unistd::close(fd)?;

    let fd: c_int = fcntl::open(PATH, O_RDONLY, 0)?;
    let duplicate: c_int = unistd::dup(fd)?;
    for offset in ACCESS_OFFSETS {
        for fd in [fd, duplicate] {
            unistd::lseek(fd, offset, SEEK_SET)?;
            check(is_bad_file(unistd::write(fd, TAIL)), "write() of a read-only host file")?;
            let result: Result<c_size_t, Error> = unistd::pwrite(fd, TAIL, offset);
            check(is_bad_file(result), "pwrite() of a read-only host file")?;
            check(unistd::lseek(fd, 0, SEEK_CUR)? == offset, "file offset after failed writes")?;
        }
    }
    let count: usize = unistd::pread(fd, &mut buffer, 0)? as usize;
    check(buffer[..count] == *b"abcd", "contents after failed writes")?;
    unistd::close(duplicate)?;
    unistd::close(fd)?;
    unistd::unlink(PATH)?;

    ::syscall::sys::stat::mkdir(DIRECTORY, S_IRWXU)?;
    let fd: c_int = fcntl::openat(AT_FDCWD, DIRECTORY, O_RDONLY | O_DIRECTORY, 0)?;
    let result: Result<c_size_t, Error> = unistd::pread(fd, &mut buffer, 0);
    unistd::close(fd)?;
    fcntl::unlinkat(AT_FDCWD, DIRECTORY, AT_REMOVEDIR)?;
    check(
        result.is_err_and(|error| error.code == ErrorCode::IsDirectory),
        "pread() of a host directory",
    )
}

/// Checks that `pwrite()` through a descriptor opened with `O_APPEND` writes at its offset and
/// leaves the file offset unchanged, that `write()` through it appends wherever the file offset
/// is, and that `O_APPEND` may come with `O_TRUNC`.
fn test_append_descriptor() -> Result<(), Error> {
    let fd: c_int = fcntl::open(PATH, O_WRONLY | O_CREAT | O_TRUNC, FILE_MODE)?;
    check(unistd::write(fd, b"abcd")? == 4, "write() of the scratch file")?;
    unistd::close(fd)?;

    let fd: c_int = fcntl::open(PATH, O_RDWR | O_APPEND, 0)?;
    check(unistd::pwrite(fd, b"Z", 1)? == 1, "pwrite() through an O_APPEND descriptor")?;
    let offset: off_t = unistd::lseek(fd, 0, SEEK_CUR)?;
    check(offset == 0, "file offset after pwrite() through an O_APPEND descriptor")?;
    check(unistd::write(fd, b"e")? == 1, "write() through an O_APPEND descriptor")?;
    check(unistd::lseek(fd, 0, SEEK_CUR)? == 5, "file offset after an append")?;
    let mut contents: [u8; 8] = [0u8; 8];
    let count: usize = unistd::pread(fd, &mut contents, 0)? as usize;
    check(contents[..count] == *b"aZcde", "contents after writes through O_APPEND")?;
    unistd::close(fd)?;

    let fd: c_int = fcntl::open(PATH, O_RDWR | O_TRUNC | O_APPEND, 0)?;
    check(unistd::write(fd, b"xy")? == 2, "write() after O_TRUNC | O_APPEND")?;
    let count: usize = unistd::pread(fd, &mut contents, 0)? as usize;
    check(contents[..count] == *b"xy", "contents after O_TRUNC | O_APPEND")?;
    unistd::close(fd)?;
    unistd::unlink(PATH)
}

/// Checks that `F_SETFL` sets `O_APPEND` on a descriptor opened without it, which `F_GETFL` then
/// reports, and that `write()` appends until `F_SETFL` clears it again.
fn test_append_flag_changes() -> Result<(), Error> {
    let fd: c_int = fcntl::open(PATH, O_RDWR | O_CREAT | O_TRUNC, FILE_MODE)?;
    check(unistd::write(fd, b"ab")? == 2, "write() of the scratch file")?;
    fcntl::fcntl(fd, F_SETFL, Some(O_APPEND))?;
    check(fcntl::fcntl(fd, F_GETFL, None)? & O_APPEND != 0, "F_GETFL after F_SETFL(O_APPEND)")?;
    unistd::lseek(fd, 0, SEEK_SET)?;
    check(unistd::write(fd, b"c")? == 1, "write() after F_SETFL(O_APPEND)")?;
    check(unistd::lseek(fd, 0, SEEK_CUR)? == 3, "file offset after an append")?;

    fcntl::fcntl(fd, F_SETFL, Some(0))?;
    check(fcntl::fcntl(fd, F_GETFL, None)? & O_APPEND == 0, "F_GETFL after F_SETFL(0)")?;
    unistd::lseek(fd, 0, SEEK_SET)?;
    check(unistd::write(fd, b"X")? == 1, "write() after F_SETFL(0)")?;
    let mut contents: [u8; 8] = [0u8; 8];
    let count: usize = unistd::pread(fd, &mut contents, 0)? as usize;
    check(contents[..count] == *b"Xbc", "contents after F_SETFL changes")?;
    unistd::close(fd)?;
    unistd::unlink(PATH)
}

/// Tells whether a call failed with `EINVAL`.
fn is_invalid(result: Result<c_size_t, Error>) -> bool {
    result.is_err_and(|error| error.code == ErrorCode::InvalidArgument)
}

/// Tells whether a call failed with `EBADF`.
fn is_bad_file(result: Result<c_size_t, Error>) -> bool {
    result.is_err_and(|error| error.code == ErrorCode::BadFile)
}

/// Fails unless `condition` holds, naming the failed check `what`.
fn check(condition: bool, what: &str) -> Result<(), Error> {
    if condition {
        return Ok(());
    }
    ::syslog::error!("mount-test: [FAIL] {what}");
    Err(Error::new(ErrorCode::InvalidArgument, "positional I/O check failed"))
}
