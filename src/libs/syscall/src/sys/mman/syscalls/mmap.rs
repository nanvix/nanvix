// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    safe::mem::segment::MemorySegment,
    sys::mman::{
        syscalls::{
            lock_segments,
            mmap_reserve,
            unmap_and_release,
            LockedSegments,
        },
        MemoryMapProtectionFlags,
    },
};
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    mm::VirtualAddress,
};
use ::sysalloc::vaddr;

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Maps a new memory segment.
///
/// # Parameters
///
/// - `length`: Length of the memory segment to be mapped.
/// - `prot`: Protection flags for the memory segment.
///
/// # Returns
///
/// On success, this function returns the base address of the newly mapped memory segment.
/// On failure, it returns an `Error` indicating the reason for the failure, and releases the range
/// that it reserved for the segment, so that later mappings can reuse it, unless a page of the
/// range could not be unmapped.
///
pub fn mmap(length: usize, prot: MemoryMapProtectionFlags) -> Result<VirtualAddress, Error> {
    ::syslog::trace!("mmap(): length={length}, prot={prot:?}");

    // Page-align the requested length upfront so the same value is used for both the virtual
    // address reservation and the physical page mapping.
    let aligned_length: usize = ::sys::mm::align_up(length, ::arch::mem::PAGE_ALIGNMENT)
        .ok_or_else(|| {
            let reason: &str = "align_up overflow";
            ::syslog::warn!("mmap(): {reason} (length={length})");
            Error::new(ErrorCode::InvalidArgument, reason)
        })?;

    // Reserve virtual address space from the unified mmap region.
    let segment_base: VirtualAddress = mmap_reserve(aligned_length)?;

    // Attempt to allocate a new memory segment (maps physical pages).
    let segment: MemorySegment = match MemorySegment::new(segment_base, aligned_length, prot.into())
    {
        Ok(segment) => segment,
        Err(error) => {
            // Nothing is mapped, because the kernel rolls back a mapping that fails part-way.
            if let Err(_error) = vaddr::release(segment_base, aligned_length) {
                ::syslog::warn!(
                    "mmap(): failed to release range (base={segment_base:?}, \
                     length={aligned_length}, error={_error:?})"
                );
            }
            return Err(error);
        },
    };

    // Add new segment to the map of memory segments. The segment is mapped before the map is
    // locked, so that the lock is not held across the kernel call that maps it.
    let mut segments: LockedSegments = match lock_segments() {
        Ok(segments) => segments,
        Err(error) => {
            unmap_and_release(segment);
            return Err(error);
        },
    };
    segments.insert(segment.base(), segment);

    Ok(segment_base)
}
