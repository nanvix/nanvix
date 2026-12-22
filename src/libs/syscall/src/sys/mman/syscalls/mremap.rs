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
        segments::{
            remove_range,
            split_range,
        },
        syscalls::{
            file::{
                overlapping,
                write_back_before_unmap,
            },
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
    error::{
        Error,
        ErrorCode,
    },
    mm::{
        AccessPermission,
        Address,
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
/// Resizes a range of memory that `mmap()` mapped, and moves it if needed and allowed. Shrinking
/// the range unmaps its pages past the new size. Growing it maps zeroed pages right past its end,
/// with the protection of its last page, if they are free. Otherwise, if the range may move, its
/// pages are copied to a new range, with their protection, and unmapped. A range that holds shared
/// pages cannot grow, as the pages that it would gain or the copies of its pages would not be shared
/// with the processes that share its pages.
/// Shrinking writes back first the changes of the pages of shared mappings of files that it unmaps.
///
/// # Parameters
///
/// - `base`: Base address of the range.
/// - `old_size`: Size of the range, which is rounded up to a multiple of the page size.
/// - `new_size`: New size of the range, which is rounded up to a multiple of the page size.
/// - `may_move`: Whether the range may move to a new base address.
///
/// # Returns
///
/// On success, this function returns the base address of the resized range. On failure, it returns
/// an `Error` indicating the reason for the failure, and the range is left unchanged.
///
/// # Errors
///
/// - [`ErrorCode::InvalidArgument`]: `base` is not page-aligned, a size is zero or cannot be
///   rounded up, or the range would grow and holds shared pages or pages of a shared mapping of
///   a file.
/// - [`ErrorCode::BadAddress`]: A page of the range is not mapped.
/// - [`ErrorCode::OutOfMemory`]: The range cannot grow in place and may not move, or there is not
///   enough memory or virtual address space.
///
pub fn mremap(
    base: VirtualAddress,
    old_size: usize,
    new_size: usize,
    may_move: bool,
) -> Result<VirtualAddress, Error> {
    ::syslog::trace!(
        "mremap(): base={base:?}, old_size={old_size}, new_size={new_size}, may_move={may_move}"
    );

    // Check if base address is page-aligned.
    if !base.is_aligned(PAGE_ALIGNMENT) {
        let reason: &str = "base address is not page-aligned";
        ::syslog::warn!("mremap(): {reason} (base={base:?})");
        return Err(Error::new(ErrorCode::InvalidArgument, reason));
    }

    // Check if a size is zero, or cannot be rounded up. Every page that a size touches is resized.
    let (old_size, new_size): (usize, usize) = match (
        ::sys::mm::align_up(old_size, PAGE_ALIGNMENT),
        ::sys::mm::align_up(new_size, PAGE_ALIGNMENT),
    ) {
        (Some(old_size), Some(new_size)) if old_size != 0 && new_size != 0 => (old_size, new_size),
        _ => {
            let reason: &str = "invalid size";
            ::syslog::warn!("mremap(): {reason} (old_size={old_size}, new_size={new_size})");
            return Err(Error::new(ErrorCode::InvalidArgument, reason));
        },
    };

    // Write back first the changes of the pages of shared mappings of files that shrinking unmaps,
    // and keep signals blocked until they are unmapped.
    let _signal_mask: Option<SignalMaskGuard> = match new_size < old_size {
        true => write_back_before_unmap(
            VirtualAddress::from_raw_value(base.into_raw_value().saturating_add(new_size)),
            VirtualAddress::from_raw_value(base.into_raw_value().saturating_add(old_size)),
        ),
        false => None,
    };

    // Check if every page of the range is mapped, after splitting the segments that lie partly in
    // it, which changes no page. A range that overflows saturates, so it is not mapped.
    let mut segments: LockedSegments = lock_segments()?;
    let end: VirtualAddress =
        VirtualAddress::from_raw_value(base.into_raw_value().saturating_add(old_size));
    split_range(&mut segments, base, end)?;
    if segments
        .range(base..end)
        .map(|(_, segment)| segment.capacity())
        .sum::<usize>()
        != old_size
    {
        let reason: &str = "memory range is not mapped";
        ::syslog::warn!("mremap(): {reason} (base={base:?}, old_size={old_size})");
        return Err(Error::new(ErrorCode::BadAddress, reason));
    }

    if new_size == old_size {
        return Ok(base);
    }

    // Shrink the range in place, unmapping its pages past the new size once the lock is released.
    if new_size < old_size {
        let new_end: VirtualAddress =
            VirtualAddress::from_raw_value(base.into_raw_value() + new_size);
        let (removed, files): (Vec<MemorySegment>, Vec<FileMapping>) =
            remove_pages(&mut segments, new_end, end)?;
        unlock_and_discard(segments, removed, files);
        return Ok(base);
    }

    // The pages past the end of a shared mapping of a file would not hold the bytes of the file.
    if overlapping(&segments.segments.files, base, end)
        .next()
        .is_some()
    {
        let reason: &str = "shared mapping of a file cannot grow";
        ::syslog::warn!("mremap(): {reason} (base={base:?}, old_size={old_size})");
        return Err(Error::new(ErrorCode::InvalidArgument, reason));
    }

    // The pages that a shared range would gain, or the copies of its pages, would not be shared.
    if segments
        .range(base..end)
        .any(|(_, segment)| segment.is_shared())
    {
        let reason: &str = "shared memory range cannot grow";
        ::syslog::warn!("mremap(): {reason} (base={base:?}, old_size={old_size})");
        return Err(Error::new(ErrorCode::InvalidArgument, reason));
    }

    if grow_in_place(&mut segments, end, new_size - old_size)? {
        return Ok(base);
    }

    if !may_move {
        let reason: &str = "memory range cannot grow in place";
        ::syslog::warn!("mremap(): {reason} (base={base:?}, old_size={old_size})");
        return Err(Error::new(ErrorCode::OutOfMemory, reason));
    }

    relocate(segments, base, end, new_size)
}

///
/// # Description
///
/// Grows a range of memory in place, if the pages right past its end are free, by mapping them
/// zeroed and with the protection of the last page of the range. Returns whether the range grew.
///
fn grow_in_place(
    segments: &mut LockedSegments,
    end: VirtualAddress,
    size: usize,
) -> Result<bool, Error> {
    let Some((_, last)) = segments.range_mut(..end).next_back() else {
        return Ok(false);
    };

    // Claim the pages from the virtual address allocator first, so that no other mapping can.
    match vaddr::reserve_at(end, size) {
        Ok(()) => {},
        Err(error) if error.code == ErrorCode::OutOfMemory => return Ok(false),
        Err(error) => return Err(error),
    }

    // Grow the segment that holds the last page of the range, rather than adding a segment, so that
    // growing a range over and over does not split it into ever more segments.
    match last.grow(size) {
        Ok(()) => Ok(true),
        Err(error) => {
            // Nothing is mapped, because the kernel rolls back a mapping that fails part-way.
            if let Err(_error) = vaddr::release(end, size) {
                ::syslog::warn!("grow_in_place(): failed to release range (error={_error:?})");
            }

            // Pages that something else mapped there keep the range from growing in place.
            if error.code == ErrorCode::ResourceBusy {
                Ok(false)
            } else {
                Err(error)
            }
        },
    }
}

///
/// # Description
///
/// Moves a range of memory, which is made of whole segments, to a new and larger range, and
/// returns the base address of the new range. Each segment is copied to the same offset in the new
/// range, with its protection, and the pages past the end of the range are zeroed, with the
/// protection of its last page. The old pages are unmapped once the lock is released. On failure,
/// the range is left unchanged.
///
fn relocate(
    mut segments: LockedSegments,
    base: VirtualAddress,
    end: VirtualAddress,
    new_size: usize,
) -> Result<VirtualAddress, Error> {
    // Remove the range from the map last, because it is the only step that cannot be undone.
    let new_base: VirtualAddress = vaddr::reserve(new_size)?;
    let mut pieces: Vec<MemorySegment> = Vec::new();
    let removed: Vec<MemorySegment> =
        match copy_range(&segments, base, end, new_base, new_size, &mut pieces)
            .and_then(|()| remove_range(&mut segments, base, end))
        {
            Ok(removed) => removed,
            Err(error) => {
                ::syslog::warn!(
                    "relocate(): failed to move range (base={base:?}, error={error:?})"
                );
                // The pieces cover the start of the new range, and the rest of it is not mapped,
                // so it is released at once.
                let mapped: usize = pieces.iter().map(MemorySegment::capacity).sum();
                if mapped < new_size {
                    let rest: VirtualAddress =
                        VirtualAddress::from_raw_value(new_base.into_raw_value() + mapped);
                    if let Err(_error) = vaddr::release(rest, new_size - mapped) {
                        ::syslog::warn!(
                            "relocate(): failed to release range (base={rest:?}, error={_error:?})"
                        );
                    }
                }
                unlock_and_discard(segments, pieces, Vec::new());
                return Err(error);
            },
        };

    for piece in pieces {
        segments.insert(piece.base(), piece);
    }

    // Release the lock before unmapping the old pages.
    unlock_and_discard(segments, removed, Vec::new());

    Ok(new_base)
}

///
/// # Description
///
/// Copies each segment of a range, which is made of whole segments, into a piece of a new range at
/// the same offset, which then gets the protection of the segment. The last piece also covers the
/// pages past the end of the range, which stay zeroed. The pieces that are mapped are pushed to
/// `pieces`, even on failure, so that the caller unmaps them.
///
fn copy_range(
    segments: &LockedSegments,
    base: VirtualAddress,
    end: VirtualAddress,
    new_base: VirtualAddress,
    new_size: usize,
    pieces: &mut Vec<MemorySegment>,
) -> Result<(), Error> {
    // Reserve room for the pieces, so that pushing them does not allocate.
    if pieces
        .try_reserve_exact(segments.range(base..end).count())
        .is_err()
    {
        let reason: &str = "cannot allocate segments";
        ::syslog::warn!("copy_range(): {reason} (base={base:?}, end={end:?})");
        return Err(Error::new(ErrorCode::OutOfMemory, reason));
    }

    for (segment_base, segment) in segments.range(base..end) {
        let offset: usize = segment_base.into_raw_value() - base.into_raw_value();
        let segment_end: usize = segment_base.into_raw_value() + segment.capacity();
        let size: usize = if segment_end == end.into_raw_value() {
            new_size - offset
        } else {
            segment.capacity()
        };

        let mut piece: MemorySegment = MemorySegment::new(
            VirtualAddress::from_raw_value(new_base.into_raw_value() + offset),
            size,
            AccessPermission::RDWR,
        )?;
        let copied: Result<(), Error> = segment.copy_to(&mut piece);
        pieces.push(piece);
        copied?;
    }

    Ok(())
}
