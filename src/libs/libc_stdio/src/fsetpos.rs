// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    fpos::fpos_t,
    streams::FILE,
    SEEK_SET,
};
use ::sysapi::{
    errno::{
        __errno_location,
        EINVAL,
    },
    ffi::c_int,
};

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Moves the stream pointed to by `stream` to the position that
/// [`fgetpos()`](crate::fgetpos::fgetpos) stored in the object pointed to by `pos`, as
/// [`fseeko()`](crate::fseeko::fseeko) does with `SEEK_SET`: it writes the pending output of the
/// stream first, and a successful call clears the end-of-file indicator, and discards the input
/// that the stream read ahead and its pushed-back character.
///
/// # Parameters
///
/// - `stream`: Pointer to the target [`FILE`] stream.
/// - `pos`: Pointer to a position that [`fgetpos()`](crate::fgetpos::fgetpos) stored for
///   `stream`.
///
/// # Returns
///
/// Zero on success, or `-1` on error, with `errno` set.
///
/// # Errors
///
/// - `EINVAL`: `stream` or `pos` is null.
/// - `ESPIPE`: The descriptor of the stream cannot seek, such as that of a pipe.
/// - Any error of writing the pending output of the stream, or of `lseek()`.
///
/// # Safety
///
/// This function is unsafe because it dereferences raw pointers. The caller must ensure that
/// `stream` points to a valid, open [`FILE`] structure, and that `pos` points to a position that
/// [`fgetpos()`](crate::fgetpos::fgetpos) stored.
///
/// # References
///
/// - <https://pubs.opengroup.org/onlinepubs/9799919799/functions/fsetpos.html>
///
#[cfg_attr(not(feature = "std"), unsafe(no_mangle))]
pub unsafe extern "C" fn fsetpos(stream: *mut FILE, pos: *const fpos_t) -> c_int {
    if stream.is_null() || pos.is_null() {
        unsafe { *__errno_location() = EINVAL };
        return -1;
    }

    // SAFETY: stream is a valid FILE, and pos is valid for reads.
    unsafe { crate::fseeko::fseeko(stream, (*pos).offset(), SEEK_SET) }
}
