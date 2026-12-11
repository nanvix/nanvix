// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use ::sysapi::{
    errno::__errno_location,
    ffi::c_int,
    sys_types::timer_t,
};
use ::syslog::trace_syscall;

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Deletes the per-process timer `timerid`. A signal that the timer posted and that is still
/// pending stays pending.
///
/// # Parameters
///
/// - `timerid`: ID of the timer.
///
/// # Return Value
///
/// On success, this function returns zero. Otherwise, it returns `-1` and sets `errno` to indicate
/// the error.
///
/// # Errors
///
/// - [`sys::error::ErrorCode::InvalidArgument`] if `timerid` names no timer of the calling process.
///
/// # References
///
/// - <https://pubs.opengroup.org/onlinepubs/9799919799/functions/timer_delete.html>
///
#[trace_syscall]
#[unsafe(no_mangle)]
pub extern "C" fn timer_delete(timerid: timer_t) -> c_int {
    match crate::time::timer_delete(timerid) {
        Ok(()) => 0,
        Err(error) => {
            ::syslog::warn!("timer_delete(): failed (timerid={timerid:?}, error={error:?})");
            // SAFETY: `__errno_location()` returns the address of the `errno` of the caller.
            unsafe { *__errno_location() = error.code.get() };
            -1
        },
    }
}
