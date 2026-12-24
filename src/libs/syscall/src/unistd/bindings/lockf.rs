// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::errno::__errno_location;
use ::sys::error::Error;
use ::sysapi::{
    ffi::c_int,
    sys_types::off_t,
    unistd::lockf_command::F_LOCK,
};
use ::syslog::trace_libcall;

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Locks, unlocks, or tests a section of the file that `fd` refers to, as a write lock of the
/// calling process that `fcntl()` sets. The section starts at the offset of `fd`, and it holds the
/// `len` bytes from the offset on if `len` is positive, the `len` bytes before the offset if `len`
/// is negative, or every byte to the end of the file, however far the file grows, if `len` is zero.
/// With `F_LOCK`, this is a cancellation point: it checks for a cancellation request on entry, and
/// again when a caught signal ended its wait for the lock.
///
/// # Parameters
///
/// - `fd`: Descriptor of the file, which must be open for writing to lock the section.
/// - `cmd`: `F_LOCK` to lock the section once no other process locks a byte of it, `F_TLOCK` to
///   lock it or fail at once, `F_ULOCK` to unlock it, or `F_TEST` to test whether another process
///   locks a byte of it.
/// - `len`: Length of the section.
///
/// # Returns
///
/// Upon successful completion, `0` is returned. Otherwise, `-1` is returned and `errno` is set to
/// indicate the error.
///
/// # Safety
///
/// This function is unsafe because it may modify `errno`. It is safe to call provided that access
/// to `errno` is synchronized with other threads that may modify it.
///
#[unsafe(no_mangle)]
#[trace_libcall]
pub unsafe extern "C" fn lockf(fd: c_int, cmd: c_int, len: off_t) -> c_int {
    if cmd == F_LOCK {
        crate::pthread::testcancel();
    }
    let result: Result<(), Error> = crate::fcntl::lockf(fd, cmd, len);
    // Only `F_LOCK` waits, and is thus a cancellation point.
    let result: Result<(), Error> = if cmd == F_LOCK {
        crate::pthread::testcancel_if_interrupted(result)
    } else {
        result
    };
    match result {
        Ok(()) => 0,
        Err(error) => {
            // A locked section is an expected outcome of `F_TLOCK` and `F_TEST`, which must not
            // flood the log.
            ::syslog::trace!("lockf(): failed (fd={fd}, cmd={cmd}, len={len}, {error:?})");
            *__errno_location() = error.code.get();
            -1
        },
    }
}
