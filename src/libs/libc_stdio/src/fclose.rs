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
    _IONBF,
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
/// not. The underlying file descriptor is closed, and the buffer that the library allocated for the
/// stream is freed, and so is the [`FILE`] memory, except that of the standard streams (stdin,
/// stdout, stderr), which is static. As on glibc, a closed standard stream has no descriptor:
/// `fileno()`, its reads, and its writes fail with `EBADF`, as on any closed stream, until
/// `freopen()` reopens it.
///
/// # Parameters
///
/// - `stream`: Pointer to the [`FILE`] stream to close.
///
/// # Returns
///
/// Zero on success, or `EOF` (`-1`) on error, such as a standard stream that is closed already
/// (`EBADF`).
///
/// # Safety
///
/// This function is unsafe because it dereferences raw pointers. The caller must ensure that
/// `stream` points to a valid [`FILE`] structure, which is open unless it is a standard stream.
/// Only a standard stream may be used afterwards.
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

    // The stdio functions are not cancellation points (see `cancellation`).
    let _cancellation: crate::cancellation::CancellationDisabled = crate::cancellation::disable();

    if stream.is_null() {
        return -1;
    }

    // SAFETY: stream is a valid FILE.
    let mut result: c_int = unsafe { buffer::sync(stream) };

    // Close the descriptor before leaving the list of open streams, as musl does: fflush(NULL) may
    // hold the lock of the list while it waits for the reader of a pipe to close. Drop the output
    // that could not be written first, so that fflush(NULL) skips the stream.
    let fd: c_int = (*stream).fd;
    (*stream).wlen = 0;

    // SAFETY: close() fails with EBADF on a descriptor that is not open, such as the missing one of
    // a closed standard stream.
    if unsafe { close(fd) } != 0 {
        result = -1;
    }

    // Keep the static storage of a standard stream, which freopen() can reopen, without a
    // descriptor, so that its reads fail with EBADF, and without a buffer, which a read would
    // allocate otherwise. Its writes fail with EBADF before they reach the buffer.
    if streams::is_standard(stream) {
        // SAFETY: stream is a valid FILE, whose buffer is released before the stream is reset.
        unsafe {
            buffer::release(stream);
            stream.write(FILE {
                mode: _IONBF,
                no_writes: 1,
                ..FILE::new(-1)
            });
        }
        return result;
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
