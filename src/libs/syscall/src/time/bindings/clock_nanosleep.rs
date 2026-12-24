// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use ::core::mem::MaybeUninit;
use ::sys::error::ErrorCode;
use ::sysapi::{
    ffi::c_int,
    sys_types::clockid_t,
    time::{
        timespec,
        TIMER_ABSTIME,
    },
};
use ::syslog::trace_syscall;

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Suspends the calling thread until the time interval `req` elapses or, if `flags` contains
/// `TIMER_ABSTIME`, until the clock `clock_id` reaches the absolute time `req`. A signal whose
/// action is to invoke a handler cuts the sleep short, even if the handler was installed with
/// `SA_RESTART`. Only `CLOCK_REALTIME` and `CLOCK_MONOTONIC` can be slept on. This is a
/// cancellation point.
///
/// # Parameters
///
/// - `clock_id`: Clock against which the sleep is measured.
/// - `flags`: `TIMER_ABSTIME` if `req` is an absolute time of the clock, or zero if `req` is an
///   interval relative to the current time. Other bits are ignored.
/// - `req`: Requested time interval or absolute time.
/// - `rem`: Storage for the unslept interval of a relative sleep that a signal interrupts, or null.
///   It is written only in that case and never read, so it may be uninitialized or point to the
///   same object as `req`. Absolute sleeps ignore it. The time that the signal handler runs for
///   does not count as slept.
///
/// # Return Value
///
/// On success, this function returns zero. Otherwise, it returns an error number. In either case,
/// it leaves `errno` unchanged.
///
/// # Errors
///
/// - [`ErrorCode::BadAddress`] if `req` is null.
/// - [`ErrorCode::Interrupted`] if a caught signal interrupted the sleep.
/// - [`ErrorCode::InvalidArgument`] if `req` has a negative number of seconds or a number of
///   nanoseconds outside `[0, 1_000_000_000)`, or if `clock_id` names an unknown clock, the
///   CPU-time clock of the calling thread, or the CPU-time clock of another process or thread.
/// - [`ErrorCode::OperationNotSupported`] if `clock_id` names the CPU-time clock of the calling
///   process.
///
/// # Safety
///
/// This function is unsafe because it dereferences raw pointers. It is safe to call it if `req` is
/// null or points to a valid `timespec`, and if `rem` is null or points to writable storage for a
/// `timespec`. Absolute sleeps never access `rem`, so it may then hold any value.
///
/// # References
///
/// - <https://pubs.opengroup.org/onlinepubs/9799919799/functions/clock_nanosleep.html>
///
#[trace_syscall]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn clock_nanosleep(
    clock_id: clockid_t,
    flags: c_int,
    req: *const timespec,
    rem: *mut timespec,
) -> c_int {
    crate::pthread::testcancel();

    if req.is_null() {
        ::syslog::warn!("clock_nanosleep(): invalid req pointer");
        return ErrorCode::BadAddress.get();
    }

    // Copy the request before borrowing `rem`, because both may point to the same object.
    // SAFETY: `req` is not null, and the caller guarantees that it points to a valid `timespec`.
    let req: timespec = unsafe { *req };
    // An absolute sleep ignores `rem`, which may then be invalid, so it is not borrowed at all.
    // Otherwise, it is borrowed as possibly uninitialized storage, because it is only ever written.
    let rem: Option<&mut MaybeUninit<timespec>> = if (flags & TIMER_ABSTIME) != 0 {
        None
    } else {
        // SAFETY: The caller guarantees that `rem` is null or points to writable storage for a
        // `timespec`.
        unsafe { rem.cast::<MaybeUninit<timespec>>().as_mut() }
    };

    match crate::pthread::testcancel_if_interrupted(crate::time::clock_nanosleep(
        clock_id, flags, &req, rem,
    )) {
        Ok(()) => 0,
        Err(error) => {
            ::syslog::warn!(
                "clock_nanosleep(): failed (clock_id={clock_id:?}, flags={flags:?}, req={req:?}, \
                 error={error:?})"
            );
            error.code.get()
        },
    }
}
