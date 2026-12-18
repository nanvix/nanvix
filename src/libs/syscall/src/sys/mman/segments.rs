// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use ::alloc::{
    collections::BTreeMap,
    vec::Vec,
};
use ::arch::mem::{
    PAGE_ALIGNMENT,
    PAGE_SIZE,
};
use ::core::iter::Peekable;
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    mm::{
        Address,
        VirtualAddress,
    },
};

//==================================================================================================
// Traits
//==================================================================================================

///
/// # Description
///
/// A run of mapped pages that owns its pages. Maps of segments, keyed by base address, keep the
/// following invariants: segments do not overlap, and each mapped page is owned by exactly one
/// segment, which unmaps it when dropped.
///
pub(crate) trait Segment: Sized {
    /// Returns the base address of the segment.
    fn base(&self) -> VirtualAddress;

    /// Returns the size of the segment in bytes.
    fn capacity(&self) -> usize;

    ///
    /// # Description
    ///
    /// Splits the segment in two at `at`. The segment keeps its pages below `at`, and the ownership
    /// of its other pages moves to the returned segment. No page is remapped.
    ///
    /// # Parameters
    ///
    /// - `at`: Page-aligned address that lies strictly inside the segment.
    ///
    /// # Returns
    ///
    /// On success, the segment that owns the pages at and above `at` is returned. On failure, an
    /// error is returned instead, and the segment is left unchanged.
    ///
    fn split_off(&mut self, at: VirtualAddress) -> Result<Self, Error>;
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Computes the sizes of the two parts of a segment split at a given address.
///
/// # Parameters
///
/// - `base`: Base address of the segment.
/// - `capacity`: Size of the segment in bytes.
/// - `at`: Address at which to split the segment.
///
/// # Returns
///
/// On success, the sizes in bytes of the parts below and at or above `at` are returned. On failure,
/// an error is returned instead.
///
/// # Errors
///
/// - [`ErrorCode::InvalidArgument`]: `at` is not page-aligned, or it does not lie strictly inside
///   the segment, so that a part would be empty.
///
pub(crate) fn split_capacities(
    base: VirtualAddress,
    capacity: usize,
    at: VirtualAddress,
) -> Result<(usize, usize), Error> {
    if !at.is_aligned(PAGE_ALIGNMENT) {
        return Err(Error::new(ErrorCode::InvalidArgument, "split address is not page-aligned"));
    }

    match at.into_raw_value().checked_sub(base.into_raw_value()) {
        Some(head) if head != 0 && head < capacity => Ok((head, capacity - head)),
        _ => Err(Error::new(ErrorCode::InvalidArgument, "split address is outside of segment")),
    }
}

///
/// # Description
///
/// Splits the segments of a map that lie partly in a range, so that the range is made of whole
/// segments. Pages of the range that no segment owns are skipped.
///
/// # Parameters
///
/// - `segments`: Map of segments, keyed by base address.
/// - `start`: Page-aligned start address of the range.
/// - `end`: Page-aligned end address of the range (exclusive).
///
/// # Returns
///
/// On success, empty is returned. On failure, an error is returned instead, and the segments that
/// were already split stay split.
///
/// # Errors
///
/// - [`ErrorCode::InvalidArgument`]: The range is empty.
///
pub(crate) fn split_range<S: Segment>(
    segments: &mut BTreeMap<VirtualAddress, S>,
    start: VirtualAddress,
    end: VirtualAddress,
) -> Result<(), Error> {
    if start >= end {
        return Err(Error::new(ErrorCode::InvalidArgument, "empty range"));
    }

    split_at(segments, start)?;
    split_at(segments, end)
}

///
/// # Description
///
/// Removes the pages of a range from a map of segments. Segments that lie partly in the range are
/// split, and keep their pages outside of it in the map. Pages of the range that no segment owns are
/// skipped.
///
/// # Parameters
///
/// - `segments`: Map of segments, keyed by base address.
/// - `start`: Page-aligned start address of the range.
/// - `end`: Page-aligned end address of the range (exclusive).
///
/// # Returns
///
/// On success, the removed segments are returned in ascending address order, so that the caller
/// decides when to drop them (unmapping their pages). On failure, an error is returned instead, and
/// no page is removed.
///
/// # Errors
///
/// - [`ErrorCode::InvalidArgument`]: The range is empty.
/// - [`ErrorCode::OutOfMemory`]: There is not enough memory to return the removed segments.
///
pub(crate) fn remove_range<S: Segment>(
    segments: &mut BTreeMap<VirtualAddress, S>,
    start: VirtualAddress,
    end: VirtualAddress,
) -> Result<Vec<S>, Error> {
    split_range(segments, start, end)?;

    // Reserve room for the removed segments before removing any of them, so that failing to
    // allocate it leaves them in the map.
    let mut removed: Vec<S> = Vec::new();
    if removed
        .try_reserve_exact(segments.range(start..end).count())
        .is_err()
    {
        return Err(Error::new(ErrorCode::OutOfMemory, "cannot allocate removed segments"));
    }

    // Remove the segments of the range one at a time, which leaves the other segments in place.
    while let Some(base) = segments.range(start..end).next().map(|(base, _)| *base) {
        match segments.remove(&base) {
            Some(segment) => removed.push(segment),
            None => break,
        }
    }

    Ok(removed)
}

///
/// # Description
///
/// Unmaps the pages of a range that are still mapped, when those are its highest ones, because the
/// pages of the range were being unmapped from the lowest one up, as `MemorySegment::unmap()` does,
/// or were being mapped all at once, and the operation stopped part-way, for example because the
/// thread that ran it does not exist in the child of `fork()`. The pages are unmapped from the
/// highest one down, until a page that is not mapped.
///
/// # Parameters
///
/// - `base`: Page-aligned base address of the range.
/// - `size`: Size of the range in bytes, which is a multiple of the page size.
/// - `unmap_page`: Unmaps a page, and fails with [`ErrorCode::NoSuchEntry`] if it is not mapped.
///
/// # Returns
///
/// Whether no page of the range is mapped anymore. A page that cannot be unmapped for another
/// reason stays mapped, and the pages below it are unmapped still.
///
pub(crate) fn unmap_remaining_pages(
    base: VirtualAddress,
    size: usize,
    mut unmap_page: impl FnMut(VirtualAddress) -> Result<(), Error>,
) -> bool {
    let start: usize = base.into_raw_value();
    let mut unmapped: bool = true;
    for page in (start..start.saturating_add(size)).step_by(PAGE_SIZE).rev() {
        match unmap_page(VirtualAddress::from_raw_value(page)) {
            Ok(()) => {},
            Err(error) if error.code == ErrorCode::NoSuchEntry => break,
            Err(_) => unmapped = false,
        }
    }

    unmapped
}

///
/// # Description
///
/// Merges ranges that are adjacent, so that each run of adjacent ranges is handled at once.
///
/// # Parameters
///
/// - `ranges`: Base address and size of the ranges, in ascending address order, which do not
///   overlap.
///
/// # Returns
///
/// An iterator over the base address and size of the runs of adjacent ranges, in ascending address
/// order.
///
pub(crate) fn merge_adjacent<I: IntoIterator<Item = (VirtualAddress, usize)>>(
    ranges: I,
) -> impl Iterator<Item = (VirtualAddress, usize)> {
    let mut ranges: Peekable<I::IntoIter> = ranges.into_iter().peekable();
    ::core::iter::from_fn(move || {
        let (base, mut size): (VirtualAddress, usize) = ranges.next()?;
        while let Some((_, next_size)) = ranges.next_if(|(next, _)| {
            base.into_raw_value().checked_add(size) == Some(next.into_raw_value())
        }) {
            size += next_size;
        }
        Some((base, size))
    })
}

///
/// # Description
///
/// Splits a range into pieces that cover it, so that while each run of mapped pages of the range is
/// unmapped from its lowest page up, the pages of each piece that are still mapped are its highest
/// ones, as [`unmap_remaining_pages()`] requires. Each run ends a piece, which starts where the
/// previous piece ends, so that it also covers the pages right below the run that no run holds. The
/// pages above the last run, which no run holds, make the last piece.
///
/// # Parameters
///
/// - `pieces`: Vector to which the base address and size of each piece are pushed, in ascending
///   address order. It receives at most one more piece than there are runs.
/// - `base`: Page-aligned base address of the range.
/// - `size`: Size of the range in bytes, which is a multiple of the page size.
/// - `runs`: Base address and size of the runs of mapped pages of the range, in ascending address
///   order. The parts of a run that lie past the end of the range, or below the end of the previous
///   run, are skipped.
///
#[cfg(any(feature = "dlfcn", test))]
pub(crate) fn push_pieces(
    pieces: &mut Vec<(VirtualAddress, usize)>,
    base: VirtualAddress,
    size: usize,
    runs: impl IntoIterator<Item = (VirtualAddress, usize)>,
) {
    let end: usize = base.into_raw_value().saturating_add(size);
    let mut start: usize = base.into_raw_value();
    for (run_base, run_size) in runs {
        let run_end: usize = run_base.into_raw_value().saturating_add(run_size).min(end);
        if run_end > start {
            pieces.push((VirtualAddress::from_raw_value(start), run_end - start));
            start = run_end;
        }
    }
    if start < end {
        pieces.push((VirtualAddress::from_raw_value(start), end - start));
    }
}

///
/// # Description
///
/// Checks whether runs of mapped pages cover a range of addresses.
///
/// # Parameters
///
/// - `runs`: Base address and size of the runs, in ascending address order, which do not overlap.
/// - `start`: Start address of the range.
/// - `len`: Size of the range in bytes.
///
/// # Returns
///
/// Whether the range does not wrap around the address space, and each of its bytes lies in a run.
///
#[cfg(any(feature = "dlfcn", test))]
pub(crate) fn covers(
    runs: impl IntoIterator<Item = (VirtualAddress, usize)>,
    start: VirtualAddress,
    len: usize,
) -> bool {
    let Some(end) = start.into_raw_value().checked_add(len) else {
        return false;
    };
    // Lowest address of the range that the runs seen so far do not cover.
    let mut next: usize = start.into_raw_value();
    for (run_base, run_size) in runs {
        if next >= end {
            break;
        }
        // The runs that follow start even higher, so none of them covers `next` either.
        if run_base.into_raw_value() > next {
            return false;
        }
        next = next.max(run_base.into_raw_value().saturating_add(run_size));
    }
    next >= end
}

///
/// # Description
///
/// Splits the segment of a map that contains an address, if any, so that no segment crosses it.
///
/// # Parameters
///
/// - `segments`: Map of segments, keyed by base address.
/// - `at`: Page-aligned address.
///
/// # Returns
///
/// On success, empty is returned. On failure, an error is returned instead.
///
fn split_at<S: Segment>(
    segments: &mut BTreeMap<VirtualAddress, S>,
    at: VirtualAddress,
) -> Result<(), Error> {
    let tail: S = match segments.range_mut(..at).next_back() {
        Some((_, segment))
            if segment
                .base()
                .checked_add(segment.capacity())
                .is_some_and(|end| at < end) =>
        {
            segment.split_off(at)?
        },
        _ => return Ok(()),
    };

    // No segment starts at `at`, because segments do not overlap.
    let previous: Option<S> = segments.insert(at, tail);
    debug_assert!(previous.is_none(), "segments should not overlap");

    Ok(())
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(all(test, feature = "std"))]
mod tests;
