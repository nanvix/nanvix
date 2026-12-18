// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use ::sys::error::{
    Error,
    ErrorCode,
};
use ::sysapi::{
    fcntl::file_creation_flags::{
        O_CLOEXEC,
        O_CLOFORK,
    },
    ffi::c_int,
};

//==================================================================================================
// Constants
//==================================================================================================

/// Flags that `dup3()` accepts.
const DUP3_FLAGS: c_int = O_CLOEXEC | O_CLOFORK;

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Duplicates `oldfd` onto the specific descriptor `newfd`, as `dup2()` does, but with the
/// per-descriptor flags that `flags` requests: `O_CLOEXEC` sets `FD_CLOEXEC` and `O_CLOFORK` sets
/// `FD_CLOFORK` on `newfd`, and the flags that `flags` does not request are clear. vfsd sets them as
/// it re-points `newfd`, so no `fork` or `exec` can observe `newfd` without them.
///
/// # Parameters
///
/// - `oldfd`: Descriptor to duplicate.
/// - `newfd`: Descriptor that is made to alias `oldfd`, closing whatever it referred to.
/// - `flags`: Bitwise OR of zero or more of `O_CLOEXEC` and `O_CLOFORK`.
///
/// # Returns
///
/// On success, `newfd` is returned. On failure, an error is returned instead.
///
/// # Errors
///
/// - [`ErrorCode::InvalidArgument`]: `oldfd` equals `newfd`, or `flags` has a bit set other than
///   `O_CLOEXEC` and `O_CLOFORK`.
/// - [`ErrorCode::BadFile`]: `oldfd` is not an open descriptor, or `newfd` is out of range.
///
pub fn dup3(oldfd: c_int, newfd: c_int, flags: c_int) -> Result<c_int, Error> {
    ::syslog::trace!("dup3(): oldfd={oldfd:?}, newfd={newfd:?}, flags={flags:#x}");

    if flags & !DUP3_FLAGS != 0 {
        let reason: &str = "unsupported descriptor flags";
        ::syslog::warn!("dup3(): {reason} (oldfd={oldfd}, newfd={newfd}, flags={flags:#x})");
        return Err(Error::new(ErrorCode::InvalidArgument, reason));
    }
    if oldfd == newfd {
        let reason: &str = "same descriptor";
        ::syslog::warn!("dup3(): {reason} (oldfd={oldfd}, newfd={newfd})");
        return Err(Error::new(ErrorCode::InvalidArgument, reason));
    }

    super::dup2::dup2_via_vfsd(oldfd, newfd, super::descriptor_flags(flags))
}
