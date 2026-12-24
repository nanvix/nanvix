// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use ::core::mem::MaybeUninit;
use ::sys::error::ErrorCode;
use ::sysapi::{
    ffi::c_uint,
    sys_types::time_t,
    time::timespec,
};
use ::syslog::trace_libcall;

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Suspends the calling thread until either the number of real-time seconds specified by `seconds`
/// has elapsed, or a signal whose action is to invoke a handler or to terminate the process is
/// delivered to the calling thread. A signal handler ends the sleep even if it was installed with
/// `SA_RESTART`. This is a cancellation point.
///
/// # Parameters
///
/// - `seconds`: The number of seconds to sleep for.
///
/// # Returns
///
/// Returns `0` if the requested time has elapsed. If the sleep was interrupted by a signal, returns
/// the unslept amount (the requested time minus the time actually slept) in seconds, rounded up to
/// whole seconds so that a caller re-sleeping the returned value never sleeps for less than the
/// originally requested time. The unslept amount is measured when the signal interrupts the sleep,
/// so the time that the signal handler runs for does not count as slept.
///
#[trace_libcall]
#[unsafe(no_mangle)]
pub extern "C" fn sleep(seconds: c_uint) -> c_uint {
    crate::pthread::testcancel();

    // A zero-second request completes immediately, with no kernel round-trip.
    if seconds == 0 {
        return 0;
    }

    let req: timespec = timespec {
        tv_sec: seconds as time_t,
        tv_nsec: 0,
    };

    // Suspend the calling thread for the requested interval. If a signal interrupts the sleep,
    // `nanosleep()` overwrites `rem` with the unslept interval.
    let mut rem: MaybeUninit<timespec> = MaybeUninit::new(req);
    match crate::pthread::testcancel_if_interrupted(crate::time::nanosleep(&req, Some(&mut rem))) {
        // The full interval elapsed.
        Ok(()) => 0,
        // A signal interrupted the sleep.
        Err(e) if e.code == ErrorCode::Interrupted => {
            // SAFETY: `rem` was initialized with the request, and `nanosleep()` only ever
            // overwrites it with a valid `timespec`.
            let rem: timespec = unsafe { rem.assume_init() };

            // Round the unslept interval up to whole seconds, so that a caller re-sleeping the
            // returned amount never sleeps for less than the originally requested time.
            let unslept: u64 = u64::try_from(rem.tv_sec).unwrap_or(0) + u64::from(rem.tv_nsec > 0);
            unslept.min(u64::from(seconds)) as c_uint
        },
        // Any other failure means that nothing was slept, so report the full interval as unslept.
        Err(e) => {
            ::syslog::warn!("sleep(): nanosleep() failed ({:?})", e.code);
            seconds
        },
    }
}
