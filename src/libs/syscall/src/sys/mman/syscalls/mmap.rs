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
            relock_segments,
            LockedSegments,
            Segments,
        },
        MemoryMapProtectionFlags,
    },
};
use ::spin::MutexGuard;
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    mm::{
        MemoryObjectIdentifier,
        VirtualAddress,
    },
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
/// The range of the segment is reserved, and recorded as in flight, with the map of memory segments
/// locked. Its pages are mapped with the map unlocked, so that the lock is not held across the
/// kernel call that maps them. The segment is added to the map, and the record removed, with the
/// map locked again. So `fork()`, which locks the map, duplicates the process either before the
/// range is reserved, or after the segment is in the map, or in between, and then the child unmaps
/// and releases the range (see `unlock_segments_in_child()`). The signals that the calling thread
/// could catch stay blocked throughout, so that no handler of the thread forks while the range is
/// in flight, which would have the child both finish the mapping and resume it. No handler could
/// run during the kernel call anyway.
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
/// that it reserved for the segment, so that later mappings can reuse it.
///
pub fn mmap(length: usize, prot: MemoryMapProtectionFlags) -> Result<VirtualAddress, Error> {
    map(length, prot, |base, size| MemorySegment::map(base, size, prot.into(), false))
}

///
/// # Description
///
/// Maps a new memory segment of shared pages, as [`mmap()`] maps one of private pages. A write to a
/// shared page is visible at once to every process that maps it: the pages stay shared with the
/// children of `fork()`, instead of being copied on write, also when their protection changes.
///
/// The range of the segment is in flight while its pages are mapped, as in [`mmap()`]. The child of
/// a `fork()` that duplicates the process meanwhile shares the pages that are mapped by then, if
/// any, and unmaps them before it releases the range, which drops only its own references to their
/// frames: the pages stay mapped in the calling process.
///
/// # Parameters
///
/// - `length`: Length of the memory segment to be mapped.
/// - `prot`: Protection flags for the memory segment.
///
/// # Returns
///
/// On success, this function returns the base address of the newly mapped memory segment. On
/// failure, it returns an `Error` indicating the reason for the failure, as [`mmap()`] does.
///
pub fn mmap_shared(length: usize, prot: MemoryMapProtectionFlags) -> Result<VirtualAddress, Error> {
    map(length, prot, |base, size| MemorySegment::map(base, size, prot.into(), true))
}

///
/// # Description
///
/// Maps a new memory segment of the pages of a memory object, from page `first` on, shared or
/// private (see [`MemorySegment::map_object()`]), as [`mmap()`] maps one of new pages.
///
/// # Parameters
///
/// - `length`: Length of the memory segment to be mapped.
/// - `prot`: Protection flags for the memory segment.
/// - `shared`: Whether the pages of the segment are shared rather than private.
/// - `object`: Memory object to map, which the process has the right to map.
/// - `first`: First page of the memory object to map.
/// - `writable`: Whether the process may write the memory object.
///
/// # Returns
///
/// On success, this function returns the base address of the newly mapped memory segment. On
/// failure, it returns an `Error` indicating the reason for the failure, as [`mmap()`] does.
///
pub fn mmap_object(
    length: usize,
    prot: MemoryMapProtectionFlags,
    shared: bool,
    object: MemoryObjectIdentifier,
    first: usize,
    writable: bool,
) -> Result<VirtualAddress, Error> {
    map(length, prot, |base, size| {
        MemorySegment::map_object(base, size, prot.into(), shared, object, first, writable)
    })
}

/// Maps a new memory segment, whose pages `map_pages` maps at a base address, for [`mmap()`],
/// [`mmap_shared()`], and [`mmap_object()`].
fn map(
    length: usize,
    prot: MemoryMapProtectionFlags,
    map_pages: impl FnOnce(VirtualAddress, usize) -> Result<MemorySegment, Error>,
) -> Result<VirtualAddress, Error> {
    ::syslog::trace!("mmap(): length={length}, prot={prot:?}");

    // Page-align the requested length upfront so the same value is used for both the virtual
    // address reservation and the physical page mapping.
    let aligned_length: usize = ::sys::mm::align_up(length, ::arch::mem::PAGE_ALIGNMENT)
        .ok_or_else(|| {
            let reason: &str = "align_up overflow";
            ::syslog::warn!("mmap(): {reason} (length={length})");
            Error::new(ErrorCode::InvalidArgument, reason)
        })?;

    // Reserve virtual address space from the unified mmap region, and record it as in flight.
    let mut locked: LockedSegments = lock_segments()?;
    let segment_base: VirtualAddress = mmap_reserve(aligned_length)?;
    if let Err(error) = locked
        .segments
        .record_in_flight(segment_base, aligned_length)
    {
        release(segment_base, aligned_length);
        return Err(error);
    }

    // Map the pages of the segment with the map unlocked.
    let LockedSegments {
        segments,
        _signal_mask: signal_mask,
    } = locked;
    drop(segments);
    let mapped: Result<MemorySegment, Error> = map_pages(segment_base, aligned_length);

    // Add the new segment to the map, or release its range, and remove the record.
    let mut segments: MutexGuard<'static, Segments> = relock_segments();
    segments.forget_in_flight(segment_base, aligned_length);
    let result: Result<VirtualAddress, Error> = match mapped {
        Ok(segment) => {
            segments.mapped.insert(segment_base, segment);
            Ok(segment_base)
        },
        Err(error) => {
            // Nothing is mapped, because the kernel rolls back a mapping that fails part-way.
            release(segment_base, aligned_length);
            Err(error)
        },
    };

    // The map is unlocked before the signal mask is restored.
    drop(segments);
    drop(signal_mask);
    result
}

///
/// # Description
///
/// Releases the range that [`map()`] reserved for a segment that it did not map.
///
/// # Parameters
///
/// - `base`: Base address of the range.
/// - `length`: Length of the range in bytes.
///
fn release(base: VirtualAddress, length: usize) {
    if let Err(_error) = vaddr::release(base, length) {
        ::syslog::warn!(
            "mmap(): failed to release range (base={base:?}, length={length}, error={_error:?})"
        );
    }
}
