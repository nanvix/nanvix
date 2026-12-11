// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::allocator::SignalMaskGuard;
use ::arch::mem::PAGE_ALIGNMENT;
use ::range_allocator::{
    RangeAllocator,
    RangeAllocatorError,
};
use ::spin::{
    Mutex,
    MutexGuard,
};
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
/// issue kernel calls. They block the signals that they could catch, because a handler may call
/// `fork()`, which takes the lock.
static VADDR_NEXT: Mutex<RangeAllocator<MAX_FREE_RANGES>> = Mutex::new(RangeAllocator::new(
    ::config::memory_layout::USER_MMAP_BASE_RAW,
    ::config::memory_layout::USER_MMAP_END_RAW,
));

//==================================================================================================
// Structures
//==================================================================================================

/// Holds the lock of the virtual address allocator across a process duplication.
pub struct VaddrForkGuard {
    _private: (),
}

//==================================================================================================
// Implementations
//==================================================================================================

impl VaddrForkGuard {
    /// Locks the virtual address allocator before duplicating the calling process.
    ///
    /// # Safety
    ///
    /// Signal delivery must be blocked, and the caller must not reserve or release virtual address
    /// space until this guard is dropped in both the parent and child.
    pub unsafe fn acquire() -> Self {
        let guard: MutexGuard<'_, RangeAllocator<MAX_FREE_RANGES>> = VADDR_NEXT.lock();
        ::core::mem::forget(guard);
        Self { _private: () }
    }
}

impl Drop for VaddrForkGuard {
    fn drop(&mut self) {
        // SAFETY: `acquire()` forgot the unique guard that locked this process's copy. After fork,
        // the parent and child each unlock their own private copy exactly once.
        unsafe {
            VADDR_NEXT.force_unlock();
        }
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Runs an operation on the locked allocator. The signals that the calling thread could catch are
/// blocked from before the lock is taken until after it is released, because a handler may call
/// `fork()`, which takes the lock, and handlers may run whenever an interrupt returns to user mode.
///
/// # Parameters
///
/// - `operation`: Operation to run on the allocator.
///
/// # Returns
///
/// On success, the result of the operation is returned. On failure to block signals, an [`Error`]
/// is returned instead.
///
fn with_allocator<T>(
    operation: impl FnOnce(&mut RangeAllocator<MAX_FREE_RANGES>) -> T,
) -> Result<T, Error> {
    let signal_mask: SignalMaskGuard = SignalMaskGuard::acquire().map_err(|error| {
        ::syslog::warn!("vaddr::with_allocator(): failed to block signals (error={error:?})");
        error
    })?;
    let mut allocator: MutexGuard<'_, RangeAllocator<MAX_FREE_RANGES>> = VADDR_NEXT.lock();
    let result: T = operation(&mut allocator);
    drop(allocator);
    drop(signal_mask);
    Ok(result)
}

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

    let result: Result<usize, RangeAllocatorError> =
        with_allocator(|allocator| allocator.allocate(length))?;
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
/// Reserves a given block of virtual address space from the unified mmap region without mapping any
/// physical pages, for example to grow a reservation in place. The block must not be reserved.
///
/// # Parameters
///
/// - `base`: Base address of the block. Must be page-aligned.
/// - `length`: Size of the block in bytes (will be page-aligned upward).
///
/// # Returns
///
/// On success, this function returns empty. On failure, it returns an [`Error`] indicating the
/// reason for the failure, and nothing is reserved.
///
/// # Errors
///
/// - [`ErrorCode::InvalidArgument`]: `base` is not page-aligned, or `length` is zero.
/// - [`ErrorCode::OutOfMemory`]: part of the block is reserved or lies outside of the region, or
///   too many disjoint ranges are free to keep track of the rest of a free range.
/// - Any error of the kernel call that blocks signals while the allocator is locked.
///
pub fn reserve_at(base: VirtualAddress, length: usize) -> Result<(), Error> {
    // Check if the base address is page-aligned, and align up length to page size, as reserve()
    // does.
    let length: usize = match mm::align_up(length, PAGE_ALIGNMENT) {
        Some(length) if length != 0 && base.is_aligned(PAGE_ALIGNMENT) => length,
        _ => {
            let reason: &str = "unaligned base address or invalid length";
            ::syslog::warn!("vaddr::reserve_at(): {reason} (base={base:?}, length={length})");
            return Err(Error::new(ErrorCode::InvalidArgument, reason));
        },
    };

    let result: Result<(), RangeAllocatorError> =
        with_allocator(|allocator| allocator.allocate_at(base.into_raw_value(), length))?;
    result.map_err(|error| {
        let reason: &str = "virtual address space is not free";
        ::syslog::warn!(
            "vaddr::reserve_at(): {reason} (base={base:?}, length={length}, error={error:?})"
        );
        Error::new(ErrorCode::OutOfMemory, reason)
    })
}

///
/// # Description
///
/// Releases a block of virtual address space that [`reserve()`] or [`reserve_at()`] reserved, so
/// that later reservations can reuse it. The block may span several reservations, or part of one.
/// None of its pages may be mapped, because the next owner of the block expects to map them.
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
/// - Any error of the kernel call that blocks signals while the allocator is locked.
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
        with_allocator(|allocator| allocator.release(base.into_raw_value(), length))?;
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
