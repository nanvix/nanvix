// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use ::alloc::boxed::Box;
use ::core::ptr;
use ::sysapi::ffi::c_int;
use ::syscall::{
    dirent::DirectoryStream,
    errno::__errno_location,
};
use ::syslog::trace_libcall;

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Opens a directory stream for the directory associated with the already-open file descriptor
/// `fd`. The stream is positioned at the current position of the directory, which is its first
/// entry unless the directory was read or sought through `fd` before.
///
/// Upon success, the stream owns `fd`: `closedir()` closes it, and the caller should use `fd`
/// only through `dirfd()` until then.
///
/// # Parameters
///
/// - `fd`: An open file descriptor referring to a directory, open for reading.
///
/// # Returns
///
/// On success returns a pointer to an opaque `DIR` stream object. On failure returns a null
/// pointer, sets `errno`, and leaves `fd` open:
///
/// - `EBADF`: `fd` is not a valid file descriptor open for reading.
/// - `ENOTDIR`: `fd` does not refer to a directory.
///
/// # Safety
///
/// This function is safe to call with any integer. The returned pointer must be released with
/// `closedir()`.
///
#[unsafe(no_mangle)]
#[trace_libcall]
pub unsafe extern "C" fn fdopendir(fd: c_int) -> *mut DirectoryStream {
    match ::syscall::dirent::fdopendir(fd) {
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
/// Resets the position of the directory stream `dirp` to the beginning of the directory. The
/// following reads list the current contents of the directory, as a new `opendir()` would.
///
/// # Parameters
///
/// - `dirp`: Directory stream returned by `opendir()` or `fdopendir()`.
///
/// # Safety
///
/// This function is unsafe because it dereferences `dirp`. It is safe to call if `dirp` is null
/// (which is ignored) or points to a directory stream that has not been closed by `closedir()`.
///
#[unsafe(no_mangle)]
#[trace_libcall]
pub unsafe extern "C" fn rewinddir(dirp: *mut DirectoryStream) {
    let Some(dirp) = dirp.as_mut() else {
        ::syslog::warn!("rewinddir(): invalid directory stream (dirp={dirp:?})");
        return;
    };

    // POSIX defines no errors for rewinddir(), so a failure leaves errno untouched.
    if let Err(error) = ::syscall::dirent::rewinddir(dirp) {
        ::syslog::warn!("rewinddir(): {error:?} (fd={})", dirp.fd());
    }
}
