// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use super::{
    RangeAllocator,
    RangeAllocatorError,
};

//==================================================================================================
// Constants
//==================================================================================================

/// Lowest address of the space managed in tests.
const START: usize = 0x6000_0000;

/// Size of the ranges allocated in tests.
const UNIT: usize = 0x1000;

/// Size of the space managed in tests.
const SPACE: usize = 64 * UNIT;

//==================================================================================================
// Helpers
//==================================================================================================

/// Creates an allocator that manages `SPACE` bytes from `START`.
fn allocator<const N: usize>() -> RangeAllocator<N> {
    RangeAllocator::new(START, START + SPACE)
}

/// Allocates a range that must fit.
fn allocate<const N: usize>(ranges: &mut RangeAllocator<N>, size: usize) -> usize {
    ranges
        .allocate(size)
        .expect("allocating a range that fits should succeed")
}

/// Releases a range that must be allocated.
fn release<const N: usize>(ranges: &mut RangeAllocator<N>, base: usize, size: usize) {
    ranges
        .release(base, size)
        .expect("releasing an allocated range should succeed");
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[test]
fn allocate_carves_consecutive_ranges() {
    let mut ranges: RangeAllocator<4> = allocator();
    assert_eq!(ranges.allocate(UNIT), Ok(START));
    assert_eq!(ranges.allocate(2 * UNIT), Ok(START + UNIT));
    assert_eq!(ranges.high_water_mark(), START + 3 * UNIT);
    assert_eq!(ranges.free_ranges(), 0);
}

#[test]
fn allocate_rejects_empty_range() {
    let mut ranges: RangeAllocator<4> = allocator();
    assert_eq!(ranges.allocate(0), Err(RangeAllocatorError::ZeroSize));
    assert_eq!(ranges.high_water_mark(), START);
}

#[test]
fn allocate_fails_when_space_is_exhausted() {
    let mut ranges: RangeAllocator<4> = allocator();
    assert_eq!(ranges.allocate(SPACE - UNIT), Ok(START));
    assert_eq!(ranges.allocate(2 * UNIT), Err(RangeAllocatorError::Exhausted));
    assert_eq!(ranges.allocate(UNIT), Ok(START + SPACE - UNIT));
    assert_eq!(ranges.allocate(UNIT), Err(RangeAllocatorError::Exhausted));
}

#[test]
fn allocate_does_not_overflow() {
    let mut ranges: RangeAllocator<4> = RangeAllocator::new(usize::MAX - UNIT, usize::MAX);
    assert_eq!(ranges.allocate(2 * UNIT), Err(RangeAllocatorError::Exhausted));
    assert_eq!(ranges.allocate(usize::MAX), Err(RangeAllocatorError::Exhausted));
    assert_eq!(ranges.allocate(UNIT), Ok(usize::MAX - UNIT));
}

#[test]
fn new_with_inverted_bounds_manages_no_space() {
    let mut ranges: RangeAllocator<4> = RangeAllocator::new(START + UNIT, START);
    assert_eq!(ranges.allocate(1), Err(RangeAllocatorError::Exhausted));
}

#[test]
fn release_at_high_water_mark_lowers_it() {
    let mut ranges: RangeAllocator<4> = allocator();
    let first: usize = allocate(&mut ranges, UNIT);
    let second: usize = allocate(&mut ranges, UNIT);

    release(&mut ranges, second, UNIT);
    assert_eq!(ranges.high_water_mark(), second);
    assert_eq!(ranges.free_ranges(), 0);

    release(&mut ranges, first, UNIT);
    assert_eq!(ranges.high_water_mark(), START);
    assert_eq!(ranges.free_ranges(), 0);
}

#[test]
fn released_range_is_reused() {
    let mut ranges: RangeAllocator<4> = allocator();
    let first: usize = allocate(&mut ranges, UNIT);
    let _second: usize = allocate(&mut ranges, UNIT);

    release(&mut ranges, first, UNIT);
    assert_eq!(ranges.free_ranges(), 1);

    assert_eq!(ranges.allocate(UNIT), Ok(first));
    assert_eq!(ranges.free_ranges(), 0);
    assert_eq!(ranges.high_water_mark(), START + 2 * UNIT);
}

#[test]
fn release_coalesces_neighbors() {
    let mut ranges: RangeAllocator<4> = allocator();
    let first: usize = allocate(&mut ranges, UNIT);
    let second: usize = allocate(&mut ranges, UNIT);
    let third: usize = allocate(&mut ranges, UNIT);
    let _fourth: usize = allocate(&mut ranges, UNIT);

    release(&mut ranges, first, UNIT);
    release(&mut ranges, third, UNIT);
    assert_eq!(ranges.free_ranges(), 2);

    // The range in the middle merges both of its neighbors into a single free range.
    release(&mut ranges, second, UNIT);
    assert_eq!(ranges.free_ranges(), 1);
    assert_eq!(ranges.allocate(3 * UNIT), Ok(first));
    assert_eq!(ranges.free_ranges(), 0);
}

#[test]
fn release_coalesces_with_high_water_mark() {
    let mut ranges: RangeAllocator<4> = allocator();
    let first: usize = allocate(&mut ranges, UNIT);
    let second: usize = allocate(&mut ranges, UNIT);
    let third: usize = allocate(&mut ranges, UNIT);

    release(&mut ranges, second, UNIT);
    assert_eq!(ranges.free_ranges(), 1);

    // The top range takes the free range right below it back to the never-allocated space.
    release(&mut ranges, third, UNIT);
    assert_eq!(ranges.free_ranges(), 0);
    assert_eq!(ranges.high_water_mark(), first + UNIT);
}

#[test]
fn release_accepts_part_of_a_range() {
    let mut ranges: RangeAllocator<4> = allocator();
    let first: usize = allocate(&mut ranges, 4 * UNIT);
    let _second: usize = allocate(&mut ranges, UNIT);

    release(&mut ranges, first + UNIT, 2 * UNIT);
    assert_eq!(ranges.free_ranges(), 1);
    assert_eq!(ranges.allocate(2 * UNIT), Ok(first + UNIT));
}

#[test]
fn allocate_prefers_smallest_fitting_range() {
    let mut ranges: RangeAllocator<4> = allocator();
    let large: usize = allocate(&mut ranges, 3 * UNIT);
    let _first: usize = allocate(&mut ranges, UNIT);
    let small: usize = allocate(&mut ranges, UNIT);
    let _second: usize = allocate(&mut ranges, UNIT);

    release(&mut ranges, large, 3 * UNIT);
    release(&mut ranges, small, UNIT);

    // The small range fits exactly, so the large one stays whole.
    assert_eq!(ranges.allocate(UNIT), Ok(small));
    assert_eq!(ranges.free_ranges(), 1);

    // Only the large range fits, so it is split from its lowest address.
    assert_eq!(ranges.allocate(2 * UNIT), Ok(large));
    assert_eq!(ranges.allocate(UNIT), Ok(large + 2 * UNIT));
    assert_eq!(ranges.free_ranges(), 0);
}

#[test]
fn allocate_skips_free_ranges_that_are_too_small() {
    let mut ranges: RangeAllocator<4> = allocator();
    let small: usize = allocate(&mut ranges, UNIT);
    let _first: usize = allocate(&mut ranges, UNIT);

    release(&mut ranges, small, UNIT);
    assert_eq!(ranges.allocate(2 * UNIT), Ok(START + 2 * UNIT));
    assert_eq!(ranges.free_ranges(), 1);
}

#[test]
fn release_rejects_unallocated_ranges() {
    let mut ranges: RangeAllocator<4> = allocator();
    let first: usize = allocate(&mut ranges, 2 * UNIT);
    let second: usize = allocate(&mut ranges, UNIT);
    release(&mut ranges, first, UNIT);

    let rejected: [(usize, usize); 6] = [
        // Above the high-water mark.
        (second + UNIT, UNIT),
        // Across the high-water mark.
        (second, 2 * UNIT),
        // Below the managed space.
        (START - UNIT, UNIT),
        // Past the end of the address space.
        (usize::MAX, 2),
        // Released twice.
        (first, UNIT),
        // Partly free.
        (first, 2 * UNIT),
    ];
    for (base, size) in rejected {
        assert_eq!(
            ranges.release(base, size),
            Err(RangeAllocatorError::NotAllocated),
            "releasing {size:#x} bytes at {base:#x} should fail"
        );
    }
    assert_eq!(ranges.release(second, 0), Err(RangeAllocatorError::ZeroSize));

    // Failed releases leave the allocator unchanged.
    assert_eq!(ranges.free_ranges(), 1);
    assert_eq!(ranges.high_water_mark(), second + UNIT);
    assert_eq!(ranges.allocate(UNIT), Ok(first));
}

#[test]
fn release_reports_full_free_list() {
    let mut ranges: RangeAllocator<1> = allocator();
    let first: usize = allocate(&mut ranges, UNIT);
    let second: usize = allocate(&mut ranges, UNIT);
    let third: usize = allocate(&mut ranges, UNIT);
    let _fourth: usize = allocate(&mut ranges, UNIT);

    release(&mut ranges, first, UNIT);
    assert_eq!(ranges.release(third, UNIT), Err(RangeAllocatorError::FreeListFull));
    assert_eq!(ranges.free_ranges(), 1);

    // A range that merges with a free range needs no new entry.
    release(&mut ranges, second, UNIT);
    assert_eq!(ranges.free_ranges(), 1);
    assert_eq!(ranges.allocate(2 * UNIT), Ok(first));
}

#[test]
fn churn_keeps_high_water_mark_bounded() {
    const LIVE: usize = 3;
    const SIZE: usize = 4 * UNIT;
    let mut ranges: RangeAllocator<4> = allocator();
    let mut live: [usize; LIVE] = [0; LIVE];
    for base in live.iter_mut() {
        *base = allocate(&mut ranges, SIZE);
    }

    // Replace the oldest range over and over, as threads that come and go do with their stacks.
    for round in 0..(4 * SPACE / SIZE) {
        let oldest: usize = round % LIVE;
        release(&mut ranges, live[oldest], SIZE);
        live[oldest] = allocate(&mut ranges, SIZE);
        assert!(ranges.high_water_mark() <= START + LIVE * SIZE, "round {round}");
    }

    for base in live {
        release(&mut ranges, base, SIZE);
    }
    assert_eq!(ranges.high_water_mark(), START);
    assert_eq!(ranges.free_ranges(), 0);
}

#[test]
fn allocate_at_carves_never_allocated_space() {
    let mut ranges: RangeAllocator<4> = allocator();
    let first: usize = allocate(&mut ranges, UNIT);

    // A range at the high-water mark raises it.
    assert_eq!(ranges.allocate_at(first + UNIT, 2 * UNIT), Ok(()));
    assert_eq!(ranges.high_water_mark(), START + 3 * UNIT);
    assert_eq!(ranges.free_ranges(), 0);
    assert_eq!(ranges.allocate(UNIT), Ok(START + 3 * UNIT));
}

#[test]
fn allocate_at_carves_free_ranges() {
    let mut ranges: RangeAllocator<4> = allocator();
    let free: usize = allocate(&mut ranges, 8 * UNIT);
    let _top: usize = allocate(&mut ranges, UNIT);
    release(&mut ranges, free, 8 * UNIT);

    // A range in the middle of a free range splits it in two.
    assert_eq!(ranges.allocate_at(free + 2 * UNIT, 2 * UNIT), Ok(()));
    assert_eq!(ranges.free_ranges(), 2);

    // A range at the start or at the end of a free range shrinks it.
    assert_eq!(ranges.allocate_at(free, UNIT), Ok(()));
    assert_eq!(ranges.allocate_at(free + 7 * UNIT, UNIT), Ok(()));
    assert_eq!(ranges.free_ranges(), 2);

    // A range that covers a whole free range removes it.
    assert_eq!(ranges.allocate_at(free + UNIT, UNIT), Ok(()));
    assert_eq!(ranges.free_ranges(), 1);

    assert_eq!(ranges.allocate(3 * UNIT), Ok(free + 4 * UNIT));
    assert_eq!(ranges.free_ranges(), 0);
    assert_eq!(ranges.high_water_mark(), START + 9 * UNIT);
}

#[test]
fn allocate_at_rejects_unavailable_ranges() {
    let mut ranges: RangeAllocator<4> = allocator();
    let first: usize = allocate(&mut ranges, 2 * UNIT);
    let second: usize = allocate(&mut ranges, UNIT);
    release(&mut ranges, first, UNIT);

    // Allocated, partly free, across the high-water mark, above it, below the managed space, past
    // its end, and past the end of the address space.
    let rejected: [(usize, usize); 7] = [
        (second, UNIT),
        (first, 2 * UNIT),
        (second, 2 * UNIT),
        (second + 2 * UNIT, UNIT),
        (START - UNIT, UNIT),
        (START + SPACE - UNIT, 2 * UNIT),
        (usize::MAX, 2),
    ];
    for (base, size) in rejected {
        assert_eq!(
            ranges.allocate_at(base, size),
            Err(RangeAllocatorError::Exhausted),
            "allocating {size:#x} bytes at {base:#x} should fail"
        );
    }
    assert_eq!(ranges.allocate_at(first, 0), Err(RangeAllocatorError::ZeroSize));

    // Failed allocations leave the allocator unchanged.
    assert_eq!(ranges.free_ranges(), 1);
    assert_eq!(ranges.high_water_mark(), second + UNIT);
    assert_eq!(ranges.allocate(UNIT), Ok(first));
}

#[test]
fn allocate_at_reports_full_free_list() {
    let mut ranges: RangeAllocator<1> = allocator();
    let free: usize = allocate(&mut ranges, 3 * UNIT);
    let _top: usize = allocate(&mut ranges, UNIT);
    release(&mut ranges, free, 3 * UNIT);

    // Splitting a free range needs a new entry in the free list.
    assert_eq!(ranges.allocate_at(free + UNIT, UNIT), Err(RangeAllocatorError::FreeListFull));
    assert_eq!(ranges.free_ranges(), 1);

    // Shrinking a free range, or carving the never-allocated space, needs none.
    assert_eq!(ranges.allocate_at(free, UNIT), Ok(()));
    assert_eq!(ranges.allocate_at(START + 4 * UNIT, UNIT), Ok(()));
    assert_eq!(ranges.allocate(2 * UNIT), Ok(free + UNIT));
}
