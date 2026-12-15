// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Integration test proving that `mmap()` fails with `ENODEV` for a host-mounted file, rather than
//! mapping zeros: it copies a file with positional reads, which do not reach hostfs.

use ::sys::error::{
    Error,
    ErrorCode,
};
use ::sysapi::{
    fcntl::{
        file_access_mode::{
            O_RDONLY,
            O_RDWR,
        },
        file_creation_flags::{
            O_CREAT,
            O_TRUNC,
        },
    },
    ffi::c_int,
    sys_mman::{
        flags::MAP_PRIVATE,
        prot_flags::PROT_READ,
        MAP_FAILED,
    },
    sys_types::{
        c_size_t,
        mode_t,
    },
};
use ::syscall::{
    fcntl,
    unistd,
};

/// Path of the scratch file.
const PATH: &str = "/mnt/mmap-reject.txt";

/// Permission bits for a user read/write scratch file (`0o600`).
const FILE_MODE: mode_t = 0o600;

/// Length of the mapping, which covers the whole scratch file.
const MAP_LENGTH: c_size_t = 4096;

/// Runs the test.
pub fn test() -> Result<(), Error> {
    let fd: c_int = fcntl::open(PATH, O_RDWR | O_CREAT | O_TRUNC, FILE_MODE)?;
    unistd::write(fd, b"hostfs")?;
    unistd::close(fd)?;

    let fd: c_int = fcntl::open(PATH, O_RDONLY, FILE_MODE)?;
    // SAFETY: the mapping is never accessed, and only this thread accesses `errno`.
    let (mapped, errno): (*mut u8, c_int) = unsafe {
        let mapped: *mut u8 = ::syscall::sys::mman::bindings::mmap::mmap(
            ::core::ptr::null_mut(),
            MAP_LENGTH,
            PROT_READ,
            MAP_PRIVATE,
            fd,
            0,
        );
        (mapped, *::syscall::errno::__errno_location())
    };
    unistd::close(fd)?;
    unistd::unlink(PATH)?;

    if mapped != MAP_FAILED || errno != ErrorCode::NoSuchDevice.get() {
        ::syslog::error!("mount-test: mmap() of a host-mounted file gave {mapped:?} ({errno})");
        return Err(Error::new(ErrorCode::InvalidArgument, "mmap() of a host file did not fail"));
    }

    ::syslog::info!("mount-test: [PASS] mmap() of a host-mounted file fails with ENODEV");
    Ok(())
}
