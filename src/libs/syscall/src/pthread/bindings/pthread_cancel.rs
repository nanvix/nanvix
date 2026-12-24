// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use ::sysapi::{
    ffi::c_int,
    sys_types::pthread_t,
};
use ::syslog::trace_libcall;

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Requests the cancellation of a thread of the calling process. Once the thread has cancellation
/// enabled, it acts upon the request at its next cancellation point, or at once if it has the
/// asynchronous cancellation type: it runs its cleanup handlers and the destructors of its
/// thread-specific data, and exits with `PTHREAD_CANCELED` as its exit status.
///
/// # Parameters
///
/// - `thread`: Identifier of the target thread.
///
/// # Returns
///
/// Zero on success, or a positive error number on failure. Does not set `errno`.
///
/// # Errors
///
/// Returns `ESRCH` if no thread with the identifier `thread` exists in the calling process. Only the
/// calling thread can cancel a thread that `pthread_create()` did not create, such as the main
/// thread.
///
#[unsafe(no_mangle)]
#[trace_libcall]
pub extern "C" fn pthread_cancel(thread: pthread_t) -> c_int {
    match crate::pthread::pthread_cancel(thread) {
        Ok(()) => 0,
        Err(error) => error.code.get(),
    }
}
