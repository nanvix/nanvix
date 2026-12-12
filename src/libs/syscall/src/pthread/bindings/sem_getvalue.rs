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
/// Stores the value of the semaphore referred to by `sem` in `sval`.
///
/// # Parameters
///
/// - `sem`: Semaphore to query.
/// - `sval`: Storage for the value of the semaphore.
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
/// - `sval` points to a valid `int`.
///
#[unsafe(no_mangle)]
#[trace_libcall]
pub unsafe extern "C" fn sem_getvalue(sem: *mut sem_t, sval: *mut c_int) -> c_int {
    // Check if `sem` and `sval` are not valid.
    if sem.is_null() || sval.is_null() {
        ::syslog::warn!("sem_getvalue(): invalid pointer (sem={sem:?}, sval={sval:?})");
        *__errno_location() = ErrorCode::InvalidArgument.get();
        return -1;
    }

    let result: Result<c_int, Error> = if crate::semaphore::is_named(sem) {
        crate::semaphore::sem_getvalue(sem)
    } else {
        crate::pthread::sem_getvalue(&mut *sem)
    };
    match result {
        Ok(value) => {
            *sval = value;
            0
        },
        Err(error) => {
            ::syslog::warn!("sem_getvalue(): {error:?}");
            *__errno_location() = error.code.get();
            -1
        },
    }
}
