// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    buffer,
    streams::{
        self,
        FILE,
    },
};
use ::sysapi::ffi::{
    c_int,
    c_void,
};

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Flushes and closes the stream associated with `stream`. Flushing writes the pending output of
/// the stream, and gives back the input that it read ahead to a seekable descriptor, as `fflush()`
/// does, so that another stream or process that shares the descriptor reads what this stream did
/// not. The underlying file descriptor is closed, and the [`FILE`] memory and the buffer that the
/// library allocated for it are freed. Standard streams (stdin, stdout, stderr) are flushed, but
/// not closed or freed.
///
/// # Parameters
///
/// - `stream`: Pointer to the [`FILE`] stream to close.
///
/// # Returns
///
/// Zero on success, or `EOF` (`-1`) on error.
///
/// # Safety
///
/// This function is unsafe because it dereferences raw pointers. The caller must ensure that
/// `stream` points to a valid, open [`FILE`] structure previously returned by
/// [`crate::fopen::fopen`].
///
/// # References
///
/// - <https://pubs.opengroup.org/onlinepubs/9799919799/functions/fclose.html>
///
#[cfg_attr(not(feature = "std"), unsafe(no_mangle))]
pub unsafe extern "C" fn fclose(stream: *mut FILE) -> c_int {
    extern "C" {
        fn close(fd: c_int) -> c_int;
        fn free(ptr: *mut c_void);
    }

    if stream.is_null() {
        return -1;
    }

    // SAFETY: stream is a valid FILE.
    let mut result: c_int = unsafe { buffer::sync(stream) };

    // Do not close or free the standard streams.
    if streams::is_standard(stream) {
        return result;
    }

    // Close the descriptor before leaving the list of open streams, as musl does: fflush(NULL) may
    // hold the lock of the list while it waits for the reader of a pipe to close. Drop the output
    // that could not be written first, so that fflush(NULL) skips the stream.
    let fd: c_int = (*stream).fd;
    (*stream).wlen = 0;

    // SAFETY: fd is a valid open file descriptor.
    if unsafe { close(fd) } != 0 {
        result = -1;
    }

    // SAFETY: stream is a valid FILE, and it and its buffer, if the library allocated it, were
    // allocated by malloc.
    unsafe {
        streams::unregister(stream);
        buffer::release(stream);
        free(stream.cast::<c_void>());
    }

    result
}
