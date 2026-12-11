// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use ::sys::error::ErrorCode;
use ::sysapi::{
    errno::__errno_location,
    ffi::c_int,
    sys_types::timer_t,
    time::itimerspec,
};
use ::syslog::trace_syscall;

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Gets the time until the next expiration of the per-process timer `timerid`, which is zero for a
/// disarmed timer, and its interval.
///
/// # Parameters
///
/// - `timerid`: ID of the timer.
/// - `curr_value`: Storage for the setting of the timer.
///
/// # Return Value
///
/// On success, this function returns zero. Otherwise, it returns `-1` and sets `errno` to indicate
/// the error.
///
/// # Errors
///
/// - [`ErrorCode::BadAddress`] if `curr_value` is null.
/// - [`ErrorCode::InvalidArgument`] if `timerid` names no timer of the calling process.
///
/// # Safety
///
/// This function is unsafe because it dereferences a raw pointer. It is safe to call it if
/// `curr_value` is null or points to writable storage for an `itimerspec`.
///
/// # References
///
/// - <https://pubs.opengroup.org/onlinepubs/9799919799/functions/timer_gettime.html>
///
#[trace_syscall]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn timer_gettime(timerid: timer_t, curr_value: *mut itimerspec) -> c_int {
    if curr_value.is_null() {
        ::syslog::warn!("timer_gettime(): invalid curr_value pointer");
        *__errno_location() = ErrorCode::BadAddress.get();
        return -1;
    }

    match crate::time::timer_gettime(timerid) {
        Ok(setting) => {
            // SAFETY: `curr_value` is not null, and the caller guarantees that it points to
            // writable storage for an `itimerspec`.
            unsafe { curr_value.write(setting) };
            0
        },
        Err(error) => {
            ::syslog::warn!("timer_gettime(): failed (timerid={timerid:?}, error={error:?})");
            *__errno_location() = error.code.get();
            -1
        },
    }
}
