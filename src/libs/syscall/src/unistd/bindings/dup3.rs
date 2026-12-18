// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::errno::__errno_location;
use ::sysapi::ffi::c_int;
use ::syslog::trace_syscall;

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Duplicates a file descriptor to a specified file descriptor, with the descriptor flags that
/// `flags` requests. The `dup3()` function is equivalent to `dup2()`, except that it fails if
/// `oldfd` equals `newfd`, and that the `FD_CLOEXEC` and `FD_CLOFORK` flags of `newfd` are those that
/// `flags` requests, which are set atomically: `O_CLOEXEC` sets `FD_CLOEXEC` and `O_CLOFORK` sets
/// `FD_CLOFORK`.
///
/// # Parameters
///
/// - `oldfd`: File descriptor to duplicate.
/// - `newfd`: Target file descriptor number. If this file descriptor is already open, it is closed
///   first.
/// - `flags`: Bitwise OR of zero or more of `O_CLOEXEC` and `O_CLOFORK`.
///
/// # Returns
///
/// The `dup3()` function returns the new file descriptor (`newfd`) on success. On error, it returns
/// `-1` and sets `errno` to indicate the error: `EINVAL` if `oldfd` equals `newfd` or `flags` has
/// another bit set, and `EBADF` if `oldfd` is not an open file descriptor or `newfd` is out of range.
///
/// # Safety
///
/// This function is unsafe because it modifies global state.
///
/// It is safe to call this function if and only if access to `errno` is synchronized with other
/// threads that may modify it.
///
#[trace_syscall]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dup3(oldfd: c_int, newfd: c_int, flags: c_int) -> c_int {
    match crate::unistd::dup3(oldfd, newfd, flags) {
        Ok(fd) => fd,
        Err(error) => {
            ::syslog::warn!("dup3(): failed ({:?})", error);
            unsafe {
                *__errno_location() = error.code.get();
            }
            -1
        },
    }
}
