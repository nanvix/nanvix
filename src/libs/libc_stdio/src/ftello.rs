// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    SEEK_CUR,
    streams::FILE,
};
use ::sysapi::{
    ffi::c_int,
    sys_types::off_t,
};

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Returns the current value of the file position indicator for the stream pointed to by
/// `stream`. Unlike [`ftell()`], the result is expressed as an `off_t`, allowing offsets that do
/// not fit in a `long`.
///
/// # Parameters
///
/// - `stream`: Pointer to the target [`FILE`] stream.
///
/// # Returns
///
/// The current file position on success, or `-1` on error.
///
/// # Safety
///
/// This function is unsafe because it dereferences raw pointers. The caller must ensure that
/// `stream` points to a valid, open [`FILE`] structure.
///
/// # References
///
/// - <https://pubs.opengroup.org/onlinepubs/9799919799/functions/ftello.html>
///
#[cfg_attr(not(feature = "std"), unsafe(no_mangle))]
pub unsafe extern "C" fn ftello(stream: *mut FILE) -> off_t {
    unsafe extern "C" {
        fn lseek(fd: c_int, offset: off_t, whence: c_int) -> off_t;
    }

    if stream.is_null() {
        return -1;
    }

    // SAFETY: the caller guarantees that `stream` points to a valid `FILE`.
    let fd: c_int = unsafe { (*stream).fd };
    // SAFETY: fd comes from a valid FILE.
    let pos: off_t = unsafe { lseek(fd, 0, SEEK_CUR) };
    if pos < 0 {
        // Reflect the seek failure in the stream's error indicator so ferror() reports it.
        // SAFETY: the caller guarantees that `stream` points to a valid `FILE`.
        unsafe { (*stream).error = 1 };
        return -1;
    }
    // A lookahead byte has been read from the descriptor but not consumed from the stream.
    // SAFETY: the caller guarantees that `stream` points to a valid `FILE`.
    pos - off_t::from(unsafe { (*stream).ungetc_buf } != crate::EOF)
}
