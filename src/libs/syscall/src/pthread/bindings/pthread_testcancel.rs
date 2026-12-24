// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use ::syslog::trace_libcall;

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Creates a cancellation point in the calling thread: if a cancellation request is pending for the
/// thread, and the thread has cancellation enabled, the thread acts upon it, and does not return.
///
#[unsafe(no_mangle)]
#[trace_libcall]
pub extern "C" fn pthread_testcancel() {
    crate::pthread::testcancel();
}
