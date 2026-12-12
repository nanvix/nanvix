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
/// Gets the overrun count of the per-process timer `timerid`: the number of extra expirations of
/// the timer between the generation and the delivery of its last signal that was delivered, up to
/// `DELAYTIMER_MAX`. While a signal of a timer is pending, the timer does not post it again.
///
/// # Parameters
///
/// - `timerid`: ID of the timer.
///
/// # Return Value
///
/// On success, this function returns the overrun count. Otherwise, it returns `-1` and sets `errno`
/// to indicate the error.
///
/// # Errors
///
/// - [`sys::error::ErrorCode::InvalidArgument`] if `timerid` names no timer of the calling process.
///
/// # References
///
/// - <https://pubs.opengroup.org/onlinepubs/9799919799/functions/timer_getoverrun.html>
///
#[trace_syscall]
#[unsafe(no_mangle)]
pub extern "C" fn timer_getoverrun(timerid: timer_t) -> c_int {
    match crate::time::timer_getoverrun(timerid) {
        Ok(overrun) => overrun,
        Err(error) => {
            ::syslog::warn!("timer_getoverrun(): failed (timerid={timerid:?}, error={error:?})");
            // SAFETY: `__errno_location()` returns the address of the `errno` of the caller.
            unsafe { *__errno_location() = error.code.get() };
            -1
        },
    }
}
