// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    buffer,
    streams::{
        stderr,
        stdin,
        stdout,
        OpenStreams,
        FILE,
        OPEN_STREAMS,
    },
    EOF,
};
use ::spin::MutexGuard;
use ::sysapi::ffi::c_int;

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Flushes the stream pointed to by `stream`: writes its pending output to its file descriptor,
/// and moves the file offset of a seekable input stream back to the position of the stream,
/// discarding the input that the stream read ahead and its pushed-back byte. A stream on a
/// descriptor that cannot seek, such as a pipe or a terminal, keeps that input, as on glibc. If
/// `stream` is null, writes the pending output of every open stream instead.
///
/// # Parameters
///
/// - `stream`: Pointer to the target [`FILE`] stream, or null to flush all open streams.
///
/// # Returns
///
/// Zero on success, or `EOF` (`-1`) on a write error, which sets the error indicator of the
/// stream and `errno`.
///
/// # Safety
///
/// This function is unsafe for API compatibility. When `stream` is non-null the caller must
/// ensure that it points to a valid [`FILE`] structure.
///
/// # References
///
/// - <https://pubs.opengroup.org/onlinepubs/9799919799/functions/fflush.html>
///
#[cfg_attr(not(feature = "std"), unsafe(no_mangle))]
pub unsafe extern "C" fn fflush(stream: *mut FILE) -> c_int {
    if stream.is_null() {
        return unsafe { flush_all(true, false) };
    }
    unsafe { buffer::sync(stream) }
}

///
/// # Description
///
/// Non-locking variant of [`fflush`]. Nanvix streams are single-threaded, so this is exactly
/// equivalent to [`fflush`].
///
/// # Parameters
///
/// - `stream`: Pointer to the target [`FILE`] stream, or null to flush all open streams.
///
/// # Returns
///
/// Zero on success, or `EOF` (`-1`) on error.
///
/// # Safety
///
/// This function is unsafe because it dereferences raw pointers. The caller must ensure that
/// `stream` is either null or points to a valid [`FILE`] structure.
///
/// # References
///
/// - <https://man7.org/linux/man-pages/man3/unlocked_stdio.3.html>
///
#[cfg_attr(not(feature = "std"), unsafe(no_mangle))]
pub unsafe extern "C" fn fflush_unlocked(stream: *mut FILE) -> c_int {
    fflush(stream)
}

///
/// # Description
///
/// Flushes every open stream when the process exits normally, as `fclose()` would: writes its
/// pending output, and gives back the input that it read ahead to a seekable descriptor, so that
/// another process that shares the descriptor, such as the parent of a child that reads its
/// standard input, reads what this process did not. The C runtime registers this function as the
/// hook that `exit()` calls after the `atexit()` handlers, and calls it after the destructors when
/// `main()` returns.
///
/// Unlike `fflush(NULL)`, it skips the list of open streams if another thread holds its lock, as
/// that thread does not exist in the child of `fork()`. Only the standard streams are flushed then.
///
/// # Safety
///
/// Every open stream must be valid.
///
pub unsafe fn flush_at_exit() {
    let _ = unsafe { flush_all(false, true) };
}

/// Writes the pending output of the standard streams and of the list of open streams, waiting for
/// the lock of the list if `wait` is set and skipping the list if it is busy otherwise. If `input`
/// is set, also gives back the input that the streams read ahead, as `fflush()` does; otherwise,
/// input streams are left untouched, as `fflush(NULL)` leaves them on glibc and musl. Returns `EOF`
/// if a write failed.
///
/// # Safety
///
/// Every open stream must be valid.
unsafe fn flush_all(wait: bool, input: bool) -> c_int {
    let mut result: c_int = 0;
    let mut flush = |stream: *mut FILE| {
        // SAFETY: the standard streams and the streams of the list are valid.
        let failed: bool = unsafe {
            if input {
                buffer::sync(stream) != 0
            } else {
                (*stream).wlen > 0 && !buffer::flush_output(stream)
            }
        };
        if failed {
            result = EOF;
        }
    };
    unsafe {
        flush(stdin());
        flush(stdout());
        flush(stderr());
    }
    let streams: Option<MutexGuard<'_, OpenStreams>> = if wait {
        Some(OPEN_STREAMS.lock())
    } else {
        OPEN_STREAMS.try_lock()
    };
    if let Some(streams) = streams {
        unsafe { streams.for_each(&mut flush) };
    }
    result
}
