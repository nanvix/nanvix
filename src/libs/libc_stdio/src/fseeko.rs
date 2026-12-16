// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    buffer,
    streams::FILE,
    EOF,
    SEEK_CUR,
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
/// the full range of file offsets to be expressed. It writes the pending output of the stream
/// first, and a successful call discards the input that the stream read ahead and its pushed-back
/// character.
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
    if stream.is_null() {
        return -1;
    }

    // The position of the stream is behind the descriptor offset by the input that the stream read
    // ahead and its pushed-back byte.
    let offset: off_t = if whence == SEEK_CUR {
        match offset.checked_sub(unsafe { buffer::unread(stream) } as off_t) {
            Some(offset) => offset,
            None => {
                unsafe { *__errno_location() = EOVERFLOW };
                (*stream).error = 1;
                return EOF;
            },
        }
    } else {
        offset
    };
    // SAFETY: stream is a valid FILE, offset and whence are caller-provided.
    if unsafe { buffer::seek(stream, offset, whence) } < 0 {
        return -1;
    }

    // A successful seek clears the end-of-file indicator, and discards the input read ahead and the
    // push-back buffer, which a failed one keeps.
    (*stream).eof = 0;
    unsafe { buffer::discard_input(stream) };

    0
}
