// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::time::cpu_clock;
use ::sys::error::ErrorCode;
use ::sysapi::{
    ffi::c_int,
    sys_types::{
        clockid_t,
        pthread_t,
    },
};
use ::syslog::trace_libcall;

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Gets the identifier of the CPU-time clock of a thread. The identifier names that thread, even if
/// it is later used by another thread. Only the CPU-time clock of the calling thread can be read,
/// so other threads are rejected and `_POSIX_THREAD_CPUTIME` is not advertised.
///
/// # Parameters
///
/// - `thread`: Target thread.
/// - `clock_id`: Storage location for the clock identifier.
///
/// # Return Value
///
/// On success, this function stores the identifier of the CPU-time clock of the calling thread in
/// `clock_id` and returns zero. Otherwise, it returns an error number and leaves `clock_id`
/// unchanged.
///
/// # Errors
///
/// - [`ErrorCode::InvalidArgument`] if `clock_id` is null.
/// - [`ErrorCode::OperationNotSupported`] if `thread` is not the calling thread.
/// - [`ErrorCode::ValueOutOfRange`] if the identifier of `thread` cannot be encoded.
/// - Any error reported while resolving the kernel identifier of the calling thread.
///
/// # Safety
///
/// This function is unsafe because it dereferences a raw pointer. It is safe to call it if
/// `clock_id` is null or points to a valid, writable `clockid_t`.
///
/// # References
///
/// - <https://pubs.opengroup.org/onlinepubs/9799919799/functions/pthread_getcpuclockid.html>
///
#[unsafe(no_mangle)]
#[trace_libcall]
pub unsafe extern "C" fn pthread_getcpuclockid(
    thread: pthread_t,
    clock_id: *mut clockid_t,
) -> c_int {
    if clock_id.is_null() {
        return ErrorCode::InvalidArgument.get();
    }
    if thread != crate::pthread::pthread_self() {
        ::syslog::warn!("pthread_getcpuclockid(): CPU clocks of other threads are unsupported");
        return ErrorCode::OperationNotSupported.get();
    }

    match cpu_clock::thread_clock_id() {
        Ok(id) => {
            *clock_id = id;
            0
        },
        Err(error) => error.code.get(),
    }
}
