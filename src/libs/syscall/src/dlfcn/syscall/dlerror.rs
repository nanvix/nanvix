// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::fork_handlers::{
    lock_masked,
    MaskedGuard,
};
use ::core::{
    ffi::CStr,
    ptr,
};
use ::spin::Mutex;
use ::sysapi::ffi::c_char;

//==================================================================================================
// Structures
//==================================================================================================

/// Error of the dynamic linking interface that `dlerror()` did not report yet.
pub(super) struct DlError {
    /// Error message, as a null-terminated string.
    msg: [u8; Self::MAX_ERROR_MSG_LEN],
    /// Whether an error occurred since `dlerror()` last reported one.
    set: bool,
}

//==================================================================================================
// Global Variables
//==================================================================================================

/// Last error that `dlerror()` did not report yet. `fork()` takes the lock, so its holders block
/// the signals that they could catch (see [`lock_masked()`]).
pub(super) static DL_LAST_ERROR: Mutex<DlError> = Mutex::new(DlError::new());

//==================================================================================================
// Implementations
//==================================================================================================

impl DlError {
    /// Maximum length of an error message, including the terminating null byte.
    const MAX_ERROR_MSG_LEN: usize = 256;

    /// Creates an empty error.
    const fn new() -> Self {
        Self {
            msg: [0; Self::MAX_ERROR_MSG_LEN],
            set: false,
        }
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Records the error that `dlerror()` reports next.
///
/// # Parameters
///
/// - `msg`: Error message, which is truncated to 255 bytes.
///
pub fn set_last_error(msg: &str) {
    let mut error: MaskedGuard<'_, DlError> = lock_masked(&DL_LAST_ERROR);
    let len: usize = msg.len().min(DlError::MAX_ERROR_MSG_LEN - 1);
    error.msg[..len].copy_from_slice(&msg.as_bytes()[..len]);
    error.msg[len] = 0;
    error.set = true;
}

///
/// # Description
///
/// Takes the error that `dlerror()` reports.
///
/// # Returns
///
/// A pointer to the error message, as a null-terminated string that stays valid until an error is
/// recorded again, or a null pointer if no error was recorded since the last call.
///
pub fn take_last_error() -> *const c_char {
    let mut error: MaskedGuard<'_, DlError> = lock_masked(&DL_LAST_ERROR);
    if !::core::mem::replace(&mut error.set, false) {
        return ptr::null();
    }
    CStr::from_bytes_until_nul(&error.msg).map_or(ptr::null(), CStr::as_ptr)
}
