// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    buffer,
    streams::FILE,
    _IOFBF,
    _IOLBF,
    _IONBF,
    BUFSIZ,
    EOF,
};
use ::sysapi::{
    errno::{
        __errno_location,
        EINVAL,
    },
    ffi::{
        c_char,
        c_int,
    },
    sys_types::c_size_t,
};

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Sets the buffer of `stream`: fully buffered I/O through `buf`, which must hold `BUFSIZ` bytes,
/// or unbuffered I/O if `buf` is null. Equivalent to [`setvbuf`] with a size of `BUFSIZ` and a mode
/// of `_IOFBF`, or `_IONBF` if `buf` is null.
///
/// # Parameters
///
/// - `stream`: Pointer to the target [`FILE`] stream.
/// - `buf`: Buffer of at least `BUFSIZ` bytes, or null.
///
/// # Safety
///
/// `stream` must be null or a valid [`FILE`], and a non-null `buf` must stay valid for writes of
/// `BUFSIZ` bytes until the stream is closed or its buffer is changed.
///
/// # References
///
/// - <https://pubs.opengroup.org/onlinepubs/9799919799/functions/setbuf.html>
///
#[cfg_attr(not(feature = "std"), unsafe(no_mangle))]
pub unsafe extern "C" fn setbuf(stream: *mut FILE, buf: *mut c_char) {
    let mode: c_int = if buf.is_null() { _IONBF } else { _IOFBF };
    let _ = unsafe { setvbuf(stream, buf, mode, BUFSIZ as c_size_t) };
}

///
/// # Description
///
/// Sets the buffering mode of `stream` to fully buffered (`_IOFBF`), line buffered (`_IOLBF`), or
/// unbuffered (`_IONBF`). A buffered stream uses `buf` as its buffer, of `size` bytes; if `buf` is
/// null, the library allocates a buffer of `size` bytes (or `BUFSIZ` bytes if `size` is zero) on
/// the next read or write. Output that is already buffered is written out first, and input that was
/// read ahead is given back to the descriptor, as `fflush()` does. A descriptor that cannot seek,
/// such as a pipe, cannot take that input back, so the call fails while the stream holds some,
/// rather than lose it.
///
/// # Parameters
///
/// - `stream`: Pointer to the target [`FILE`] stream.
/// - `buf`: Buffer to use, or null.
/// - `mode`: Buffering mode.
/// - `size`: Size of the buffer, in bytes.
///
/// # Returns
///
/// Zero on success. Otherwise, a non-zero value: for an invalid mode (`errno` is set to `EINVAL`),
/// if writing out the buffered output fails, or if the stream holds input that it read ahead from a
/// descriptor that cannot seek (`errno` is left unchanged).
///
/// # Safety
///
/// `stream` must be null or a valid [`FILE`], and a non-null `buf` must stay valid for writes of
/// `size` bytes until the stream is closed or its buffer is changed.
///
/// # References
///
/// - <https://pubs.opengroup.org/onlinepubs/9799919799/functions/setvbuf.html>
///
#[cfg_attr(not(feature = "std"), unsafe(no_mangle))]
pub unsafe extern "C" fn setvbuf(
    stream: *mut FILE,
    buf: *mut c_char,
    mode: c_int,
    size: c_size_t,
) -> c_int {
    if stream.is_null() || !matches!(mode, _IOFBF | _IOLBF | _IONBF) {
        unsafe { *__errno_location() = EINVAL };
        return EOF;
    }
    unsafe {
        if buffer::sync(stream) != 0 || buffer::read_ahead(stream) > 0 {
            return EOF;
        }
        buffer::release(stream);
        (*stream).mode = mode;
        if mode != _IONBF {
            (*stream).buf_size = size as usize;
            if !buf.is_null() && size > 0 {
                (*stream).buf = buf.cast::<u8>();
            }
        }
    }
    0
}
