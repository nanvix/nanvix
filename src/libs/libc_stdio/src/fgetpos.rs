// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    buffer,
    fpos::fpos_t,
    streams::FILE,
};
use ::sysapi::{
    errno::{
        __errno_location,
        EINVAL,
    },
    ffi::c_int,
    sys_types::off_t,
};

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Stores the position of the stream pointed to by `stream` in the object pointed to by `pos`, for
/// [`fsetpos()`](crate::fsetpos::fsetpos) to restore. The position is the one that
/// [`ftello()`](crate::ftello::ftello) reports: the input that the stream read ahead and its
/// pushed-back character do not count as read. As for [`ftello()`](crate::ftello::ftello), a
/// stream on a descriptor that can seek writes its pending output first.
///
/// # Parameters
///
/// - `stream`: Pointer to the target [`FILE`] stream.
/// - `pos`: Pointer to the object that receives the position.
///
/// # Returns
///
/// Zero on success, or `-1` on error, with `errno` set. A failure to get the position of the stream
/// sets its error indicator, as for [`ftello()`](crate::ftello::ftello).
///
/// # Errors
///
/// - `EINVAL`: `stream` or `pos` is null, or the position would be negative, as after a character
///   is pushed back at the start of a file.
/// - `ESPIPE`: The descriptor of the stream cannot seek, such as that of a pipe.
/// - Any error of writing the pending output of the stream, or of `lseek()`.
///
/// # Safety
///
/// This function is unsafe because it dereferences raw pointers. The caller must ensure that
/// `stream` points to a valid, open [`FILE`] structure, and that `pos` is valid for writes.
///
/// # References
///
/// - <https://pubs.opengroup.org/onlinepubs/9799919799/functions/fgetpos.html>
///
#[cfg_attr(not(feature = "std"), unsafe(no_mangle))]
pub unsafe extern "C" fn fgetpos(stream: *mut FILE, pos: *mut fpos_t) -> c_int {
    if stream.is_null() || pos.is_null() {
        unsafe { *__errno_location() = EINVAL };
        return -1;
    }

    // SAFETY: stream is a valid FILE. A failure sets errno and the error indicator of the stream.
    let offset: off_t = unsafe { buffer::position(stream) };
    if offset < 0 {
        return -1;
    }

    // SAFETY: pos is valid for writes.
    unsafe { pos.write(fpos_t::new(offset)) };

    0
}
