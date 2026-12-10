// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//!
//! # Range Allocator
//!
//! A `no_std` allocator that hands out disjoint ranges of a fixed address space. It only keeps the
//! books: it neither accesses the memory behind the ranges nor allocates memory itself, and callers
//! serialize concurrent accesses.
//!
//! New ranges are carved from the never-allocated space above a high-water mark. Released ranges are
//! kept in a bounded free list, sorted by address and coalesced with their neighbors, and the
//! smallest free range that fits a request is reused before any never-allocated space. A released
//! range that ends at the high-water mark lowers the mark instead, so that its space returns to the
//! never-allocated space. A range can also be allocated at a given address, if it lies in a free
//! range or starts at the high-water mark, for example to grow an allocated range in place.
//!

//==================================================================================================
// Configuration
//==================================================================================================

#![no_std]
#![deny(clippy::all)]

//==================================================================================================
// Modules
//==================================================================================================

#[cfg(test)]
mod tests;

//==================================================================================================
// Structures
//==================================================================================================

///
/// # Description
///
/// Error returned by [`RangeAllocator`] operations.
///
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RangeAllocatorError {
    /// The range is empty.
    ZeroSize,
    /// Neither a free range nor the never-allocated space can hold the range.
    Exhausted,
    /// Part of the range is not allocated: it lies outside of the allocated space or overlaps a
    /// free range.
    NotAllocated,
    /// The free list is full, so the released range cannot be recorded.
    FreeListFull,
}

///
/// # Description
///
/// A range of free addresses, from `base` (inclusive) to `end` (exclusive).
///
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FreeRange {
    /// Lowest address of the range.
    base: usize,
    /// Address right past the range.
    end: usize,
}

impl FreeRange {
    /// Placeholder for the unused entries of the free list.
    const UNUSED: Self = Self { base: 0, end: 0 };

    /// Returns the size of the range in bytes.
    fn size(&self) -> usize {
        self.end - self.base
    }
}

///
/// # Description
///
/// Allocator of disjoint ranges of the address space `[start, end)` that keeps track of up to `N`
/// free ranges.
///
pub struct RangeAllocator<const N: usize> {
    /// Lowest address of the managed space.
    start: usize,
    /// Address right past the managed space.
    end: usize,
    /// High-water mark: the space in `[next, end)` is not allocated, and is not in the free list.
    next: usize,
    /// Free ranges in `free[..len]`: sorted by address, pairwise non-adjacent, and below and
    /// non-adjacent to the high-water mark.
    free: [FreeRange; N],
    /// Number of free ranges.
    len: usize,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl<const N: usize> RangeAllocator<N> {
    ///
    /// # Description
    ///
    /// Creates an allocator that manages the address space `[start, end)`.
    ///
    /// # Parameters
    ///
    /// - `start`: Lowest address of the managed space.
    /// - `end`: Address right past the managed space. If it is lower than `start`, the allocator
    ///   manages no space.
    ///
    /// # Returns
    ///
    /// The new allocator, with none of its space allocated.
    ///
    pub const fn new(start: usize, end: usize) -> Self {
        Self {
            start,
            end: if end < start { start } else { end },
            next: start,
            free: [FreeRange::UNUSED; N],
            len: 0,
        }
    }

    ///
    /// # Description
    ///
    /// Returns the high-water mark of the allocator: every allocated range lies below it, and the
    /// space above it is not allocated.
    ///
    /// # Returns
    ///
    /// The high-water mark of the allocator.
    ///
    pub fn high_water_mark(&self) -> usize {
        self.next
    }

    ///
    /// # Description
    ///
    /// Returns the number of free ranges below the high-water mark.
    ///
    /// # Returns
    ///
    /// The number of free ranges below the high-water mark.
    ///
    pub fn free_ranges(&self) -> usize {
        self.len
    }

    ///
    /// # Description
    ///
    /// Allocates a range. The range starts at the lowest address of the smallest free range that
    /// can hold it, or at the high-water mark if no free range can hold it.
    ///
    /// # Parameters
    ///
    /// - `size`: Size of the range in bytes.
    ///
    /// # Returns
    ///
    /// On success, the lowest address of the range is returned. On failure, an error is returned
    /// instead.
    ///
    /// # Errors
    ///
    /// - [`RangeAllocatorError::ZeroSize`]: `size` is zero.
    /// - [`RangeAllocatorError::Exhausted`]: no free range nor the never-allocated space can hold
    ///   the range.
    ///
    pub fn allocate(&mut self, size: usize) -> Result<usize, RangeAllocatorError> {
        if size == 0 {
            return Err(RangeAllocatorError::ZeroSize);
        }

        // Reuse the smallest free range that fits, keeping larger free ranges for larger requests.
        let mut best: Option<usize> = None;
        for (index, range) in self.free[..self.len].iter().enumerate() {
            if range.size() >= size && best.is_none_or(|best| range.size() < self.free[best].size())
            {
                best = Some(index);
            }
        }
        if let Some(index) = best {
            let base: usize = self.free[index].base;
            // The sum does not overflow, because it does not exceed the end of the free range.
            self.free[index].base = base + size;
            if self.free[index].base == self.free[index].end {
                self.remove(index);
            }
            return Ok(base);
        }

        // Carve the range from the never-allocated space.
        match self.next.checked_add(size) {
            Some(next) if next <= self.end => {
                let base: usize = self.next;
                self.next = next;
                Ok(base)
            },
            _ => Err(RangeAllocatorError::Exhausted),
        }
    }

    ///
    /// # Description
    ///
    /// Allocates a given range, which must lie in a free range, or start at the high-water mark.
    ///
    /// # Parameters
    ///
    /// - `base`: Lowest address of the range.
    /// - `size`: Size of the range in bytes.
    ///
    /// # Returns
    ///
    /// On success, empty is returned. On failure, an error is returned instead, and the allocator
    /// is left unchanged.
    ///
    /// # Errors
    ///
    /// - [`RangeAllocatorError::ZeroSize`]: `size` is zero.
    /// - [`RangeAllocatorError::Exhausted`]: the range neither lies in a free range nor starts at
    ///   the high-water mark, or it lies outside of the managed space.
    /// - [`RangeAllocatorError::FreeListFull`]: the range splits a free range in two, and the free
    ///   list is full.
    ///
    pub fn allocate_at(&mut self, base: usize, size: usize) -> Result<(), RangeAllocatorError> {
        if size == 0 {
            return Err(RangeAllocatorError::ZeroSize);
        }
        let end: usize = match base.checked_add(size) {
            Some(end) if base >= self.start && end <= self.end => end,
            _ => return Err(RangeAllocatorError::Exhausted),
        };

        // Carve the range from the never-allocated space.
        if base == self.next {
            self.next = end;
            return Ok(());
        }

        // Carve the range from the free range that holds it, if any. Free ranges lie below the
        // high-water mark, and are not adjacent to each other, so no other range can be allocated.
        let index: usize = self.free[..self.len].partition_point(|range| range.base <= base);
        let range: FreeRange = match index.checked_sub(1).map(|index| self.free[index]) {
            Some(range) if range.end >= end => range,
            _ => return Err(RangeAllocatorError::Exhausted),
        };
        match (range.base == base, range.end == end) {
            (true, true) => self.remove(index - 1),
            (true, false) => self.free[index - 1].base = end,
            (false, true) => self.free[index - 1].end = base,
            (false, false) => {
                if self.len == N {
                    return Err(RangeAllocatorError::FreeListFull);
                }
                self.free[index - 1].end = base;
                self.insert(
                    index,
                    FreeRange {
                        base: end,
                        end: range.end,
                    },
                );
            },
        }

        Ok(())
    }

    ///
    /// # Description
    ///
    /// Releases a range, so that it can be allocated again. The range may span several allocated
    /// ranges, or part of one, but all of its addresses must be allocated.
    ///
    /// # Parameters
    ///
    /// - `base`: Lowest address of the range.
    /// - `size`: Size of the range in bytes.
    ///
    /// # Returns
    ///
    /// On success, empty is returned. On failure, an error is returned instead, and the allocator is
    /// left unchanged.
    ///
    /// # Errors
    ///
    /// - [`RangeAllocatorError::ZeroSize`]: `size` is zero.
    /// - [`RangeAllocatorError::NotAllocated`]: part of the range is not allocated.
    /// - [`RangeAllocatorError::FreeListFull`]: the range is neither adjacent to a free range nor to
    ///   the high-water mark, and the free list is full.
    ///
    pub fn release(&mut self, base: usize, size: usize) -> Result<(), RangeAllocatorError> {
        if size == 0 {
            return Err(RangeAllocatorError::ZeroSize);
        }
        let end: usize = match base.checked_add(size) {
            Some(end) if base >= self.start && end <= self.next => end,
            _ => return Err(RangeAllocatorError::NotAllocated),
        };

        // Find the position of the range in the free list, rejecting a range that overlaps the free
        // range right below or right above it.
        let index: usize = self.free[..self.len].partition_point(|range| range.base < base);
        let merges_below: bool = match index.checked_sub(1).map(|below| self.free[below]) {
            Some(below) if below.end > base => return Err(RangeAllocatorError::NotAllocated),
            Some(below) => below.end == base,
            None => false,
        };
        let merges_above: bool = match self.free[..self.len].get(index) {
            Some(above) if above.base < end => return Err(RangeAllocatorError::NotAllocated),
            Some(above) => above.base == end,
            None => false,
        };

        // Return a range that ends at the high-water mark to the never-allocated space, along with
        // the free range right below it. No free range lies above the range in this case.
        if end == self.next {
            self.next = base;
            if merges_below {
                self.next = self.free[index - 1].base;
                self.remove(index - 1);
            }
            return Ok(());
        }

        match (merges_below, merges_above) {
            (true, true) => {
                self.free[index - 1].end = self.free[index].end;
                self.remove(index);
            },
            (true, false) => self.free[index - 1].end = end,
            (false, true) => self.free[index].base = base,
            (false, false) => {
                if self.len == N {
                    return Err(RangeAllocatorError::FreeListFull);
                }
                self.insert(index, FreeRange { base, end });
            },
        }

        Ok(())
    }

    ///
    /// # Description
    ///
    /// Removes an entry from the free list.
    ///
    /// # Parameters
    ///
    /// - `index`: Index of the entry, which must be lower than the number of free ranges.
    ///
    fn remove(&mut self, index: usize) {
        self.free.copy_within(index + 1..self.len, index);
        self.len -= 1;
    }

    ///
    /// # Description
    ///
    /// Inserts an entry into the free list, which must not be full.
    ///
    /// # Parameters
    ///
    /// - `index`: Index of the entry, which must not exceed the number of free ranges.
    /// - `range`: Free range to insert.
    ///
    fn insert(&mut self, index: usize, range: FreeRange) {
        self.free.copy_within(index..self.len, index + 1);
        self.free[index] = range;
        self.len += 1;
    }
}
