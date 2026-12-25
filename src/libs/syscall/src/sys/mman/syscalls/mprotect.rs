// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::sys::mman::{
    bindings::is_lock_range_mapped,
    segments::split_range,
    syscalls::{
        file::overlapping,
        lock_segments,
        LockedSegments,
    },
    MemoryMapProtectionFlags,
};
use ::arch::mem::PAGE_ALIGNMENT;
use ::config::memory_layout::USER_MMAP_END_RAW;
use ::sys::{
    config::memory_layout::{
        USER_MMAP_BASE,
        USER_MMAP_END,
    },
    error::{
        Error,
        ErrorCode,
    },
    mm::{
        Address,
        VirtualAddress,
    },
};
use ::sysapi::{
    ffi::c_int,
    sys_mman::prot_flags::PROT_WRITE,
};

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Changes the protection of the pages of a range of memory. Mappings that lie partly in the range
/// keep the protection of their pages outside of it.
///
/// # Parameters
///
/// - `base`: Base address of the range.
/// - `len`: Length of the range, which is rounded up to a multiple of the page size.
/// - `prot`: New protection flags.
///
/// # Returns
///
/// On success, this function returns empty. On failure, it returns an `Error` indicating the reason
/// for the failure. If a page of the range is not mapped, or if `prot` allows writes and the range
/// holds pages of a shared mapping of a file that is not open for writing, or shared pages of a
/// shared-memory object that the process may not write, no protection is changed.
///
pub fn mprotect(
    base: VirtualAddress,
    len: usize,
    prot: MemoryMapProtectionFlags,
) -> Result<(), Error> {
    // Check if base address is invalid.
    if base < USER_MMAP_BASE || base >= USER_MMAP_END {
        // POSIX specifies that calling `mprotect()` on an address range that was not previously
        // mapped with `mmap()` has undefined behavior. However, Linux does allow such an operation
        // to succeed. To be compatible with Linux, we simply don't change any protection flags.
        // See: https://www.man7.org/linux/man-pages/man2/mprotect.2.html
        return Ok(());
    }

    // Check if base address is page-aligned.
    if !base.is_aligned(PAGE_ALIGNMENT) {
        let reason: &'static str = "base address is not page-aligned";
        ::syslog::warn!("mprotect(): {reason} (base={base:?}, len={len}, prot={prot:?})");
        return Err(Error::new(ErrorCode::InvalidArgument, reason));
    }

    // Check if length is zero, so that the range has no pages.
    if len == 0 {
        return Ok(());
    }

    // Check if end address is invalid. The protection of every page that the range touches changes.
    let end: VirtualAddress = match ::sys::mm::align_up(len, PAGE_ALIGNMENT)
        .and_then(|len| base.into_raw_value().checked_add(len))
    {
        Some(end) if end > USER_MMAP_END_RAW => {
            let reason: &'static str = "invalid end address";
            ::syslog::warn!("mprotect(): {reason} (base={base:?}, len={len}, prot={prot:?})");
            return Err(Error::new(ErrorCode::OutOfMemory, reason));
        },
        None => {
            let reason: &'static str = "address overflow";
            ::syslog::warn!("mprotect(): {reason} (base={base:?}, len={len}, prot={prot:?})");
            return Err(Error::new(ErrorCode::OutOfMemory, reason));
        },
        Some(end) => VirtualAddress::from_raw_value(end),
    };

    // Lock the segments map.
    let mut segments: LockedSegments = lock_segments()?;

    // Check if every page of the range is mapped, before changing the protection of any of them.
    // Only the segment that contains `base`, if any, and the segments that start in the range can
    // cover it.
    let first: VirtualAddress = segments
        .range(..=base)
        .next_back()
        .map_or(base, |(segment_base, _)| *segment_base);
    let mapped: bool = is_lock_range_mapped(
        base.into_raw_value(),
        end.into_raw_value() - base.into_raw_value(),
        segments
            .range(first..end)
            .map(|(segment_base, segment)| (segment_base.into_raw_value(), segment.capacity())),
    );
    if !mapped {
        let reason: &'static str = "memory range is not mapped";
        ::syslog::warn!("mprotect(): {reason} (base={base:?}, len={len}, prot={prot:?})");
        return Err(Error::new(ErrorCode::OutOfMemory, reason));
    }

    // A shared mapping of a file that is not open for writing may never be written.
    if (c_int::from(prot) & PROT_WRITE) != 0
        && overlapping(&segments.segments.files, base, end).any(|mapping| mapping.file().is_none())
    {
        let reason: &'static str = "shared mapping of a file is not open for writing";
        ::syslog::warn!("mprotect(): {reason} (base={base:?}, len={len}, prot={prot:?})");
        return Err(Error::new(ErrorCode::PermissionDenied, reason));
    }

    // Nor may the shared pages of a shared-memory object that the process may not write.
    if (c_int::from(prot) & PROT_WRITE) != 0
        && segments
            .range(first..end)
            .any(|(_, segment)| !segment.may_write())
    {
        let reason: &'static str = "shared-memory object is not open for writing";
        ::syslog::warn!("mprotect(): {reason} (base={base:?}, len={len}, prot={prot:?})");
        return Err(Error::new(ErrorCode::PermissionDenied, reason));
    }

    // Split the segments that lie partly in the range, so that the protection of whole segments
    // changes.
    if let Err(error) = split_range(&mut segments, base, end) {
        ::syslog::warn!(
            "mprotect(): failed to split range (base={base:?}, len={len}, prot={prot:?}, \
             error={error:?})"
        );
        return Err(error);
    }

    for (_, segment) in segments.range_mut(base..end) {
        segment.set_protection(prot.into())?;
    }

    Ok(())
}
