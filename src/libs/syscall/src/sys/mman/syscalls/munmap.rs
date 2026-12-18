// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    rpc::SignalMaskGuard,
    safe::mem::segment::MemorySegment,
    sys::mman::{
        file::FileMapping,
        syscalls::{
            file::write_back_before_unmap,
            lock_segments,
            remove_pages,
            unlock_and_discard,
            LockedSegments,
        },
    },
};
use ::alloc::vec::Vec;
use ::arch::mem::PAGE_ALIGNMENT;
use ::sys::{
    error::Error,
    mm::{
        Address,
        VirtualAddress,
    },
};
use config::memory_layout::USER_MMAP_END_RAW;
use sys::{
    config::memory_layout::{
        USER_MMAP_BASE,
        USER_MMAP_END,
    },
    error::ErrorCode,
};

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Unmaps the pages of a range of memory, and releases their addresses to the virtual address
/// allocator, so that later mappings can reuse them. Mappings that lie partly in the range keep
/// their pages outside of it, with their contents and protection. Pages of the range that are not
/// mapped are skipped. The changes of the pages of shared mappings of files in the range are
/// written back first.
///
/// # Parameters
///
/// - `base`: Base address of the range.
/// - `length`: Length of the range, which is rounded up to a multiple of the page size.
///
/// # Returns
///
/// On success, this function returns empty. On failure, it returns an `Error` indicating the reason
/// for the failure.
///
pub fn munmap(base: VirtualAddress, length: usize) -> Result<(), Error> {
    ::syslog::trace!("munmap(): base={base:?}, length={length}");

    // Check if the base address is valid.
    if base < USER_MMAP_BASE || base >= USER_MMAP_END {
        let reason: &str = "invalid base address";
        syslog::warn!("munmap(): {reason} (base={base:?}, length={length})");
        return Err(Error::new(ErrorCode::InvalidArgument, reason));
    }

    // Check if base address is page-aligned.
    if !base.is_aligned(PAGE_ALIGNMENT) {
        let reason: &str = "base address is not page-aligned";
        syslog::warn!("munmap(): {reason} (base={base:?}, length={length})");
        return Err(Error::new(ErrorCode::InvalidArgument, reason));
    }

    // Check if length is zero.
    if length == 0 {
        let reason: &str = "zero length";
        syslog::warn!("munmap(): {reason} (base={base:?}, length={length})");
        return Err(Error::new(ErrorCode::InvalidArgument, reason));
    }

    // Check if end address is invalid. Every page that the range touches is unmapped.
    let end: VirtualAddress = match ::sys::mm::align_up(length, PAGE_ALIGNMENT)
        .and_then(|length| base.into_raw_value().checked_add(length))
    {
        Some(end) if end > USER_MMAP_END_RAW => {
            let reason: &str = "invalid end address";
            syslog::warn!("munmap(): {reason} (base={base:?}, length={length})");
            return Err(Error::new(ErrorCode::InvalidArgument, reason));
        },
        None => {
            let reason: &str = "end address overflow";
            syslog::warn!("munmap(): {reason} (base={base:?}, length={length})");
            return Err(Error::new(ErrorCode::InvalidArgument, reason));
        },
        Some(base_end) => VirtualAddress::from_raw_value(base_end),
    };

    // Write back the changes of the shared mappings of files in the range first, and keep signals
    // blocked until the pages are unmapped.
    let _signal_mask: Option<SignalMaskGuard> = write_back_before_unmap(base, end);

    // Remove the pages of the range from the segments map, splitting the segments that lie partly in
    // the range.
    let mut segments: LockedSegments = lock_segments()?;
    let (removed, files): (Vec<MemorySegment>, Vec<FileMapping>) =
        match remove_pages(&mut segments, base, end) {
            Ok(removed) => removed,
            Err(error) => {
                syslog::warn!(
                    "munmap(): failed to remove range (base={base:?}, length={length}, \
                     error={error:?})"
                );
                return Err(error);
            },
        };

    // Release the lock before unmapping the pages of the removed segments one at a time. The range
    // of each segment is released only once its pages are unmapped, so no other mapping can overlap
    // them while they are unmapped.
    unlock_and_discard(segments, removed, files);

    Ok(())
}
