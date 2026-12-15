// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

#![allow(clippy::expect_used)]

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    hal::mem::{
        AccessPermission,
        Address,
        FrameAddress,
        PageAligned,
        VirtualAddress,
    },
    mm::{
        phys::{
            test::free_frames,
            UserFrame,
        },
        virt::{
            VirtMemoryManager,
            Vmem,
        },
    },
};
use ::arch::{
    cpu::excp::ErrorCode as PageFaultErrorCode,
    mem::{
        self,
        paging::PageTableEntry,
    },
};
use ::core::mem::ManuallyDrop;
use ::sys::error::{
    Error,
    ErrorCode,
};

//==================================================================================================
// Constants
//==================================================================================================

/// Error code of a user-mode write to a present page.
const USER_WRITE_PROTECTION_FAULT: PageFaultErrorCode = PageFaultErrorCode::new(0b111);

/// Byte that a test page holds before the write that a test checks.
const INITIAL_BYTE: u8 = 0x5a;

/// Byte that a test writes to a page.
const WRITTEN_BYTE: u8 = 0xa5;

/// Number of bytes that the tests copy between shared pages, which span three pages.
const COPY_SIZE: usize = mem::PAGE_SIZE + 64;

/// Number of bytes of the buffer through which the tests fill and check test pages.
const BUFFER_SIZE: usize = 256;

//==================================================================================================
// Helpers
//==================================================================================================

/// Returns the virtual address of the `index`-th page that the tests map.
fn page(index: usize) -> PageAligned<VirtualAddress> {
    PageAligned::from_raw_value(
        ::config::memory_layout::USER_MMAP_BASE_RAW + index * mem::PAGE_SIZE,
    )
    .expect("invalid test user address")
}

/// Returns the page-table entry of a mapped test page.
fn pte(vmem: &Vmem, index: usize) -> PageTableEntry {
    vmem.try_find_user_pte(page(index))
        .expect("failed to find test PTE")
        .expect("test page is not mapped")
}

/// Returns the reference count of the frame of a mapped test page.
fn refcount(vmem: &Vmem, index: usize) -> u8 {
    let frame: FrameAddress =
        FrameAddress::from_frame_number(pte(vmem, index).frame_number()).expect("invalid frame");
    // Observe the reference of the page without releasing it.
    ManuallyDrop::new(UserFrame::new(frame))
        .refcount()
        .expect("failed to read test frame refcount")
}

/// Reads the first byte of a test page, as the kernel reads user memory.
fn read(vmem: &Vmem, index: usize) -> u8 {
    let mut byte: u8 = 0;
    vmem.copy_from_user_unaligned(
        VirtualAddress::new(::core::ptr::addr_of_mut!(byte) as usize),
        page(index).into_inner(),
        1,
    )
    .expect("failed to read test page");
    byte
}

/// Writes the first byte of a test page, as the kernel writes user memory.
fn write(vmem: &mut Vmem, index: usize, byte: u8) -> Result<(), Error> {
    vmem.copy_to_user_unaligned(
        page(index).into_inner(),
        VirtualAddress::new(::core::ptr::addr_of!(byte) as usize),
        1,
    )
}

/// Returns the byte that the test pattern holds at `offset`. The pattern repeats every 251 bytes,
/// a prime, so that it differs from its copies a few bytes or a page away.
fn pattern(offset: usize) -> u8 {
    (offset % 251) as u8
}

/// Fills `size` bytes of user memory at `start` with the test pattern, as the kernel writes user
/// memory.
fn fill_pattern(vmem: &mut Vmem, start: usize, size: usize) {
    let mut bytes: [u8; BUFFER_SIZE] = [0; BUFFER_SIZE];
    for done in (0..size).step_by(BUFFER_SIZE) {
        let count: usize = (size - done).min(BUFFER_SIZE);
        for (index, byte) in bytes.iter_mut().take(count).enumerate() {
            *byte = pattern(done + index);
        }
        vmem.copy_to_user_unaligned(
            VirtualAddress::new(start + done),
            VirtualAddress::new(bytes.as_ptr() as usize),
            count,
        )
        .expect("failed to fill test pages");
    }
}

/// Asserts that `size` bytes of user memory at `start` hold the test pattern from offset `from` on.
fn assert_pattern(vmem: &Vmem, start: usize, size: usize, from: usize) {
    let mut bytes: [u8; BUFFER_SIZE] = [0; BUFFER_SIZE];
    for done in (0..size).step_by(BUFFER_SIZE) {
        let count: usize = (size - done).min(BUFFER_SIZE);
        vmem.copy_from_user_unaligned(
            VirtualAddress::new(bytes.as_mut_ptr() as usize),
            VirtualAddress::new(start + done),
            count,
        )
        .expect("failed to read test pages");
        for (index, byte) in bytes.iter().take(count).enumerate() {
            let expected: u8 = pattern(from + done + index);
            assert_eq!(*byte, expected, "copy holds a wrong byte at offset {}", done + index);
        }
    }
}

/// Asserts that a test page is shared and not copy-on-write, that it is writable or not, and that
/// it maps `frame`, also in the hardware page table on x86_64.
fn assert_shared(vmem: &Vmem, index: usize, writable: bool, frame: usize) {
    let pte: PageTableEntry = pte(vmem, index);
    assert!(pte.is_shared() && !pte.is_cow(), "page {index} is not shared");
    assert_eq!(pte.flags().is_writable(), writable, "page {index} has wrong access permissions");
    assert_eq!(pte.frame_address(), frame, "page {index} maps another frame");
    #[cfg(target_arch = "x86_64")]
    {
        let root: usize = vmem.cr3_value().expect("failed to read test root table");
        // SAFETY: the test address space is alive, and tests run with interrupts disabled.
        let actual: Option<(usize, bool)> = unsafe {
            crate::hal::arch::x86::mem::mmu::hwpt::query_user_page(
                root as u64,
                page(index).into_raw_value(),
            )
        };
        assert_eq!(actual, Some((frame, writable)), "hardware mapping of page {index} differs");
    }
}

//==================================================================================================
// Tests
//==================================================================================================

/// Links a shared and a private page into a child, as `fork()` does. The shared page stays shared
/// and writable in place in both address spaces, while the private page becomes copy-on-write. The
/// frame of the shared page outlives the exit of the child, and every frame is freed once the
/// parent exits too.
fn test_fork_keeps_shared_pages_shared(root: &Vmem) -> bool {
    // SAFETY: the memory manager is initialized and these tests run sequentially.
    let mm: &mut VirtMemoryManager = unsafe { VirtMemoryManager::get_mut() };
    let mut parent: Vmem = mm
        .new_vmem(root)
        .expect("failed to create parent address space");
    let mut child: Vmem = mm
        .new_vmem(root)
        .expect("failed to create child address space");
    let baseline: usize = free_frames();

    // Page 0 is shared and page 1 private, and both are writable.
    mm.alloc_shared_upages(&mut parent, page(0), AccessPermission::RDWR, 1)
        .expect("failed to map shared test page");
    mm.alloc_upages_contiguous(&mut parent, page(1), AccessPermission::RDWR, true, 1)
        .expect("failed to map private test page");
    let shared: usize = pte(&parent, 0).frame_address();
    for index in 0..2 {
        assert_eq!(read(&parent, index), 0, "test page {index} is not zeroed");
        write(&mut parent, index, INITIAL_BYTE).expect("failed to write test page");
    }

    mm.link_user_pages(&mut parent, &mut child)
        .expect("failed to link test pages");
    assert_shared(&parent, 0, true, shared);
    assert_shared(&child, 0, true, shared);
    assert_eq!(refcount(&parent, 0), 2, "shared frame has a wrong reference count");
    for vmem in [&parent, &child] {
        let private: PageTableEntry = pte(vmem, 1);
        assert!(private.is_cow() && !private.is_shared(), "private page is not copy-on-write");
    }

    // A kernel write to the shared page of the child goes to the shared frame, and a write fault on
    // the page is no copy-on-write fault.
    write(&mut child, 0, WRITTEN_BYTE).expect("failed to write shared page of child");
    assert_eq!(read(&parent, 0), WRITTEN_BYTE, "parent does not see the write of the child");
    let resolved: bool = mm
        .try_resolve_cow_fault(&mut child, page(0).into_raw_value(), USER_WRITE_PROTECTION_FAULT)
        .expect("failed to handle write fault");
    assert!(!resolved, "write fault resolved a shared page");
    assert_shared(&child, 0, true, shared);

    // A kernel write to the private page of the child gives it a copy of its own.
    write(&mut child, 1, WRITTEN_BYTE).expect("failed to write private page of child");
    assert_eq!(read(&parent, 1), INITIAL_BYTE, "parent sees a write to a private page");

    // A shared page cannot become copy-on-write, nor a copy-on-write page shared.
    let error: Error = parent
        .mark_user_page_cow(page(0))
        .expect_err("marked a shared page copy-on-write");
    assert_eq!(error.code, ErrorCode::InvalidArgument, "unexpected copy-on-write error");
    let error: Error = parent
        .mark_user_pages_shared(page(1), 1)
        .expect_err("shared a copy-on-write page");
    assert_eq!(error.code, ErrorCode::InvalidArgument, "unexpected sharing error");
    assert_shared(&parent, 0, true, shared);

    child
        .clear_user_space()
        .expect("failed to reclaim test pages of child");
    assert_eq!(refcount(&parent, 0), 1, "exit of child kept a reference to the shared frame");
    assert_eq!(read(&parent, 0), WRITTEN_BYTE, "exit of child changed the shared page");
    parent
        .clear_user_space()
        .expect("failed to reclaim test pages of parent");
    assert_eq!(free_frames(), baseline, "test pages leaked frames");

    info!("passed: test_fork_keeps_shared_pages_shared");
    true
}

/// Changes the access permissions of a shared page that a child and a grandchild share. The page
/// keeps its frame: read-only, it rejects writes without copying them, also when it is linked
/// read-only into the grandchild, and writable again, it writes to the shared frame, although the
/// frame has several references.
fn test_mprotect_keeps_shared_pages_shared(root: &Vmem) -> bool {
    // SAFETY: the memory manager is initialized and these tests run sequentially.
    let mm: &mut VirtMemoryManager = unsafe { VirtMemoryManager::get_mut() };
    let mut parent: Vmem = mm
        .new_vmem(root)
        .expect("failed to create parent address space");
    let mut child: Vmem = mm
        .new_vmem(root)
        .expect("failed to create child address space");
    let mut grandchild: Vmem = mm
        .new_vmem(root)
        .expect("failed to create grandchild address space");
    let baseline: usize = free_frames();

    mm.alloc_shared_upages(&mut parent, page(0), AccessPermission::RDWR, 1)
        .expect("failed to map shared test page");
    let shared: usize = pte(&parent, 0).frame_address();
    mm.link_user_pages(&mut parent, &mut child)
        .expect("failed to link test page into child");

    mm.ctrl_upage(&mut child, page(0), AccessPermission::RDONLY)
        .expect("failed to make shared page read-only");
    assert_shared(&child, 0, false, shared);
    let resolved: bool = mm
        .try_resolve_cow_fault(&mut child, page(0).into_raw_value(), USER_WRITE_PROTECTION_FAULT)
        .expect("failed to handle write fault");
    assert!(!resolved, "write fault resolved a read-only shared page");
    let error: Error =
        write(&mut child, 0, WRITTEN_BYTE).expect_err("kernel wrote a read-only shared page");
    assert_eq!(error.code, ErrorCode::BadAddress, "unexpected kernel write error");
    assert_shared(&child, 0, false, shared);
    assert_shared(&parent, 0, true, shared);

    mm.link_user_pages(&mut child, &mut grandchild)
        .expect("failed to link test page into grandchild");
    assert_shared(&grandchild, 0, false, shared);
    assert_eq!(refcount(&parent, 0), 3, "shared frame has a wrong reference count");

    for vmem in [&mut child, &mut grandchild] {
        mm.ctrl_upage(vmem, page(0), AccessPermission::RDWR)
            .expect("failed to make shared page writable");
        assert_shared(vmem, 0, true, shared);
    }
    write(&mut grandchild, 0, WRITTEN_BYTE).expect("failed to write shared page of grandchild");
    assert_eq!(read(&parent, 0), WRITTEN_BYTE, "parent does not see the write of the grandchild");
    assert_eq!(read(&child, 0), WRITTEN_BYTE, "child does not see the write of the grandchild");

    for vmem in [&mut parent, &mut child, &mut grandchild] {
        vmem.clear_user_space()
            .expect("failed to reclaim test pages");
    }
    assert_eq!(free_frames(), baseline, "test pages leaked frames");

    info!("passed: test_mprotect_keeps_shared_pages_shared");
    true
}

/// Unmaps a shared page from the parent while a child still maps it. The frame stays allocated,
/// with the contents that the child sees, until the child unmaps it too.
fn test_munmap_releases_shared_pages(root: &Vmem) -> bool {
    // SAFETY: the memory manager is initialized and these tests run sequentially.
    let mm: &mut VirtMemoryManager = unsafe { VirtMemoryManager::get_mut() };
    let mut parent: Vmem = mm
        .new_vmem(root)
        .expect("failed to create parent address space");
    let mut child: Vmem = mm
        .new_vmem(root)
        .expect("failed to create child address space");
    let baseline: usize = free_frames();

    // Page 1 keeps the page tables of both address spaces alive.
    mm.alloc_shared_upages(&mut parent, page(0), AccessPermission::RDWR, 2)
        .expect("failed to map shared test pages");
    write(&mut parent, 0, INITIAL_BYTE).expect("failed to write shared test page");
    mm.link_user_pages(&mut parent, &mut child)
        .expect("failed to link test pages");
    let mapped: usize = free_frames();

    drop(
        parent
            .unmap(page(0))
            .expect("failed to unmap shared page of parent")
            .expect("shared page of parent is not mapped"),
    );
    assert_eq!(free_frames(), mapped, "unmap freed a frame that the child maps");
    assert_eq!(refcount(&child, 0), 1, "unmap kept a reference to the shared frame");
    assert_eq!(read(&child, 0), INITIAL_BYTE, "unmap changed the shared page of the child");

    drop(
        child
            .unmap(page(0))
            .expect("failed to unmap shared page of child")
            .expect("shared page of child is not mapped"),
    );
    assert_eq!(free_frames(), mapped + 1, "last unmap did not free the shared frame");

    for vmem in [&mut parent, &mut child] {
        vmem.clear_user_space()
            .expect("failed to reclaim test pages");
    }
    assert_eq!(free_frames(), baseline, "test pages leaked frames");

    info!("passed: test_munmap_releases_shared_pages");
    true
}

/// Fails to link shared pages into a child when the frame of one of them can take no reference
/// more. The call fails with [`ErrorCode::OutOfMemory`], and leaves both address spaces as they
/// were.
fn test_fork_without_references_fails(root: &Vmem) -> bool {
    // SAFETY: the memory manager is initialized and these tests run sequentially.
    let mm: &mut VirtMemoryManager = unsafe { VirtMemoryManager::get_mut() };
    let mut parent: Vmem = mm
        .new_vmem(root)
        .expect("failed to create parent address space");
    let mut child: Vmem = mm
        .new_vmem(root)
        .expect("failed to create child address space");
    let baseline: usize = free_frames();

    mm.alloc_shared_upages(&mut parent, page(0), AccessPermission::RDWR, 2)
        .expect("failed to map shared test pages");
    let frames: [usize; 2] = [
        pte(&parent, 0).frame_address(),
        pte(&parent, 1).frame_address(),
    ];

    // Take every reference that the frame of page 1, which is linked last, can take.
    let saturated: FrameAddress =
        FrameAddress::from_frame_number(pte(&parent, 1).frame_number()).expect("invalid frame");
    let probe: ManuallyDrop<UserFrame> = ManuallyDrop::new(UserFrame::new(saturated));
    let mut taken: usize = 0;
    while let Ok(reference) = probe.share() {
        reference.leak();
        taken += 1;
    }

    let error: Error = mm
        .link_user_pages(&mut parent, &mut child)
        .expect_err("linked a frame that can take no reference more");
    assert_eq!(error.code, ErrorCode::OutOfMemory, "unexpected link error");
    for (index, frame) in frames.into_iter().enumerate() {
        assert_shared(&parent, index, true, frame);
        let mapped: bool = child
            .is_user_page_mapped(page(index))
            .expect("failed to look up test page of child");
        assert!(!mapped, "failed link left page {index} in the child");
    }
    assert_eq!(refcount(&parent, 0), 1, "failed link kept a reference to a shared frame");

    for _ in 0..taken {
        drop(UserFrame::new(saturated));
    }
    for vmem in [&mut parent, &mut child] {
        vmem.clear_user_space()
            .expect("failed to reclaim test pages");
    }
    assert_eq!(free_frames(), baseline, "test pages leaked frames");

    info!("passed: test_fork_without_references_fails");
    true
}

/// Copies between overlapping ranges of three pages that a parent and a child share, as an IPC
/// transfer between them does, and within the parent. The ranges alias each other in physical
/// memory, and the destination must end up with the bytes that the source held, as with
/// `memmove()`, whether it starts before the source, at it, or past it, a few bytes or a page away.
fn test_copy_between_shared_pages(root: &Vmem) -> bool {
    // SAFETY: the memory manager is initialized and these tests run sequentially.
    let mm: &mut VirtMemoryManager = unsafe { VirtMemoryManager::get_mut() };
    let mut parent: Vmem = mm
        .new_vmem(root)
        .expect("failed to create parent address space");
    let mut child: Vmem = mm
        .new_vmem(root)
        .expect("failed to create child address space");
    let baseline: usize = free_frames();

    mm.alloc_shared_upages(&mut parent, page(0), AccessPermission::RDWR, 3)
        .expect("failed to map shared test pages");
    mm.link_user_pages(&mut parent, &mut child)
        .expect("failed to link test pages");

    let base: usize = page(0).into_raw_value();
    let src: usize = base + mem::PAGE_SIZE / 2;
    for dst in [base, src - 8, src, src + 8, src + mem::PAGE_SIZE] {
        for into_child in [true, false] {
            fill_pattern(&mut parent, base, 3 * mem::PAGE_SIZE);
            let target: &Vmem = if into_child { &child } else { &parent };
            Vmem::copy_user_to_user(
                &parent,
                VirtualAddress::new(src),
                target,
                VirtualAddress::new(dst),
                COPY_SIZE,
            )
            .expect("failed to copy between overlapping shared pages");
            assert_pattern(target, dst, COPY_SIZE, src - base);
        }
    }

    for vmem in [&mut parent, &mut child] {
        vmem.clear_user_space()
            .expect("failed to reclaim test pages");
    }
    assert_eq!(free_frames(), baseline, "test pages leaked frames");

    info!("passed: test_copy_between_shared_pages");
    true
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Runs the tests of shared user pages.
pub fn test(root: &Vmem) -> bool {
    let mut passed: bool = true;
    passed &= test_fork_keeps_shared_pages_shared(root);
    passed &= test_mprotect_keeps_shared_pages_shared(root);
    passed &= test_munmap_releases_shared_pages(root);
    passed &= test_fork_without_references_fails(root);
    passed &= test_copy_between_shared_pages(root);
    passed
}
