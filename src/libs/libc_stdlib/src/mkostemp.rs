// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    set_errno,
    tmpname,
};
use ::sysapi::{
    errno::{
        __errno_location,
        EEXIST,
        EINVAL,
    },
    fcntl::{
        file_access_mode::O_RDWR,
        file_creation_flags::{
            O_CREAT,
            O_EXCL,
        },
    },
    ffi::{
        c_char,
        c_int,
    },
    pthread::PTHREAD_CANCEL_DISABLE,
    sys_stat::file_mode::{
        S_IRUSR,
        S_IWUSR,
    },
};

//==================================================================================================
// Constants
//==================================================================================================

/// Maximum number of distinct names to try before giving up.
const MAX_ATTEMPTS: u32 = 128;

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Generates a unique temporary file name from `template`, creates and opens the file with mode
/// `0600`, and returns its file descriptor. The trailing `XXXXXX` of `template` is replaced in place
/// with the characters used in the successful name. The file is created with `O_EXCL`, so it is
/// guaranteed not to have existed beforehand. Additional `flag` bits are passed to `open()` together
/// with `O_RDWR | O_CREAT | O_EXCL`. It is not a cancellation point: it calls `open()`, which is
/// one, with cancellation disabled, and a pending request is acted upon at the next one instead.
///
/// # Parameters
///
/// - `template`: Pointer to a modifiable null-terminated string ending in `XXXXXX`.
/// - `flag`: Additional flags to pass to `open()`.
///
/// # Returns
///
/// An open file descriptor on success, or `-1` on error with `errno` set (`EINVAL` if the template
/// does not end in `XXXXXX`, or the error reported by `open()`).
///
/// # Safety
///
/// This function is unsafe because it dereferences raw pointers. The caller must ensure that
/// `template` points to a writable null-terminated string.
///
/// # References
///
/// - <https://pubs.opengroup.org/onlinepubs/9799919799/functions/mkostemp.html>
///
#[cfg_attr(not(feature = "std"), unsafe(no_mangle))]
pub unsafe extern "C" fn mkostemp(template: *mut c_char, flag: c_int) -> c_int {
    unsafe extern "C" {
        fn open(path: *const c_char, flags: c_int, ...) -> c_int;
    }

    let Some(len) = tmpname::validate(template) else {
        set_errno(EINVAL);
        return -1;
    };

    let mut attempts: u32 = 0;
    while attempts < MAX_ATTEMPTS {
        // SAFETY: validate() confirmed the template is at least SUFFIX_LEN bytes long.
        unsafe { tmpname::randomize_suffix(template, len) };

        let previous: Option<c_int> = set_cancel_state(PTHREAD_CANCEL_DISABLE);
        // SAFETY: template is a valid null-terminated path; flags and mode are valid.
        let fd: c_int =
            unsafe { open(template, flag | O_RDWR | O_CREAT | O_EXCL, S_IRUSR | S_IWUSR) };
        if let Some(previous) = previous {
            let _state: Option<c_int> = set_cancel_state(previous);
        }
        if fd >= 0 {
            return fd;
        }

        // Only a name collision warrants another attempt; any other error is fatal and `open()`
        // has already set `errno`.
        // SAFETY: __errno_location() returns a valid pointer to errno.
        if unsafe { *__errno_location() } != EEXIST {
            return -1;
        }

        attempts += 1;
    }

    set_errno(EEXIST);
    -1
}

/// Sets the cancellation state of the calling thread, and returns the previous one, or `None` if it
/// could not be set. It leaves `errno` alone.
#[cfg(not(feature = "std"))]
fn set_cancel_state(state: c_int) -> Option<c_int> {
    unsafe extern "C" {
        fn pthread_setcancelstate(state: c_int, oldstate: *mut c_int) -> c_int;
    }
    let mut previous: c_int = state;
    // SAFETY: `previous` is a valid `c_int`.
    (unsafe { pthread_setcancelstate(state, &mut previous) } == 0).then_some(previous)
}

/// Leaves the cancellation state of the calling thread alone: the host builds of the library, for
/// its unit tests, have no cancellation.
#[cfg(feature = "std")]
fn set_cancel_state(_state: c_int) -> Option<c_int> {
    None
}
