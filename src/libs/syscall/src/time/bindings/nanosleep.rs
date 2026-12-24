// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use ::core::mem::MaybeUninit;
use ::sys::error::ErrorCode;
use ::sysapi::{
    ffi::c_int,
    time::timespec,
};
use ::syslog::trace_syscall;
use sysapi::errno::__errno_location;

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Suspends the calling thread until the time interval `req` elapses, as measured by the real-time
/// clock. A signal whose action is to invoke a handler cuts the sleep short, even if the handler
/// was installed with `SA_RESTART`. This is a cancellation point.
///
/// # Parameters
///
/// - `req`: Requested time interval.
/// - `rem`: Storage for the unslept interval of a sleep that a signal interrupts, or null. It is
///   written only in that case and never read, so it may be uninitialized or point to the same
///   object as `req`. The time that the signal handler runs for does not count as slept.
///
/// # Return Value
///
/// On success, this function returns zero. Otherwise, it returns `-1` and sets `errno` to indicate
/// the error.
///
/// # Errors
///
/// - [`ErrorCode::Interrupted`] if a caught signal interrupted the sleep.
/// - [`ErrorCode::InvalidArgument`] if `req` is null, has a negative number of seconds, or has a
///   number of nanoseconds outside `[0, 1_000_000_000)`.
///
/// # Safety
///
/// This function is unsafe because it dereferences raw pointers. It is safe to call it if `req` is
/// null or points to a valid `timespec`, and if `rem` is null or points to writable storage for a
/// `timespec`.
///
/// # References
///
/// - <https://pubs.opengroup.org/onlinepubs/9799919799/functions/nanosleep.html>
///
#[trace_syscall]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nanosleep(req: *const timespec, rem: *mut timespec) -> c_int {
    crate::pthread::testcancel();

    // Check if `req` is valid.
    if req.is_null() {
        ::syslog::warn!("nanosleep(): invalid req pointer");
        *__errno_location() = ErrorCode::InvalidArgument.get();
        return -1;
    }

    // Copy the request before borrowing `rem`, because both may point to the same object.
    // SAFETY: `req` is not null, and the caller guarantees that it points to a valid `timespec`.
    let req: timespec = unsafe { *req };
    // `rem` is borrowed as possibly uninitialized storage, because it is only ever written.
    // SAFETY: The caller guarantees that `rem` is null or points to writable storage for a
    // `timespec`.
    let rem: Option<&mut MaybeUninit<timespec>> =
        unsafe { rem.cast::<MaybeUninit<timespec>>().as_mut() };

    // Sleep for the requested time and check for errors.
    match crate::pthread::testcancel_if_interrupted(crate::time::nanosleep(&req, rem)) {
        Ok(()) => 0,
        Err(error) => {
            ::syslog::warn!("nanosleep(): failed (req={req:?}, error={error:?})");
            *__errno_location() = error.code.get();
            -1
        },
    }
}
