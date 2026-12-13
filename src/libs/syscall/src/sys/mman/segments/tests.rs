// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::{
    remove_range,
    split_capacities,
    split_range,
    unmap_remaining_pages,
    Segment,
};
use ::alloc::collections::BTreeMap;
use ::arch::mem::PAGE_SIZE;
use ::std::{
    cell::RefCell,
    rc::Rc,
    vec::Vec,
};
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

/// Runs of pages, as `(first page, number of pages)` pairs.
type Layout = &'static [(usize, usize)];

/// Runs of pages that dropped test segments released.
type Ledger = Rc<RefCell<Vec<(usize, usize)>>>;

/// Segment that records the pages it releases when it is dropped.
struct TestSegment {
    base: VirtualAddress,
    capacity: usize,
    ledger: Ledger,
}

impl Segment for TestSegment {
    fn base(&self) -> VirtualAddress {
        self.base
    }

    fn capacity(&self) -> usize {
        self.capacity
    }

    fn split_off(&mut self, at: VirtualAddress) -> Result<Self, Error> {
        let (head, tail): (usize, usize) = split_capacities(self.base, self.capacity, at)?;
        self.capacity = head;
        Ok(TestSegment {
            base: at,
            capacity: tail,
            ledger: self.ledger.clone(),
        })
    }
}

impl Drop for TestSegment {
    fn drop(&mut self) {
        self.ledger.borrow_mut().push(run(self));
    }
}

/// Returns the address of a page.
fn page(number: usize) -> VirtualAddress {
    VirtualAddress::from_raw_value(number * PAGE_SIZE)
}

/// Returns the run of pages of a test segment.
fn run(segment: &TestSegment) -> (usize, usize) {
    (segment.base.into_raw_value() / PAGE_SIZE, segment.capacity / PAGE_SIZE)
}

/// Builds a map of test segments, one per run of pages.
fn map(ledger: &Ledger, layout: Layout) -> BTreeMap<VirtualAddress, TestSegment> {
    layout
        .iter()
        .map(|&(first, count)| {
            let segment: TestSegment = TestSegment {
                base: page(first),
                capacity: count * PAGE_SIZE,
                ledger: ledger.clone(),
            };
            (page(first), segment)
        })
        .collect()
}

/// Returns the runs of pages of a map of test segments, checking that each key is a base address.
fn layout(segments: &BTreeMap<VirtualAddress, TestSegment>) -> Vec<(usize, usize)> {
    segments
        .iter()
        .map(|(base, segment)| {
            assert_eq!(*base, segment.base, "segment is not keyed by its base address");
            run(segment)
        })
        .collect()
}

/// Returns the pages of runs of pages, in ascending order and with repetitions.
fn pages(runs: &[(usize, usize)]) -> Vec<usize> {
    let mut pages: Vec<usize> = runs
        .iter()
        .flat_map(|&(first, count)| first..first + count)
        .collect();
    pages.sort_unstable();
    pages
}

/// A segment splits only at a page-aligned address that lies strictly inside it.
#[test]
fn split_capacities_requires_page_inside_segment() {
    let capacity: usize = 3 * PAGE_SIZE;
    let middle: VirtualAddress = page(2);
    assert_eq!(
        split_capacities(page(1), capacity, middle).map_err(|e| e.code),
        Ok((PAGE_SIZE, 2 * PAGE_SIZE))
    );

    let unaligned: VirtualAddress = VirtualAddress::from_raw_value(2 * PAGE_SIZE + 1);
    for at in [page(0), page(1), page(4), page(5), unaligned] {
        let result: Result<(usize, usize), ErrorCode> =
            split_capacities(page(1), capacity, at).map_err(|e| e.code);
        assert_eq!(result, Err(ErrorCode::InvalidArgument), "split at {at:?}");
    }
}

/// Removing a range removes exactly its pages, splitting the segments that lie partly in it, and
/// releases each page exactly once.
#[test]
fn remove_range_removes_exactly_range() -> Result<(), Error> {
    // Initial runs, range of pages to remove, and expected remaining and removed runs.
    let cases: [(Layout, (usize, usize), Layout, Layout); 6] = [
        // Middle of a segment.
        (&[(1, 4)], (2, 4), &[(1, 1), (4, 1)], &[(2, 2)]),
        // Start of a segment.
        (&[(1, 4)], (1, 2), &[(2, 3)], &[(1, 1)]),
        // End of a segment.
        (&[(1, 4)], (4, 5), &[(1, 3)], &[(4, 1)]),
        // Whole segment.
        (&[(1, 4)], (1, 5), &[], &[(1, 4)]),
        // Several segments and a gap.
        (&[(1, 2), (3, 2), (7, 2)], (2, 8), &[(1, 1), (8, 1)], &[(2, 1), (3, 2), (7, 1)]),
        // Gap only.
        (&[(1, 1), (4, 1)], (2, 4), &[(1, 1), (4, 1)], &[]),
    ];

    for (initial, (start, end), remaining, removed) in cases {
        let ledger: Ledger = Ledger::default();
        let mut segments: BTreeMap<VirtualAddress, TestSegment> = map(&ledger, initial);

        let taken: Vec<TestSegment> = remove_range(&mut segments, page(start), page(end))?;
        let taken_runs: Vec<(usize, usize)> = taken.iter().map(run).collect();
        assert_eq!(layout(&segments), remaining, "remaining runs of {initial:?}");
        assert_eq!(taken_runs, removed, "removed runs of {initial:?}");
        assert!(ledger.borrow().is_empty(), "splitting released pages of {initial:?}");

        drop(taken);
        assert_eq!(pages(&ledger.borrow()), pages(removed), "released pages of {initial:?}");
        drop(segments);
        assert_eq!(pages(&ledger.borrow()), pages(initial), "pages of {initial:?}");
    }

    Ok(())
}

/// Splitting a range makes it of whole segments, without releasing any page.
#[test]
fn split_range_isolates_range() -> Result<(), Error> {
    let ledger: Ledger = Ledger::default();
    let mut segments: BTreeMap<VirtualAddress, TestSegment> = map(&ledger, &[(1, 2), (3, 4)]);

    split_range(&mut segments, page(2), page(5))?;
    assert_eq!(layout(&segments), [(1, 1), (2, 1), (3, 2), (5, 2)]);
    assert!(ledger.borrow().is_empty(), "splitting released pages");

    drop(segments);
    assert_eq!(pages(&ledger.borrow()), pages(&[(1, 6)]));

    Ok(())
}

/// An empty range is rejected, and the map is left unchanged.
#[test]
fn empty_range_is_rejected() {
    let ledger: Ledger = Ledger::default();
    let mut segments: BTreeMap<VirtualAddress, TestSegment> = map(&ledger, &[(1, 4)]);

    let split: Result<(), ErrorCode> =
        split_range(&mut segments, page(2), page(2)).map_err(|e| e.code);
    assert_eq!(split, Err(ErrorCode::InvalidArgument));
    let removed: Result<usize, ErrorCode> = remove_range(&mut segments, page(3), page(2))
        .map(|removed| removed.len())
        .map_err(|e| e.code);
    assert_eq!(removed, Err(ErrorCode::InvalidArgument));
    assert_eq!(layout(&segments), [(1, 4)]);
}

/// Runs `unmap_remaining_pages()` on a range of `count` pages, of which the pages `mapped` are
/// mapped, and which fails to unmap the page `failing`, if any. Returns whether no page is left
/// mapped, the pages that it asked to unmap, in order, and the pages that are still mapped.
fn unmap_remaining(
    count: usize,
    mapped: &[usize],
    failing: Option<usize>,
) -> (bool, Vec<usize>, Vec<usize>) {
    let mut mapped: Vec<usize> = mapped.to_vec();
    let mut calls: Vec<usize> = Vec::new();
    let unmapped: bool = unmap_remaining_pages(page(0), count * PAGE_SIZE, |address| {
        let number: usize = address.into_raw_value() / PAGE_SIZE;
        calls.push(number);
        if Some(number) == failing {
            return Err(Error::new(ErrorCode::BadAddress, "page cannot be unmapped"));
        }
        match mapped.iter().position(|&mapped_page| mapped_page == number) {
            Some(index) => {
                mapped.remove(index);
                Ok(())
            },
            None => Err(Error::new(ErrorCode::NoSuchEntry, "page is not mapped")),
        }
    });
    (unmapped, calls, mapped)
}

/// The pages that an unmapping from the lowest page up left mapped are unmapped from the highest one
/// down, until a page that is not mapped.
#[test]
fn unmap_remaining_pages_stops_at_unmapped_page() {
    let cases: [(&[usize], &[usize]); 3] = [
        // Unmapping stopped part-way.
        (&[2, 3], &[3, 2, 1]),
        // Unmapping did not start.
        (&[0, 1, 2, 3], &[3, 2, 1, 0]),
        // Unmapping completed.
        (&[], &[3]),
    ];

    for (mapped, unmapped_pages) in cases {
        let (unmapped, calls, remaining) = unmap_remaining(4, mapped, None);
        assert!(unmapped, "pages of {mapped:?} are reported as still mapped");
        assert_eq!(calls, unmapped_pages, "pages unmapped when {mapped:?} are mapped");
        assert!(remaining.is_empty(), "pages {remaining:?} of {mapped:?} are still mapped");
    }
}

/// A page that cannot be unmapped is reported, and the pages below it are unmapped still.
#[test]
fn unmap_remaining_pages_reports_page_that_stays_mapped() {
    let (unmapped, calls, remaining) = unmap_remaining(4, &[1, 2, 3], Some(2));
    assert!(!unmapped, "a page that stays mapped is not reported");
    assert_eq!(calls, [3, 2, 1, 0]);
    assert_eq!(remaining, [2]);
}
