// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::errno::__errno_location;
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    time::SystemTime,
};
use ::sysapi::{
    ffi::c_int,
    sys_types::sem_t,
    time::timespec,
};
use ::syslog::trace_libcall;

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Locks the semaphore referred to by `sem` like `sem_wait()`, but fails if the semaphore cannot be
/// locked before the real-time clock reaches `abstime`. This is a cancellation point.
///
/// # Parameters
///
/// - `sem`: Semaphore to lock.
/// - `abstime`: Absolute time at which the wait times out.
///
/// # Returns
///
/// Upon successful completion, `0` is returned. Otherwise, `-1` is returned and `errno` is set to
/// indicate the error, which is `ETIMEDOUT` if the wait timed out.
///
/// # Safety
///
/// This function is unsafe because it may dereference raw pointers.
///
/// It is safe to call this function if the following conditions are met:
///
/// - `sem` points to a valid `sem_t` structure that was previously initialized by `sem_init()` or
///   returned by `sem_open()`.
/// - `abstime` points to a valid `timespec` structure.
///
#[unsafe(no_mangle)]
#[trace_libcall]
pub unsafe extern "C" fn sem_timedwait(sem: *mut sem_t, abstime: *const timespec) -> c_int {
    crate::pthread::testcancel();

    // Check if `sem` and `abstime` are not valid.
    if sem.is_null() || abstime.is_null() {
        ::syslog::warn!("sem_timedwait(): invalid pointer (sem={sem:?}, abstime={abstime:?})");
        *__errno_location() = ErrorCode::InvalidArgument.get();
        return -1;
    }

    // A time before the epoch has passed already, so it becomes the epoch once its nanoseconds are
    // checked.
    let deadline: Option<SystemTime> = u32::try_from((*abstime).tv_nsec)
        .ok()
        .and_then(|nanoseconds| SystemTime::new(0, nanoseconds))
        .and_then(|time| match u64::try_from((*abstime).tv_sec) {
            Ok(seconds) => SystemTime::new(seconds, time.nanoseconds()),
            Err(_) => Some(SystemTime::EPOCH),
        });
    let Some(deadline) = deadline else {
        ::syslog::warn!("sem_timedwait(): invalid timeout (abstime={:?})", *abstime);
        *__errno_location() = ErrorCode::InvalidArgument.get();
        return -1;
    };

    let result: Result<(), Error> = if crate::semaphore::is_named(sem) {
        crate::semaphore::sem_wait(sem, Some(deadline))
    } else {
        crate::pthread::sem_timedwait(&mut *sem, deadline)
    };
    match crate::pthread::testcancel_if_interrupted(result) {
        Ok(()) => 0,
        Err(error) => {
            ::syslog::trace!("sem_timedwait(): {error:?}");
            *__errno_location() = error.code.get();
            -1
        },
    }
}
