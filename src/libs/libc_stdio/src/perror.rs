// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    buffer,
    streams::FILE,
};
use ::sysapi::ffi::c_char;

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Prints an error message to the standard error stream. If `s` is not null and does not point to
/// a null byte, the string `s` is printed followed by a colon and a space. A generic error message
/// is then printed, followed by a newline.
///
/// # Note
///
/// A per-`errno` message string is not emitted because `errno`-to-string mapping is not available
/// in this `no_std` environment; a fixed generic message is used instead.
///
/// # Parameters
///
/// - `s`: Optional pointer to a null-terminated prefix string. May be null.
///
/// # Safety
///
/// This function is unsafe because it dereferences a raw pointer. The caller must ensure that,
/// if `s` is non-null, it points to a valid, null-terminated string.
///
/// # References
///
/// - <https://pubs.opengroup.org/onlinepubs/9799919799/functions/perror.html>
///
#[cfg_attr(not(feature = "std"), unsafe(no_mangle))]
pub unsafe extern "C" fn perror(s: *const c_char) {
    // SAFETY: stderr() returns a valid stream, and a non-null s is a valid, null-terminated string.
    unsafe {
        let stream: *mut FILE = crate::stderr();

        // Write prefix string if provided.
        if !s.is_null() {
            let prefix: &[u8] = ::core::ffi::CStr::from_ptr(s).to_bytes();
            if !prefix.is_empty() {
                let _ = buffer::write_text(stream, prefix);
                let _ = buffer::write_text(stream, b": ");
            }
        }

        // Write a generic error message (errno-to-string mapping is not available in no_std).
        let _ = buffer::write_text(stream, b"error\n");
    }
}
