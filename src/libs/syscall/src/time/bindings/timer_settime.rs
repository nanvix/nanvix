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
/// Arms or disarms the per-process timer `timerid`. A zero `it_value` disarms the timer.
/// Otherwise, the timer expires once `it_value` elapses or, if `flags` contains `TIMER_ABSTIME`,
/// once the clock of the timer reaches `it_value`, at once if that time has passed; it then expires
/// once per `it_interval`, unless `it_interval` is zero.
///
/// Timers set relative to the current time run on the monotonic clock, so they keep their remaining
/// time when the real-time clock jumps, as when a snapshot is restored.
///
/// # Parameters
///
/// - `timerid`: ID of the timer.
/// - `flags`: `TIMER_ABSTIME` if `new_value->it_value` is an absolute time of the clock of the
///   timer, or zero if it is an interval relative to the current time.
/// - `new_value`: New setting.
/// - `old_value`: Storage for the previous setting, or null.
///
/// # Return Value
///
/// On success, this function returns zero. Otherwise, it returns `-1` and sets `errno` to indicate
/// the error.
///
/// # Errors
///
/// - [`ErrorCode::InvalidArgument`] if `timerid` names no timer of the calling process, if `flags`
///   is neither zero nor `TIMER_ABSTIME`, or if `new_value` is null or holds a negative number of
///   seconds, a number of nanoseconds outside `[0, 1_000_000_000)`, or an expiration out of the
///   range of the clock. The timer is left unchanged then.
///
/// # Safety
///
/// This function is unsafe because it dereferences raw pointers. It is safe to call it if
/// `new_value` is null or points to a valid `itimerspec`, and if `old_value` is null or points to
/// writable storage for an `itimerspec`.
///
/// # References
///
/// - <https://pubs.opengroup.org/onlinepubs/9799919799/functions/timer_settime.html>
///
#[trace_syscall]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn timer_settime(
    timerid: timer_t,
    flags: c_int,
    new_value: *const itimerspec,
    old_value: *mut itimerspec,
) -> c_int {
    if new_value.is_null() {
        ::syslog::warn!("timer_settime(): invalid new_value pointer");
        *__errno_location() = ErrorCode::InvalidArgument.get();
        return -1;
    }

    // Copy the new setting before writing `old_value`, because both may point to the same object.
    // SAFETY: `new_value` is not null, and the caller guarantees that it points to a valid
    // `itimerspec`.
    let new_value: itimerspec = unsafe { *new_value };
    match crate::time::timer_settime(timerid, flags, &new_value) {
        Ok(old_setting) => {
            if !old_value.is_null() {
                // SAFETY: `old_value` is not null, and the caller guarantees that it points to
                // writable storage for an `itimerspec`.
                unsafe { old_value.write(old_setting) };
            }
            0
        },
        Err(error) => {
            ::syslog::warn!(
                "timer_settime(): failed (timerid={timerid:?}, flags={flags:?}, \
                 new_value={new_value:?}, error={error:?})"
            );
            *__errno_location() = error.code.get();
            -1
        },
    }
}
