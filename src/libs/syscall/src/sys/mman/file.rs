// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Checks of the arguments of `mmap()` that only a mapping of a file has, and bookkeeping of the
//! shared mappings of files.

//==================================================================================================
// Imports
//==================================================================================================

use crate::sys::mman::segments::{
    split_capacities,
    Segment,
};
use ::arch::mem::PAGE_SIZE;
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    mm::VirtualAddress,
};
use ::sysapi::{
    fcntl::file_access_mode::{
        O_ACCMODE,
        O_RDONLY,
        O_RDWR,
    },
    ffi::c_int,
    sys_mman::prot_flags::PROT_WRITE,
    sys_stat::file_type::S_ISREG,
    sys_types::{
        mode_t,
        off_t,
    },
};

//==================================================================================================
// Structures
//==================================================================================================

/// A run of pages of a shared mapping of a file. A map of runs, keyed by base address, describes
/// the shared mappings next to the map of the memory segments that holds their pages.
#[derive(Debug)]
pub(crate) struct FileMapping {
    /// Base address of the run.
    base: VirtualAddress,
    /// Size of the run in bytes, which is a multiple of the page size.
    capacity: usize,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl FileMapping {
    /// Creates a run of `capacity` bytes at `base`.
    pub(crate) fn new(base: VirtualAddress, capacity: usize) -> Self {
        Self { base, capacity }
    }
}

//==================================================================================================
// Trait Implementations
//==================================================================================================

impl Segment for FileMapping {
    fn base(&self) -> VirtualAddress {
        self.base
    }

    fn capacity(&self) -> usize {
        self.capacity
    }

    fn split_off(&mut self, at: VirtualAddress) -> Result<Self, Error> {
        let (head, tail): (usize, usize) = split_capacities(self.base, self.capacity, at)?;
        self.capacity = head;
        Ok(FileMapping {
            base: at,
            capacity: tail,
        })
    }
}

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

///
/// # Description
///
/// Checks that a descriptor gives the access that a shared mapping of its file needs, besides that
/// which [`check_access()`] checks: it must be open for writing if the mapping is writable.
///
/// # Parameters
///
/// - `status_flags`: Status flags of the descriptor, as `fcntl(F_GETFL)` reports them.
/// - `prot`: Protection of the mapping.
///
/// # Returns
///
/// On success, whether the descriptor is open for writing is returned. On failure, an error is
/// returned instead.
///
/// # Errors
///
/// - [`ErrorCode::PermissionDenied`]: The mapping is writable, and the descriptor is not open for
///   writing.
///
pub(crate) fn check_shared_access(status_flags: c_int, prot: c_int) -> Result<bool, Error> {
    let writable: bool = (status_flags & O_ACCMODE) == O_RDWR;
    if !writable && (prot & PROT_WRITE) != 0 {
        return Err(Error::new(ErrorCode::PermissionDenied, "descriptor is not open for writing"));
    }
    Ok(writable)
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(all(test, feature = "std"))]
mod tests;
