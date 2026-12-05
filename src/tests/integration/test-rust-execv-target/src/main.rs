// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

#![no_std]
#![no_main]

//==================================================================================================
// Imports
//==================================================================================================

// Must come first.
extern crate libc_string;
extern crate nvx;
extern crate nvx_crt0;

use ::config::kernel::MUTEX_OPEN_MAX;
use ::core::sync::atomic::Ordering;
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    kcall::pm::{
        __kcall_lock_mutex,
        __kcall_unlock_mutex,
    },
    pm::MutexAddress,
    time::SystemTime,
};
use ::sysapi::{
    fcntl::file_control_request::F_GETFD,
    unistd::STDOUT_FILENO,
};
use ::syscall::{
    fcntl,
    unistd,
};

//==================================================================================================
// Constants
//==================================================================================================

/// Path of this program in the mounted ramfs (mounted at the filesystem root).
const SELF_PATH: &str = "/target";
/// Third command-line argument with which this program marks the image that it re-executes.
const REEXEC_MARKER: &str = "reexec";
/// Index in [`MUTEX_KEYS`] of the mutex that this program holds across its re-execution. The
/// elements before it key the mutexes that fill every slot of the re-executed image.
const HELD_MUTEX: usize = MUTEX_OPEN_MAX;

//==================================================================================================
// Global Variables
//==================================================================================================

/// Keys of the mutexes that this program locks. The kernel keys a mutex by its user address, so
/// only the address of each element matters, and re-executing this program places each element at
/// the same address in the new image.
static MUTEX_KEYS: [u8; MUTEX_OPEN_MAX + 1] = [0; MUTEX_OPEN_MAX + 1];

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Returns the second command-line argument, which carries the descriptor number opened by the
/// image that called `execv()`.
fn inherited_fd_arg() -> Result<&'static str, Error> {
    let argc: i32 = ::nvx_crt0::ARGC.load(Ordering::SeqCst);
    if argc < 2 {
        ::syslog::error!("execv-target: missing inherited fd argument (argc={argc})");
        return Err(Error::new(ErrorCode::InvalidArgument, "missing inherited fd argument"));
    }
    let argv: *const *const u8 = ::nvx_crt0::ARGV.load(Ordering::SeqCst) as *const *const u8;
    if argv.is_null() {
        ::syslog::error!("execv-target: argv is null");
        return Err(Error::new(ErrorCode::InvalidArgument, "argv is null"));
    }
    let arg: *const u8 = unsafe { *argv.add(1) };
    if arg.is_null() {
        ::syslog::error!("execv-target: fd argument is null");
        return Err(Error::new(ErrorCode::InvalidArgument, "fd argument is null"));
    }
    unsafe { ::core::ffi::CStr::from_ptr(arg.cast()) }
        .to_str()
        .map_err(|_| {
            ::syslog::error!("execv-target: fd argument is not UTF-8");
            Error::new(ErrorCode::InvalidArgument, "fd argument is not UTF-8")
        })
}

/// Parses a non-negative decimal file descriptor.
fn parse_fd(arg: &str) -> Result<i32, Error> {
    let mut value: i32 = 0;
    if arg.is_empty() {
        ::syslog::error!("execv-target: empty fd argument");
        return Err(Error::new(ErrorCode::InvalidArgument, "empty fd argument"));
    }
    for byte in arg.bytes() {
        if !byte.is_ascii_digit() {
            ::syslog::error!("execv-target: fd argument is not decimal (arg={arg:?})");
            return Err(Error::new(ErrorCode::InvalidArgument, "fd argument is not decimal"));
        }
        let digit: i32 = i32::from(byte - b'0');
        value = value
            .checked_mul(10)
            .and_then(|value| value.checked_add(digit))
            .ok_or_else(|| Error::new(ErrorCode::InvalidArgument, "fd argument overflowed"))?;
    }
    Ok(value)
}

/// Reports whether this image is the re-execution of this program, which the image that called
/// `execv()` marks with [`REEXEC_MARKER`] as the third command-line argument.
fn is_reexecution() -> bool {
    if ::nvx_crt0::ARGC.load(Ordering::SeqCst) < 3 {
        return false;
    }
    let argv: *const *const u8 = ::nvx_crt0::ARGV.load(Ordering::SeqCst) as *const *const u8;
    if argv.is_null() {
        return false;
    }
    // SAFETY: the runtime publishes `ARGC` entries in `ARGV`, so the third one exists.
    let arg: *const u8 = unsafe { *argv.add(2) };
    // SAFETY: a non-null argument points to a NUL-terminated string.
    !arg.is_null()
        && unsafe { ::core::ffi::CStr::from_ptr(arg.cast()) }.to_bytes() == REEXEC_MARKER.as_bytes()
}

/// Returns the address of the mutex keyed by element `index` of [`MUTEX_KEYS`].
fn mutex(index: usize) -> MutexAddress {
    MutexAddress::from(::core::ptr::from_ref(&MUTEX_KEYS[index]) as usize)
}

/// Locks the mutex keyed by element `index` of [`MUTEX_KEYS`] without blocking, so that a mutex
/// that is already locked fails the test instead of hanging it.
fn try_lock(index: usize) -> Result<(), Error> {
    // A deadline in the past makes the kernel fail instead of waiting for a locked mutex.
    __kcall_lock_mutex(mutex(index), Some(SystemTime::default())).map_err(|error| {
        ::syslog::error!("execv-target: failed to lock mutex (index={index}, error={error:?})");
        error
    })
}

/// Re-executes this program while holding a mutex, which the new image must not inherit. On
/// success, this function does not return.
fn reexecute_holding_mutex(fd_arg: &str) -> Result<(), Error> {
    try_lock(HELD_MUTEX)?;
    let error: Error = unistd::do_execv(SELF_PATH, &["target", fd_arg, REEXEC_MARKER], &[]);
    ::syslog::error!("execv-target: execv({SELF_PATH}) failed: {error:?}");
    Err(error)
}

/// Checks that the image that re-executed this program left no mutex behind: none takes a slot of
/// this image, and the one that it held across `execv()` is free.
fn check_no_inherited_mutexes() -> Result<(), Error> {
    // Fill every slot before touching the held mutex, whose surviving entry a lock would reuse.
    for index in 0..MUTEX_OPEN_MAX {
        try_lock(index)?;
    }
    for index in 0..MUTEX_OPEN_MAX {
        __kcall_unlock_mutex(mutex(index))?;
    }
    // A surviving entry would still be locked by the thread that called `execv()`.
    try_lock(HELD_MUTEX)?;
    __kcall_unlock_mutex(mutex(HELD_MUTEX))
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Entry point of the target program loaded by the `execv()` test. It writes the success sentinel
/// to the standard output and exits, demonstrating that `execv()` replaced the calling image with
/// this distinct program. Before that, it re-executes itself while holding a mutex, and the new
/// image checks that it did not inherit any mutex of the old one.
///
#[unsafe(no_mangle)]
pub fn main() -> Result<(), Error> {
    let fd_arg: &str = inherited_fd_arg()?;
    let fd: i32 = parse_fd(fd_arg)?;
    match fcntl::fcntl(fd, F_GETFD, None) {
        Ok(_) => {
            ::syslog::error!("execv-target: FD_CLOEXEC descriptor survived (fd={fd})");
            unistd::write(STDOUT_FILENO, "failed".as_bytes())?;
            return Err(Error::new(
                ErrorCode::InvalidFileDescriptor,
                "FD_CLOEXEC descriptor survived",
            ));
        },
        Err(error)
            if matches!(error.code, ErrorCode::InvalidFileDescriptor | ErrorCode::BadFile) => {},
        Err(error) => {
            ::syslog::error!("execv-target: fcntl(F_GETFD) failed unexpectedly (error={error:?})");
            return Err(error);
        },
    }

    if !is_reexecution() {
        return reexecute_holding_mutex(fd_arg);
    }
    check_no_inherited_mutexes()?;

    let magic_string: &[u8] = "ok".as_bytes();
    unistd::write(STDOUT_FILENO, magic_string)?;

    Ok(())
}
