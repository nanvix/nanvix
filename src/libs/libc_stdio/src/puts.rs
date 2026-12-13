// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    buffer,
    streams::FILE,
    EOF,
};
use ::sysapi::ffi::{
    c_char,
    c_int,
};

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Writes the string `s` followed by a newline character to the standard output stream.
///
/// # Parameters
///
/// - `s`: Pointer to a null-terminated string to be written.
///
/// # Returns
///
/// A non-negative value on success, or `EOF` (`-1`) on error.
///
/// # Safety
///
/// This function is unsafe because it dereferences a raw pointer. The caller must ensure that
/// `s` points to a valid, null-terminated string.
///
/// # References
///
/// - <https://pubs.opengroup.org/onlinepubs/9799919799/functions/puts.html>
///
#[cfg_attr(not(feature = "std"), unsafe(no_mangle))]
pub unsafe extern "C" fn puts(s: *const c_char) -> c_int {
    if s.is_null() {
        return EOF;
    }

    // SAFETY: s is a valid, null-terminated string, and stdout() returns a valid stream.
    unsafe {
        let stream: *mut FILE = crate::stdout();
        let bytes: &[u8] = ::core::ffi::CStr::from_ptr(s).to_bytes();
        if buffer::write_text(stream, bytes).is_err() || buffer::write_text(stream, b"\n").is_err()
        {
            return EOF;
        }
    }

    0
}
