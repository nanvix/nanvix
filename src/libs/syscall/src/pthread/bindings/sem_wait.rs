// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::errno::__errno_location;
use ::sys::error::{
    Error,
    ErrorCode,
};
use ::sysapi::{
    ffi::c_int,
    sys_types::sem_t,
};
use ::syslog::trace_libcall;

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Locks the semaphore referred to by `sem`, blocking the calling thread until its value becomes
/// positive and then decrementing it. This is a cancellation point.
///
/// # Parameters
///
/// - `sem`: Semaphore to lock.
///
/// # Returns
///
/// Upon successful completion, `0` is returned. Otherwise, `-1` is returned and `errno` is set to
/// indicate the error.
///
/// # Safety
///
/// This function is unsafe because it may dereference raw pointers.
///
/// It is safe to call this function if the following conditions are met:
///
/// - `sem` points to a valid `sem_t` structure that was previously initialized by `sem_init()` or
///   returned by `sem_open()`.
///
#[unsafe(no_mangle)]
#[trace_libcall]
pub unsafe extern "C" fn sem_wait(sem: *mut sem_t) -> c_int {
    crate::pthread::testcancel();

    // Check if `sem` is not valid.
    if sem.is_null() {
        ::syslog::warn!("sem_wait(): invalid semaphore pointer");
        *__errno_location() = ErrorCode::InvalidArgument.get();
        return -1;
    }

    let result: Result<(), Error> = if crate::semaphore::is_named(sem) {
        crate::semaphore::sem_wait(sem, None)
    } else {
        crate::pthread::sem_wait(&mut *sem)
    };
    match crate::pthread::testcancel_if_interrupted(result) {
        Ok(()) => 0,
        Err(error) => {
            ::syslog::warn!("sem_wait(): {error:?}");
            *__errno_location() = error.code.get();
            -1
        },
    }
}
