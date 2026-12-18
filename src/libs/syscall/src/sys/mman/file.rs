// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Checks of the arguments of `mmap()` that only a mapping of a file has.

//==================================================================================================
// Imports
//==================================================================================================

use ::arch::mem::PAGE_SIZE;
use ::sys::error::{
    Error,
    ErrorCode,
};
use ::sysapi::{
    fcntl::file_access_mode::{
        O_ACCMODE,
        O_RDONLY,
        O_RDWR,
    },
    ffi::c_int,
    sys_stat::file_type::S_ISREG,
    sys_types::{
        mode_t,
        off_t,
    },
};

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Checks the range of a file that a mapping covers.
///
/// # Parameters
///
/// - `offset`: Offset in the file of the first byte of the mapping.
/// - `length`: Length of the mapping in bytes.
///
/// # Returns
///
/// On success, empty is returned. On failure, an error is returned instead.
///
/// # Errors
///
/// - [`ErrorCode::InvalidArgument`]: `offset` is negative, or it is not a multiple of the page size.
/// - [`ErrorCode::ValueOverflow`]: The mapping ends past the largest offset of a file.
///
pub(crate) fn check_range(offset: off_t, length: usize) -> Result<(), Error> {
    let page_size: u64 = u64::try_from(PAGE_SIZE).unwrap_or(u64::MAX);
    let start: u64 = match u64::try_from(offset) {
        Ok(start) if start.is_multiple_of(page_size) => start,
        _ => {
            return Err(Error::new(
                ErrorCode::InvalidArgument,
                "offset is negative or not page-aligned",
            ))
        },
    };

    // A file has no byte past the largest value of `off_t`.
    match u64::try_from(length)
        .ok()
        .and_then(|length| start.checked_add(length))
    {
        Some(end) if end <= off_t::MAX.unsigned_abs() => Ok(()),
        _ => Err(Error::new(ErrorCode::ValueOverflow, "mapping ends past the largest file offset")),
    }
}

///
/// # Description
///
/// Checks that a file can be mapped: only a regular file can.
///
/// # Parameters
///
/// - `mode`: Mode of the file, as `fstat()` reports it.
///
/// # Returns
///
/// On success, empty is returned. On failure, an error is returned instead.
///
/// # Errors
///
/// - [`ErrorCode::NoSuchDevice`]: The file is not a regular file.
///
pub(crate) fn check_file_type(mode: mode_t) -> Result<(), Error> {
    if S_ISREG(mode) {
        Ok(())
    } else {
        Err(Error::new(ErrorCode::NoSuchDevice, "file is not a regular file"))
    }
}

///
/// # Description
///
/// Checks that a descriptor gives the access that a mapping of its file needs: it must be open for
/// reading.
///
/// # Parameters
///
/// - `status_flags`: Status flags of the descriptor, as `fcntl(F_GETFL)` reports them.
///
/// # Returns
///
/// On success, empty is returned. On failure, an error is returned instead.
///
/// # Errors
///
/// - [`ErrorCode::PermissionDenied`]: The descriptor is not open for reading.
///
pub(crate) fn check_access(status_flags: c_int) -> Result<(), Error> {
    match status_flags & O_ACCMODE {
        O_RDONLY | O_RDWR => Ok(()),
        _ => Err(Error::new(ErrorCode::PermissionDenied, "descriptor is not open for reading")),
    }
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(all(test, feature = "std"))]
mod tests;
