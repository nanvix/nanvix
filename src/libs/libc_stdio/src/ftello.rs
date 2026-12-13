// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    buffer,
    streams::FILE,
};
use ::sysapi::sys_types::off_t;

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Returns the current value of the file position indicator for the stream pointed to by
/// `stream`. Unlike [`ftell()`], the result is expressed as an `off_t`, allowing offsets that do
/// not fit in a `long`.
///
/// # Parameters
///
/// - `stream`: Pointer to the target [`FILE`] stream.
///
/// # Returns
///
/// The current file position on success, or `-1` on error.
///
/// # Safety
///
/// This function is unsafe because it dereferences raw pointers. The caller must ensure that
/// `stream` points to a valid, open [`FILE`] structure.
///
/// # References
///
/// - <https://pubs.opengroup.org/onlinepubs/9799919799/functions/ftello.html>
///
#[cfg_attr(not(feature = "std"), unsafe(no_mangle))]
pub unsafe extern "C" fn ftello(stream: *mut FILE) -> off_t {
    if stream.is_null() {
        return -1;
    }

    // SAFETY: stream is a valid FILE. A failure sets its error indicator, so ferror() reports it.
    unsafe { buffer::position(stream) }
}
