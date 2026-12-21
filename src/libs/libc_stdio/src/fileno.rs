// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::streams::FILE;
use ::sysapi::{
    errno::{
        __errno_location,
        EBADF,
    },
    ffi::c_int,
};

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Returns the integer file descriptor associated with the stream pointed to by `stream`. While
/// the stream holds input that it read ahead, the offset of the descriptor is ahead of the position
/// of the stream: a program that switches to the descriptor gives that input back first with
/// [`fflush`](`crate::fflush::fflush`), which a descriptor that cannot seek does not allow.
///
/// # Parameters
///
/// - `stream`: Pointer to the target [`FILE`] stream.
///
/// # Returns
///
/// The file descriptor on success, or `-1` if `stream` is null, or if it is a standard stream that
/// is closed, which has no descriptor: `errno` is then set to `EBADF`.
///
/// # Safety
///
/// This function is unsafe because it dereferences raw pointers. The caller must ensure that
/// `stream` points to a valid [`FILE`] structure, which is open unless it is a standard stream.
///
/// # References
///
/// - <https://pubs.opengroup.org/onlinepubs/9799919799/functions/fileno.html>
///
#[cfg_attr(not(feature = "std"), unsafe(no_mangle))]
pub unsafe extern "C" fn fileno(stream: *mut FILE) -> c_int {
    if stream.is_null() {
        return -1;
    }

    let fd: c_int = (*stream).fd;
    if fd < 0 {
        // SAFETY: __errno_location() returns a valid pointer to the errno of the calling thread.
        unsafe { *__errno_location() = EBADF };
    }
    fd
}

///
/// # Description
///
/// Non-locking variant of [`fileno`]. Nanvix streams are single-threaded, so this is exactly
/// equivalent to [`fileno`].
///
/// # Parameters
///
/// - `stream`: Pointer to the target [`FILE`] stream.
///
/// # Returns
///
/// The integer file descriptor associated with `stream`, or `-1` on error.
///
/// # Safety
///
/// This function is unsafe because it dereferences raw pointers. The caller must ensure that
/// `stream` points to a valid, open [`FILE`] structure.
///
/// # References
///
/// - <https://man7.org/linux/man-pages/man3/unlocked_stdio.3.html>
///
#[cfg_attr(not(feature = "std"), unsafe(no_mangle))]
pub unsafe extern "C" fn fileno_unlocked(stream: *mut FILE) -> c_int {
    fileno(stream)
}
