// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use ::alloc::boxed::Box;
use ::core::ptr;
use ::sysapi::ffi::c_int;
use ::syscall::{
    dirent::{
        self,
        DirectoryStream,
    },
    errno::__errno_location,
};
use ::syslog::trace_libcall;

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// The `fdopendir()` function opens a directory stream for the directory that the open file
/// descriptor `fd` refers to. Upon successful completion, the stream owns `fd`: `dirfd()` returns
/// it, and `closedir()` closes it. The application must not use `fd` otherwise while the stream is
/// open. Like the descriptor that `opendir()` opens, `fd` is then close-on-exec: `FD_CLOEXEC` is
/// set on it, and its other flags are kept.
///
/// The stream reads from the directory position of the open file description of `fd`, which the
/// descriptors duplicated from `fd` share: it lists the whole directory unless that position was
/// advanced before. Seeking `fd` to offset zero, or calling `rewinddir()` on the stream, resets the
/// position.
///
/// # Parameters
///
/// - `fd`: Open file descriptor of a directory.
///
/// # Returns
///
/// Upon successful completion, a pointer to a `DirectoryStream` object is returned. Otherwise, a
/// null pointer is returned, `errno` is set to indicate the error, and `fd` stays open.
///
/// # Errors
///
/// - `EBADF`: `fd` is not an open file descriptor, or it is not open for reading (it is open for
///   writing or for searching only).
/// - `ENOTDIR`: `fd` does not refer to a directory.
///
/// # Safety
///
/// This function is unsafe because it is exported with the C ABI and writes `errno`. It is safe to
/// call with any value of `fd`.
///
/// The returned pointer is owned by the caller and must be released with `closedir()`. Failing to
/// do so leaks the stream and its file descriptor.
///
#[unsafe(no_mangle)]
#[trace_libcall]
pub unsafe extern "C" fn fdopendir(fd: c_int) -> *mut DirectoryStream {
    // Open directory stream and check for errors.
    match dirent::fdopendir(fd) {
        Ok(dirp) => Box::into_raw(dirp),
        Err(error) => {
            ::syslog::warn!("fdopendir(): {error:?} (fd={fd})");
            *__errno_location() = error.code.get();
            ptr::null_mut()
        },
    }
}

///
/// # Description
///
/// The `rewinddir()` function resets the position of the directory stream `dirp` to the beginning
/// of its directory. The stream then refers to the current state of the directory, as a call to
/// `opendir()` would: it lists the entries that were added to the directory before the call, and
/// no longer lists the ones that were removed.
///
/// # Parameters
///
/// - `dirp`: Pointer to a `DirectoryStream` object that was returned by `opendir()` or
///   `fdopendir()`.
///
/// # Safety
///
/// This function is unsafe because it may dereference a raw pointer (`dirp`). It is safe to call
/// this function if and only if all the following conditions are met:
/// - `dirp` is null, or it points to a valid `DirectoryStream` object that was previously returned
///   by `opendir()` or `fdopendir()`
/// - `dirp` has not been closed by a previous call to `closedir()`
/// - `dirp` remains valid for the duration of the function call
///
#[unsafe(no_mangle)]
#[trace_libcall]
pub unsafe extern "C" fn rewinddir(dirp: *mut DirectoryStream) {
    // Check if directory stream is invalid.
    let Some(dirp) = dirp.as_mut() else {
        ::syslog::warn!("rewinddir(): invalid directory stream (dirp={dirp:?})");
        return;
    };

    // `rewinddir()` reports no errors: a stream that cannot be rewound stays where it was.
    if let Err(error) = dirent::rewinddir(dirp) {
        ::syslog::warn!("rewinddir(): {error:?} (fd={})", dirp.fd());
    }
}
