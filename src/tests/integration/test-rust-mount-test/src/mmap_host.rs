// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Integration test proving that `mmap()` maps a host-mounted file privately: the mapping holds the
//! bytes of the file from its offset, and zeros past the end of the file in its last page, and its
//! writes do not reach the file. `mmap()` copies the file into the mapping with positional reads,
//! which vfsd forwards to hostfsd.

use ::sys::error::{
    Error,
    ErrorCode,
};
use ::sysapi::{
    fcntl::{
        file_access_mode::{
            O_RDONLY,
            O_WRONLY,
        },
        file_creation_flags::{
            O_CREAT,
            O_TRUNC,
        },
    },
    ffi::{
        c_int,
        c_void,
    },
    sys_mman::{
        flags::MAP_PRIVATE,
        prot_flags::{
            PROT_READ,
            PROT_WRITE,
        },
        MAP_FAILED,
    },
    sys_types::{
        c_size_t,
        mode_t,
        off_t,
    },
    unistd::file_seek::SEEK_SET,
};
use ::syscall::{
    fcntl,
    sys::mman::bindings::{
        mmap::mmap,
        munmap::munmap,
    },
    unistd,
};

/// Path of the scratch file.
const PATH: &str = "/mnt/mmap-host.bin";

/// Permission bits for a user read/write scratch file (`0o600`).
const FILE_MODE: mode_t = 0o600;

/// Size of a page.
const PAGE_LEN: usize = 4096;

/// Offset in the scratch file of the mapping, which is one page long. The file holds zeros before
/// it.
const MAP_OFFSET: usize = PAGE_LEN;

/// Number of bytes of the scratch file from `MAP_OFFSET`: the file ends inside the page of the
/// mapping.
const TAIL_LEN: usize = 123;

/// Byte that the test writes over the whole mapping.
const FILL: u8 = 0xa5;

/// Runs the test.
pub fn test() -> Result<(), Error> {
    create_file()?;
    test_mapping()?;
    unistd::unlink(PATH)?;
    ::syslog::info!("mount-test: [PASS] mmap() maps a host-mounted file privately");
    Ok(())
}

/// Returns the bytes of the scratch file from `MAP_OFFSET`. None of them is zero.
fn tail() -> [u8; TAIL_LEN] {
    ::core::array::from_fn(|index| (((MAP_OFFSET + index) % 251) + 1) as u8)
}

/// Creates the scratch file: zeros up to `MAP_OFFSET`, and then the bytes of `tail()`.
fn create_file() -> Result<(), Error> {
    let tail: [u8; TAIL_LEN] = tail();
    let fd: c_int = fcntl::open(PATH, O_WRONLY | O_CREAT | O_TRUNC, FILE_MODE)?;
    // A write past the end of the empty file fills the gap with zeros.
    unistd::lseek(fd, MAP_OFFSET as off_t, SEEK_SET)?;
    let mut written: usize = 0;
    while written < TAIL_LEN {
        let count: usize = unistd::write(fd, &tail[written..])? as usize;
        check(count > 0, "write() of the scratch file")?;
        written += count;
    }
    unistd::close(fd)
}

/// Maps a page of the scratch file privately from `MAP_OFFSET`, through a read-only descriptor that
/// is closed once the file is mapped, checks the bytes of the mapping, writes over all of them, and
/// checks that the file did not change.
fn test_mapping() -> Result<(), Error> {
    let fd: c_int = fcntl::open(PATH, O_RDONLY, 0)?;
    // SAFETY: only this thread accesses `errno`.
    let (mapped, errno): (*mut u8, c_int) = unsafe {
        let mapped: *mut u8 = mmap(
            ::core::ptr::null_mut(),
            PAGE_LEN as c_size_t,
            PROT_READ | PROT_WRITE,
            MAP_PRIVATE,
            fd,
            MAP_OFFSET as off_t,
        );
        (mapped, *::syscall::errno::__errno_location())
    };
    unistd::close(fd)?;
    if mapped == MAP_FAILED {
        ::syslog::error!("mount-test: [FAIL] mmap() of a host-mounted file failed ({errno})");
        return Err(Error::new(ErrorCode::InvalidArgument, "mmap() of a host file failed"));
    }

    // SAFETY: `mmap()` mapped a page from `mapped`, readable and writable, which nothing else
    // accesses until it is unmapped below.
    let mapping: &mut [u8] = unsafe { ::core::slice::from_raw_parts_mut(mapped, PAGE_LEN) };
    let holds_file: bool = mapping[..TAIL_LEN] == tail();
    let zero_tail: bool = mapping[TAIL_LEN..].iter().all(|byte| *byte == 0);
    mapping.fill(FILL);
    // SAFETY: the mapping is not accessed past this point, and only this thread accesses `errno`.
    let unmapped: isize = unsafe { munmap(mapped.cast::<c_void>(), PAGE_LEN as c_size_t) };

    check(holds_file, "bytes of a host file in its mapping")?;
    check(zero_tail, "zeros past the end of a host file in its mapping")?;
    check(unmapped == 0, "munmap() of a mapping of a host file")?;
    check_file()
}

/// Checks with `read()` that the scratch file still holds the bytes of `tail()` from `MAP_OFFSET`,
/// and nothing past them.
fn check_file() -> Result<(), Error> {
    let fd: c_int = fcntl::open(PATH, O_RDONLY, 0)?;
    unistd::lseek(fd, MAP_OFFSET as off_t, SEEK_SET)?;
    // Room for more bytes than the file should hold, so that a file that grew is caught.
    let mut contents: [u8; 2 * TAIL_LEN] = [0u8; 2 * TAIL_LEN];
    let mut len: usize = 0;
    while len < contents.len() {
        let count: usize = unistd::read(fd, &mut contents[len..])? as usize;
        if count == 0 {
            break;
        }
        len += count;
    }
    unistd::close(fd)?;
    check(contents[..len] == tail(), "contents of a host file after writes to its mapping")
}

/// Fails unless `condition` holds, naming the failed check `what`.
fn check(condition: bool, what: &str) -> Result<(), Error> {
    if condition {
        return Ok(());
    }
    ::syslog::error!("mount-test: [FAIL] {what}");
    Err(Error::new(ErrorCode::InvalidArgument, "mmap() check failed"))
}
