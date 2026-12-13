// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

#![allow(clippy::expect_used)]

use super::*;
use crate::mm::phys::test::hold_frames_below_run;

/// Number of pages that the tests map.
const COUNT: usize = 8;

/// Number of frames of a kernel stack.
const KSTACK_FRAMES: usize = config::kernel::KSTACK_SIZE / mem::PAGE_SIZE;

/// Creates an empty user address space.
fn new_vmem(root: &Vmem) -> Vmem {
    // SAFETY: the memory manager is initialized and these tests run sequentially.
    let pgdir_page: KernelPage = unsafe { VirtMemoryManager::get_mut() }
        .alloc_kpage(true)
        .expect("failed to allocate test page directory");
    Vmem::clone(root, pgdir_page).expect("failed to clone root address space")
}

/// Returns the virtual address of the `index`-th page that the tests map.
fn test_page(index: usize) -> PageAligned<VirtualAddress> {
    PageAligned::from_raw_value(config::memory_layout::USER_BASE_RAW + index * mem::PAGE_SIZE)
        .expect("invalid test user address")
}

/// Returns the addresses of the frames that back the pages that the tests map.
fn mapped_frames(vmem: &Vmem) -> [usize; COUNT] {
    ::core::array::from_fn(|index| {
        vmem.try_find_user_pte(test_page(index))
            .expect("failed to find test PTE")
            .expect("test page is not mapped")
            .frame_address()
    })
}

/// Checks whether consecutive pages are backed by consecutive frames.
fn is_contiguous(frames: &[usize]) -> bool {
    frames
        .windows(2)
        .all(|pair| pair[1] == pair[0] + mem::FRAME_SIZE)
}

/// Maps pages backed by a run of contiguous frames, checks that the run is cleared, and that a range
/// that overlaps a mapped page is rejected.
fn test_alloc_upages_contiguous(root: &Vmem) -> bool {
    // SAFETY: the memory manager is initialized and these tests run sequentially.
    let mm: &mut VirtMemoryManager = unsafe { VirtMemoryManager::get_mut() };
    let mut vmem: Vmem = new_vmem(root);
    let _held: Vec<UserFrameRange> = hold_frames_below_run(COUNT).expect("failed to hold frames");

    // Dirty the frames of a run and free them, so that the run mapped next reuses them.
    mm.alloc_upages_contiguous(&mut vmem, test_page(0), AccessPermission::RDWR, false, COUNT)
        .expect("failed to map test pages");
    for frame in mapped_frames(&vmem) {
        crate::mm::virt::memset(frame as *mut u8, 0xa5, mem::PAGE_SIZE)
            .expect("failed to dirty test frame");
    }
    vmem.clear_user_space()
        .expect("failed to reclaim test user mappings");

    mm.alloc_upages_contiguous(&mut vmem, test_page(0), AccessPermission::RDWR, true, COUNT)
        .expect("failed to map test pages");
    assert!(is_contiguous(&mapped_frames(&vmem)), "pages are not backed by contiguous frames");
    let mut bytes: [u8; mem::PAGE_SIZE] = [0xff; mem::PAGE_SIZE];
    for index in 0..COUNT {
        vmem.copy_from_user_unaligned(
            VirtualAddress::new(bytes.as_mut_ptr() as usize),
            test_page(index).into_inner(),
            mem::PAGE_SIZE,
        )
        .expect("failed to read test page");
        assert!(bytes.iter().all(|byte| *byte == 0), "page {index} was not cleared");
    }

    // The last mapped page makes the range busy, so the page after it must not be mapped.
    let error: Error = mm
        .alloc_upages_contiguous(&mut vmem, test_page(COUNT - 1), AccessPermission::RDWR, true, 2)
        .expect_err("mapping over a mapped page must fail");
    assert_eq!(error.code, ErrorCode::ResourceBusy, "unexpected mapping error");
    assert!(
        vmem.try_find_user_pte(test_page(COUNT))
            .expect("failed to find test PTE")
            .is_none(),
        "failed mapping mapped a page"
    );

    vmem.clear_user_space()
        .expect("failed to reclaim test user mappings");
    info!("passed: test_alloc_upages_contiguous");
    true
}

/// Maps pages while the lowest free frame is followed by an allocated one, and checks that the first
/// page reuses it, as frames allocated one by one would, instead of skipping it for a run elsewhere.
fn test_alloc_upages_contiguous_reuses_lowest_frame(root: &Vmem) -> bool {
    // SAFETY: the memory manager is initialized and these tests run sequentially.
    let mm: &mut VirtMemoryManager = unsafe { VirtMemoryManager::get_mut() };
    let mut vmem: Vmem = new_vmem(root);

    // Of the free frames from the lowest one on, free the first and keep the second.
    let _held: Vec<UserFrameRange> =
        hold_frames_below_run(COUNT + 2).expect("failed to hold frames");
    // SAFETY: the physical memory manager is initialized and access is exclusive.
    let pmm: &mut PhysMemoryManager = unsafe { PhysMemoryManager::get_mut() };
    let lowest: UserFrame = pmm
        .alloc_user_frame()
        .expect("failed to allocate test frame");
    let next: UserFrame = pmm
        .alloc_user_frame()
        .expect("failed to allocate test frame");
    let hole: usize = lowest.address().into_raw_value();
    drop(lowest);

    mm.alloc_upages_contiguous(&mut vmem, test_page(0), AccessPermission::RDWR, true, COUNT)
        .expect("failed to map test pages");
    let frames: [usize; COUNT] = mapped_frames(&vmem);
    vmem.clear_user_space()
        .expect("failed to reclaim test user mappings");
    drop(next);

    // The page table takes the frame after the kept one, and the other pages the run after it.
    assert_eq!(frames[0], hole, "first page skipped the lowest free frame");
    assert!(is_contiguous(&frames[1..]), "other pages are not backed by a run");
    info!("passed: test_alloc_upages_contiguous_reuses_lowest_frame");
    true
}

/// Allocates the frames of a kernel stack over dirtied frames, and checks that they are contiguous
/// and cleared.
fn test_alloc_kpages_clears_frames() -> bool {
    // SAFETY: the memory manager is initialized and these tests run sequentially.
    let mm: &mut VirtMemoryManager = unsafe { VirtMemoryManager::get_mut() };
    let mut kframes: Vec<KernelFrame> = Vec::with_capacity(KSTACK_FRAMES);

    // Dirty frames and free them, so that the frames allocated next reuse them.
    mm.alloc_kpages(false, KSTACK_FRAMES, &mut kframes)
        .expect("failed to allocate test frames");
    let dirtied: usize = kframes[0].base().into_raw_value();
    for kframe in kframes.iter_mut() {
        kframe.fill(0xa5);
    }
    kframes.clear();

    mm.alloc_kpages(true, KSTACK_FRAMES, &mut kframes)
        .expect("failed to allocate test frames");
    let frames: Vec<usize> = kframes
        .iter()
        .map(|kframe| kframe.base().into_raw_value())
        .collect();
    assert_eq!(frames[0], dirtied, "frames do not reuse the dirtied ones");
    assert!(is_contiguous(&frames), "frames are not contiguous");
    for (index, kframe) in kframes.iter().enumerate() {
        assert!(kframe.iter().all(|byte| *byte == 0), "frame {index} was not cleared");
    }

    info!("passed: test_alloc_kpages_clears_frames");
    true
}

/// Runs the virtual memory manager tests.
pub fn test(root: &Vmem) -> bool {
    let mut passed: bool = true;
    passed &= test_alloc_upages_contiguous(root);
    passed &= test_alloc_upages_contiguous_reuses_lowest_frame(root);
    passed &= test_alloc_kpages_clears_frames();
    passed
}
