// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use ::core::mem::MaybeUninit;
use ::sys::error::Error;
use ::sysapi::time::{
    clock_ids::CLOCK_REALTIME,
    timespec,
};

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Suspends the calling thread until a time interval elapses, as measured by the real-time clock.
/// It behaves like a relative `clock_nanosleep()` on `CLOCK_REALTIME`.
///
/// A signal whose action is to invoke a handler interrupts the sleep, even if the handler was
/// installed with `SA_RESTART`, as on Linux. The unslept interval is the time that was left when
/// the signal interrupted the sleep, so the time that the handler runs for does not count as slept.
///
/// # Parameters
///
/// - `req`: Requested time interval.
/// - `rem`: Storage for the unslept interval of a sleep that a signal interrupts. It is written
///   only in that case and never read, so it may be uninitialized.
///
/// # Returns
///
/// Upon successful completion, empty is returned. Upon failure, an error is returned instead.
///
/// # Errors
///
/// - `ErrorCode::Interrupted` if a caught signal interrupted the sleep.
/// - `ErrorCode::InvalidArgument` if `req` has a negative number of seconds or a number of
///   nanoseconds outside `[0, 1_000_000_000)`.
///
pub fn nanosleep(req: &timespec, rem: Option<&mut MaybeUninit<timespec>>) -> Result<(), Error> {
    ::syslog::trace!("nanosleep(): req={req:?}, has_rem={}", rem.is_some());

    crate::time::clock_nanosleep(CLOCK_REALTIME, 0, req, rem)
}
