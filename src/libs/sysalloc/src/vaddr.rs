// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use ::arch::mem::PAGE_ALIGNMENT;
use ::range_allocator::{
    RangeAllocator,
    RangeAllocatorError,
};
use ::spin::Mutex;
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    mm::{
        self,
        Address,
        VirtualAddress,
    },
};

//==================================================================================================
// Constants
//==================================================================================================

/// Maximum number of disjoint free ranges that the allocator keeps track of. A released range that
/// would need more stays reserved.
const MAX_FREE_RANGES: usize = 128;

//==================================================================================================
// Global Variables
//==================================================================================================

/// Allocator of the unified virtual address region.
///
/// Released ranges are reused before the never-reserved part of the region, so that reserving and
/// releasing ranges over and over (e.g., for the stacks of threads that come and go) does not
/// exhaust the region. Holders of this lock only do arithmetic: they neither allocate memory nor
/// issue kernel calls.
static VADDR_NEXT: Mutex<RangeAllocator<MAX_FREE_RANGES>> = Mutex::new(RangeAllocator::new(
    ::config::memory_layout::USER_MMAP_BASE_RAW,
    ::config::memory_layout::USER_MMAP_END_RAW,
));

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Reserves a contiguous block of virtual address space from the unified mmap region without
/// mapping any physical pages. The caller is responsible for lazily mapping pages within the
/// returned range (e.g., via kernel calls).
///
/// # Parameters
///
/// - `length`: Size of the virtual address range to reserve in bytes (will be page-aligned upward).
///
/// # Returns
///
/// On success, this function returns the base address of the reserved virtual address range.
/// On failure, it returns an [`Error`] indicating the reason for the failure.
///
pub fn reserve(length: usize) -> Result<VirtualAddress, Error> {
    // Reject zero-length reservations.
    if length == 0 {
        let reason: &str = "length must be greater than zero";
        ::syslog::warn!("vaddr::reserve(): {reason} (length={length})");
        return Err(Error::new(ErrorCode::InvalidArgument, reason));
    }

    // Align up length to page size.
    let length: usize = mm::align_up(length, PAGE_ALIGNMENT).ok_or_else(|| {
        let reason: &str = "align_up overflow";
        ::syslog::warn!("vaddr::reserve(): {reason} (length={length})");
        Error::new(ErrorCode::InvalidArgument, reason)
    })?;

    let result: Result<usize, RangeAllocatorError> = VADDR_NEXT.lock().allocate(length);
    match result {
        Ok(base) => Ok(VirtualAddress::new(base)),
        Err(error) => {
            let reason: &str = "not enough virtual address space for reservation";
            ::syslog::warn!("vaddr::reserve(): {reason} (length={length}, error={error:?})");
            Err(Error::new(ErrorCode::OutOfMemory, reason))
        },
    }
}

///
/// # Description
///
/// Releases a block of virtual address space that [`reserve()`] returned, so that later
/// reservations can reuse it. The block may span several reservations, or part of one. None of its
/// pages may be mapped, because the next owner of the block expects to map them.
///
/// # Parameters
///
/// - `base`: Base address of the virtual address range to release. Must be page-aligned.
/// - `length`: Size of the virtual address range to release in bytes (will be page-aligned upward).
///
/// # Returns
///
/// On success, this function returns empty. On failure, it returns an [`Error`] indicating the
/// reason for the failure, and the range stays reserved.
///
/// # Errors
///
/// - [`ErrorCode::InvalidArgument`]: `base` is not page-aligned, `length` is zero, or part of the
///   range is not reserved.
/// - [`ErrorCode::OutOfMemory`]: too many disjoint ranges are free to keep track of this one.
///
pub fn release(base: VirtualAddress, length: usize) -> Result<(), Error> {
    // Check if the base address is page-aligned.
    if !base.is_aligned(PAGE_ALIGNMENT) {
        let reason: &str = "unaligned base address";
        ::syslog::warn!("vaddr::release(): {reason} (base={base:?}, length={length})");
        return Err(Error::new(ErrorCode::InvalidArgument, reason));
    }

    // Align up length to page size, as reserve() does.
    let length: usize = match mm::align_up(length, PAGE_ALIGNMENT) {
        Some(length) if length != 0 => length,
        _ => {
            let reason: &str = "invalid length";
            ::syslog::warn!("vaddr::release(): {reason} (base={base:?}, length={length})");
            return Err(Error::new(ErrorCode::InvalidArgument, reason));
        },
    };

    let result: Result<(), RangeAllocatorError> =
        VADDR_NEXT.lock().release(base.into_raw_value(), length);
    result.map_err(|error| {
        let (code, reason): (ErrorCode, &str) = match error {
            RangeAllocatorError::FreeListFull => {
                (ErrorCode::OutOfMemory, "too many free ranges to track the range")
            },
            _ => (ErrorCode::InvalidArgument, "range is not reserved"),
        };
        ::syslog::warn!("vaddr::release(): {reason} (base={base:?}, length={length})");
        Error::new(code, reason)
    })
}
