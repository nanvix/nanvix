// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::errno::__errno_location;
use ::sysapi::ffi::c_int;
use ::syslog::trace_libcall;

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Applies or removes an advisory lock on the open file that `fd` refers to. The lock belongs to
/// the open file description of `fd`, which the descriptors that `dup()` and `fork()` make share,
/// and lasts until it is removed or until the last of these descriptors is closed. Converting a
/// lock to the other kind is not atomic, as on Linux.
///
/// # Parameters
///
/// - `fd`: Descriptor of the file.
/// - `operation`: `LOCK_SH` for a shared lock, `LOCK_EX` for an exclusive lock, or `LOCK_UN` to
///   remove the lock, with `LOCK_NB` to fail instead of waiting for a lock that conflicts.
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
pub unsafe extern "C" fn flock(fd: c_int, operation: c_int) -> c_int {
    match super::flock(fd, operation) {
        Ok(()) => 0,
        Err(error) => {
            // A conflict is an expected outcome of `LOCK_NB`, which must not flood the log.
            ::syslog::trace!("flock(): failed (fd={fd}, operation={operation:#x}, {error:?})");
            *__errno_location() = error.code.get();
            -1
        },
    }
}
