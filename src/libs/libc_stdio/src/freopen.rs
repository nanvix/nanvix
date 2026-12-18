// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    buffer::{
        self,
        MODE_UNSET,
    },
    mode::OpenMode,
    streams::FILE,
};
use ::sysapi::{
    errno::__errno_location,
    fcntl::{
        file_control_request::{
            F_GETFD,
            F_SETFD,
        },
        file_creation_flags::O_CLOEXEC,
        file_descriptor_flags::FD_CLOEXEC,
    },
    ffi::{
        c_char,
        c_int,
    },
    sys_types::mode_t,
};

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Reopens the stream `stream`, associating it with the file named by `pathname`. The original
/// stream is flushed and its underlying file descriptor is retargeted to the newly opened file so
/// that existing `FILE *` references (such as `stdout`) remain valid. The retargeted descriptor has
/// the descriptor flags of one that `open()` creates with the same mode: `FD_CLOEXEC` if the mode
/// has `e`, and no flag otherwise. If `pathname` is null the stream is left associated with its
/// current descriptor (changing the access mode of an already open descriptor is not supported),
/// on which `e` sets `FD_CLOEXEC`.
///
/// # Parameters
///
/// - `pathname`: Pointer to a null-terminated path string, or null to keep the current file.
/// - `mode`: Pointer to a null-terminated mode string, as for `fopen()`.
/// - `stream`: Pointer to the [`FILE`] stream to reopen.
///
/// # Returns
///
/// `stream` on success, or a null pointer on error. If the file named by `pathname` cannot be
/// opened, or `e` cannot be set on the descriptor of a stream reopened without a pathname, the
/// original stream is closed as by `fclose()`, which only flushes a standard stream.
///
/// # Safety
///
/// This function is unsafe because it dereferences raw pointers. The caller must ensure that:
/// - `pathname`, when non-null, points to a valid null-terminated string.
/// - `mode` points to a valid, null-terminated mode string.
/// - `stream` points to a valid, open [`FILE`] structure.
///
/// # References
///
/// - <https://pubs.opengroup.org/onlinepubs/9799919799/functions/freopen.html>
///
#[cfg_attr(not(feature = "std"), unsafe(no_mangle))]
pub unsafe extern "C" fn freopen(
    pathname: *const c_char,
    mode: *const c_char,
    stream: *mut FILE,
) -> *mut FILE {
    extern "C" {
        fn open(path: *const c_char, flags: c_int, ...) -> c_int;
        fn close(fd: c_int) -> c_int;
        fn dup3(oldfd: c_int, newfd: c_int, flags: c_int) -> c_int;
        fn fcntl(fd: c_int, cmd: c_int, ...) -> c_int;
    }

    if mode.is_null() || stream.is_null() {
        return core::ptr::null_mut();
    }

    // SAFETY: mode is non-null and points to a null-terminated string.
    let Some(open_mode) = (unsafe { OpenMode::from_ptr(mode) }) else {
        return core::ptr::null_mut();
    };

    // Flush any pending output, and give back the input read ahead and a pushed-back byte, before
    // detaching from the old file. The new mode tells whether the stream can write.
    // SAFETY: stream is a valid FILE pointer.
    unsafe { buffer::sync(stream) };
    (*stream).no_writes = c_int::from(open_mode.read_only());

    // With no pathname, leave the stream attached to its current descriptor, which `e` makes
    // close-on-exec while keeping its other flags. If that fails, close the stream, as when the new
    // file cannot be opened.
    if pathname.is_null() {
        if open_mode.close_on_exec() {
            let fd: c_int = (*stream).fd;
            // SAFETY: F_GETFD takes no argument, and F_SETFD an int.
            let fd_flags: c_int = unsafe { fcntl(fd, F_GETFD) };
            if fd_flags < 0 || unsafe { fcntl(fd, F_SETFD, fd_flags | FD_CLOEXEC) } < 0 {
                // SAFETY: stream is a valid FILE pointer.
                return unsafe { close_on_failure(stream) };
            }
        }
        return stream;
    }

    let perm: mode_t = 0o666;
    // SAFETY: pathname is non-null, flags and permissions are valid.
    let newfd: c_int = unsafe { open(pathname, open_mode.flags(), perm) };
    if newfd < 0 {
        // SAFETY: stream is a valid FILE pointer.
        return unsafe { close_on_failure(stream) };
    }

    let oldfd: c_int = (*stream).fd;
    if oldfd < 0 {
        // SAFETY: newfd is a valid open descriptor, and stream a valid FILE pointer.
        unsafe { close(newfd) };
        return unsafe { close_on_failure(stream) };
    }

    // Retarget the stream's descriptor at the freshly opened file. dup3() sets FD_CLOEXEC on it
    // atomically if the mode has `e`, and clears its descriptor flags otherwise.
    if newfd != oldfd {
        // SAFETY: both descriptors are valid and differ; dup3 closes oldfd if necessary.
        if unsafe { dup3(newfd, oldfd, open_mode.flags() & O_CLOEXEC) } < 0 {
            // SAFETY: newfd is a valid open descriptor, and stream a valid FILE pointer.
            unsafe { close(newfd) };
            return unsafe { close_on_failure(stream) };
        }
        // SAFETY: newfd has been duplicated onto oldfd and is no longer needed.
        unsafe { close(newfd) };
    }

    // Reset the stream's status indicators and buffer for the new file, whose first read or write
    // picks the buffering mode of the stream again.
    (*stream).eof = 0;
    (*stream).error = 0;
    (*stream).ungetc_buf = -1;
    (*stream).orientation = 0;
    // SAFETY: stream is a valid FILE pointer.
    unsafe { buffer::release(stream) };
    (*stream).mode = MODE_UNSET;

    stream
}

/// Closes `stream`, as POSIX requires of a `freopen()` that fails to open the new file, and returns
/// a null pointer, keeping the `errno` of the failure. As for `fclose()`, a standard stream is only
/// flushed.
///
/// # Safety
///
/// `stream` must point to a valid, open [`FILE`] structure, which must not be used afterwards.
unsafe fn close_on_failure(stream: *mut FILE) -> *mut FILE {
    // SAFETY: __errno_location() returns a valid pointer to the errno of the calling thread.
    let error: c_int = unsafe { *__errno_location() };
    // SAFETY: stream is a valid, open FILE.
    unsafe { crate::fclose::fclose(stream) };
    // SAFETY: __errno_location() returns a valid pointer to the errno of the calling thread.
    unsafe { *__errno_location() = error };
    core::ptr::null_mut()
}
