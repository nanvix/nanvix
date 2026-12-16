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
/// Writes the string `s` to the given file stream. Unlike [`crate::puts::puts`], no trailing
/// newline is appended.
///
/// # Parameters
///
/// - `s`: Pointer to a null-terminated string to be written.
/// - `stream`: Pointer to the target [`FILE`] stream.
///
/// # Returns
///
/// A non-negative value on success, or `EOF` (`-1`) on error.
///
/// # Safety
///
/// This function is unsafe because it dereferences raw pointers. The caller must ensure that:
/// - `s` points to a valid, null-terminated string.
/// - `stream` points to a valid, open [`FILE`] structure.
///
/// # References
///
/// - <https://pubs.opengroup.org/onlinepubs/9799919799/functions/fputs.html>
///
#[cfg_attr(not(feature = "std"), unsafe(no_mangle))]
pub unsafe extern "C" fn fputs(s: *const c_char, stream: *mut FILE) -> c_int {
    if s.is_null() || stream.is_null() {
        return EOF;
    }

    // SAFETY: s is a valid, null-terminated string.
    let bytes: &[u8] = unsafe { ::core::ffi::CStr::from_ptr(s) }.to_bytes();
    // SAFETY: stream is a valid FILE. On a write error, its error indicator is set.
    match unsafe { buffer::write_text(stream, bytes) } {
        Ok(()) => 0,
        Err(_) => EOF,
    }
}

///
/// # Description
///
/// Non-locking variant of [`fputs`]. Nanvix streams are single-threaded, so this is exactly
/// equivalent to [`fputs`].
///
/// # Parameters
///
/// - `s`: NUL-terminated string to write.
/// - `stream`: Pointer to the target [`FILE`] stream.
///
/// # Returns
///
/// A non-negative number on success, or `EOF` (`-1`) on error.
///
/// # Safety
///
/// This function is unsafe because it dereferences raw pointers. The caller must ensure that
/// `s` points to a valid NUL-terminated string and that `stream` is a valid [`FILE`].
///
/// # References
///
/// - <https://man7.org/linux/man-pages/man3/unlocked_stdio.3.html>
///
#[cfg_attr(not(feature = "std"), unsafe(no_mangle))]
pub unsafe extern "C" fn fputs_unlocked(s: *const c_char, stream: *mut FILE) -> c_int {
    fputs(s, stream)
}
