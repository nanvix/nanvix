// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Stream I/O: every function that writes to a stream goes through [`write_bytes()`] or
//! [`write_text()`], and every function that moves or reports the position of a stream goes through
//! [`seek()`].

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    streams::FILE,
    EOF,
    SEEK_CUR,
};
use ::sysapi::{
    ffi::{
        c_int,
        c_void,
    },
    sys_types::{
        c_size_t,
        c_ssize_t,
        off_t,
    },
};

//==================================================================================================
// External Functions
//==================================================================================================

extern "C" {
    #[cfg_attr(target_os = "windows", link_name = "_lseeki64")]
    fn lseek(fd: c_int, offset: off_t, whence: c_int) -> off_t;
    #[cfg_attr(target_os = "windows", link_name = "_write")]
    fn write(fd: c_int, buf: *const c_void, count: c_size_t) -> c_ssize_t;
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Writes `len` bytes at `data` to the descriptor of `stream`, and retries after short writes. A
/// write error sets the error indicator of the stream.
///
/// # Returns
///
/// The number of bytes written, which is less than `len` only on error.
///
/// # Safety
///
/// `stream` must be a valid stream, and `data` must be valid for reads of `len` bytes.
///
unsafe fn write_fd(stream: *mut FILE, data: *const u8, len: usize) -> usize {
    let mut written: usize = 0;
    while written < len {
        let remaining: usize = len - written;
        let ret: c_ssize_t = unsafe {
            write((*stream).fd, data.add(written).cast::<c_void>(), remaining as c_size_t)
        };
        // A negative result is an error, and a zero result makes no progress: either way, report
        // an error rather than loop forever.
        if ret <= 0 {
            unsafe { (*stream).error = 1 };
            break;
        }
        written += (ret as usize).min(remaining);
    }
    written
}

///
/// # Description
///
/// Writes the `len` bytes at `data` to `stream`. The bytes are opaque: they are written, but never
/// read, as they may include uninitialized padding, such as those of the objects that `fwrite()`
/// writes.
///
/// # Returns
///
/// `Ok(())` if all of the bytes were written to the stream. On error, the error indicator of the
/// stream is set, and `Err` carries the number of bytes that were written to it.
///
/// # Safety
///
/// `stream` must be a valid stream, and `data` must be valid for reads of `len` bytes.
///
pub(crate) unsafe fn write_bytes(
    stream: *mut FILE,
    data: *const u8,
    len: usize,
) -> Result<(), usize> {
    let written: usize = unsafe { write_fd(stream, data, len) };
    if written == len {
        Ok(())
    } else {
        Err(written)
    }
}

///
/// # Description
///
/// Writes `text` to `stream`, as [`write_bytes()`] does. Unlike those of [`write_bytes()`], the
/// bytes of `text` are initialized, such as those of a string, so that the stream may read them.
///
/// # Returns
///
/// As for [`write_bytes()`].
///
/// # Safety
///
/// `stream` must be a valid stream.
///
pub(crate) unsafe fn write_text(stream: *mut FILE, text: &[u8]) -> Result<(), usize> {
    unsafe { write_bytes(stream, text.as_ptr(), text.len()) }
}

///
/// # Description
///
/// Moves the descriptor offset of `stream`.
///
/// # Parameters
///
/// - `stream`: Stream whose descriptor to move.
/// - `offset`: Offset, as for `lseek()`.
/// - `whence`: Origin of `offset`, as for `lseek()`.
///
/// # Returns
///
/// The new offset, or `-1` on error, with the error indicator of the stream set.
///
/// # Safety
///
/// `stream` must be a valid stream.
///
pub(crate) unsafe fn seek(stream: *mut FILE, offset: off_t, whence: c_int) -> off_t {
    let ret: off_t = unsafe { lseek((*stream).fd, offset, whence) };
    if ret < 0 {
        unsafe { (*stream).error = 1 };
    }
    ret
}

///
/// # Description
///
/// Returns the position of `stream`: the offset of its descriptor, minus its pushed-back byte,
/// which was read from the descriptor.
///
/// # Parameters
///
/// - `stream`: Stream whose position to return.
///
/// # Returns
///
/// The position of the stream, or `-1` on error, with the error indicator of the stream set.
///
/// # Safety
///
/// `stream` must be a valid stream.
///
pub(crate) unsafe fn position(stream: *mut FILE) -> off_t {
    let offset: off_t = unsafe { seek(stream, 0, SEEK_CUR) };
    if offset < 0 {
        return -1;
    }
    offset - off_t::from(unsafe { (*stream).ungetc_buf } != EOF)
}
