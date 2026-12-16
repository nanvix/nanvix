// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use ::core::ptr;
use ::sysapi::ffi::c_int;

//==================================================================================================
// Types
//==================================================================================================

/// Minimal FILE structure wrapping a file descriptor.
#[repr(C)]
pub struct FILE {
    /// File descriptor.
    pub fd: c_int,
    /// End-of-file indicator (0 = not EOF).
    pub eof: c_int,
    /// Error indicator (0 = no error).
    pub error: c_int,
    /// One-character push-back buffer for [`ungetc`](`crate::ungetc::ungetc`) (-1 = empty).
    pub ungetc_buf: c_int,
    /// Stream orientation (0 = unoriented, >0 = wide, <0 = byte).
    pub orientation: c_int,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl FILE {
    ///
    /// # Description
    ///
    /// Creates a stream for the file descriptor `fd`, with clear status indicators.
    ///
    /// # Parameters
    ///
    /// - `fd`: File descriptor.
    ///
    /// # Returns
    ///
    /// The new stream.
    ///
    // Inlined, so that a crate that only builds a stream (such as the unit tests of another crate)
    // does not link the code of this crate, which calls the I/O functions of the C runtime.
    #[inline]
    pub const fn new(fd: c_int) -> Self {
        Self {
            fd,
            eof: 0,
            error: 0,
            ungetc_buf: -1,
            orientation: 0,
        }
    }
}

//==================================================================================================
// Static Data
//==================================================================================================

/// Standard input stream.
static mut STDIN_FILE: FILE = FILE::new(0);
/// Standard output stream.
static mut STDOUT_FILE: FILE = FILE::new(1);
/// Standard error stream.
static mut STDERR_FILE: FILE = FILE::new(2);

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Returns a pointer to the standard input stream.
///
/// # Returns
///
/// A mutable pointer to the standard input [`FILE`].
///
/// # Safety
///
/// The caller must ensure that no data races occur when accessing the returned pointer.
///
#[cfg_attr(not(feature = "std"), unsafe(no_mangle))]
pub unsafe extern "C" fn stdin() -> *mut FILE {
    &raw mut STDIN_FILE
}

///
/// # Description
///
/// Returns a pointer to the standard output stream.
///
/// # Returns
///
/// A mutable pointer to the standard output [`FILE`].
///
/// # Safety
///
/// The caller must ensure that no data races occur when accessing the returned pointer.
///
#[cfg_attr(not(feature = "std"), unsafe(no_mangle))]
pub unsafe extern "C" fn stdout() -> *mut FILE {
    &raw mut STDOUT_FILE
}

///
/// # Description
///
/// Returns a pointer to the standard error stream.
///
/// # Returns
///
/// A mutable pointer to the standard error [`FILE`].
///
/// # Safety
///
/// The caller must ensure that no data races occur when accessing the returned pointer.
///
#[cfg_attr(not(feature = "std"), unsafe(no_mangle))]
pub unsafe extern "C" fn stderr() -> *mut FILE {
    &raw mut STDERR_FILE
}

/// Tells whether `stream` is one of the standard streams, which are never closed or freed.
pub(crate) fn is_standard(stream: *mut FILE) -> bool {
    // Identify the standard streams by pointer identity rather than by descriptor value, because a
    // regular stream may legitimately own descriptor 0, 1, or 2 if a standard descriptor was closed.
    // SAFETY: the accessors only return the addresses of the static standard streams.
    unsafe { ptr::eq(stream, stdin()) || ptr::eq(stream, stdout()) || ptr::eq(stream, stderr()) }
}

//==================================================================================================
// Tests
//==================================================================================================

#[cfg(all(test, feature = "std"))]
mod test;
