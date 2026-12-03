// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    EOF,
    SEEK_CUR,
    streams::FILE,
};
use ::sysapi::{
    errno::{
        __errno_location,
        EOVERFLOW,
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
/// Sets the file position indicator for the stream pointed to by `stream`. This is identical to
/// [`fseek`](`crate::fseek::fseek`) except that the `offset` argument has type [`off_t`], allowing
/// the full range of file offsets to be expressed.
///
/// # Parameters
///
/// - `stream`: Pointer to the target [`FILE`] stream.
/// - `offset`: Number of bytes to offset from `whence`.
/// - `whence`: Position from which `offset` is applied (`SEEK_SET`, `SEEK_CUR`, or `SEEK_END`).
///
/// # Returns
///
/// Zero on success, or `-1` on error.
///
/// # Safety
///
/// This function is unsafe because it dereferences raw pointers. The caller must ensure that
/// `stream` points to a valid, open [`FILE`] structure.
///
/// # References
///
/// - <https://pubs.opengroup.org/onlinepubs/9799919799/functions/fseeko.html>
///
#[cfg_attr(not(feature = "std"), unsafe(no_mangle))]
pub unsafe extern "C" fn fseeko(stream: *mut FILE, offset: off_t, whence: c_int) -> c_int {
    unsafe extern "C" {
        fn lseek(fd: c_int, offset: off_t, whence: c_int) -> off_t;
    }

    if stream.is_null() {
        return -1;
    }

    // SAFETY: `stream` is not null, and the caller guarantees that it points to a valid `FILE`.
    let offset: off_t = if whence == SEEK_CUR && unsafe { (*stream).ungetc_buf } != EOF {
        match offset.checked_sub(1) {
            Some(offset) => offset,
            None => {
                unsafe { *__errno_location() = EOVERFLOW };
                // SAFETY: the caller guarantees that `stream` points to a valid `FILE`.
                unsafe { (*stream).error = 1 };
                return EOF;
            },
        }
    } else {
        offset
    };
    // SAFETY: the caller guarantees that `stream` points to a valid `FILE`.
    let fd: c_int = unsafe { (*stream).fd };
    // SAFETY: fd comes from a valid FILE, offset and whence are caller-provided.
    let ret: off_t = unsafe { lseek(fd, offset, whence) };
    if ret < 0 {
        // SAFETY: the caller guarantees that `stream` points to a valid `FILE`.
        unsafe { (*stream).error = 1 };
        return -1;
    }

    // A successful seek clears the end-of-file indicator and the push-back buffer.
    // SAFETY: the caller guarantees that `stream` points to a valid `FILE`.
    unsafe {
        (*stream).eof = 0;
        (*stream).ungetc_buf = -1;
    }

    0
}
