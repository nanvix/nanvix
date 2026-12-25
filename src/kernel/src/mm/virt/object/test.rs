// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

#![allow(clippy::expect_used)]

//==================================================================================================
// Imports
//==================================================================================================

use super::{
    FrameIndex,
    MemoryObjectTable,
    INDEX_ENTRIES,
    MEMORY_OBJECTS_MAX,
    MEMORY_OBJECT_SIZE_MAX,
};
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
            PhysMemoryManager,
            UserFrame,
        },
        virt::{
            VirtMemoryManager,
            Vmem,
        },
    },
};
use ::arch::mem::{
    paging::PageTableEntry,
    PAGE_SIZE,
};
use ::config::kernel::MAX_PROCESSES;
use ::core::mem::ManuallyDrop;
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    mm::MemoryObjectIdentifier,
    pm::ProcessIdentifier,
};

//==================================================================================================
// Constants
//==================================================================================================

/// Process that owns the memory objects of the tests.
const OWNER: ProcessIdentifier = ProcessIdentifier::VFSD;

/// Process that does not own the memory objects of the tests.
const OTHER: ProcessIdentifier = ProcessIdentifier::INIT;

/// Process that maps the memory objects of the tests with read-only grants.
const READER: ProcessIdentifier = ProcessIdentifier::PROCD;

/// Access permissions of writable pages.
const RDWR: AccessPermission = AccessPermission::RDWR;

/// Access permissions of read-only pages.
const RDONLY: AccessPermission = AccessPermission::RDONLY;

//==================================================================================================
// Helpers
//==================================================================================================

/// Returns the virtual address of the `index`-th page that the tests map.
fn page(index: usize) -> PageAligned<VirtualAddress> {
    PageAligned::from_raw_value(::config::memory_layout::USER_MMAP_BASE_RAW + index * PAGE_SIZE)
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

/// Reads the byte at `offset` in a test page, as the kernel reads user memory.
fn read(vmem: &Vmem, index: usize, offset: usize) -> u8 {
    let mut byte: u8 = 0;
    vmem.copy_from_user_unaligned(
        VirtualAddress::new(::core::ptr::addr_of_mut!(byte) as usize),
        VirtualAddress::new(page(index).into_raw_value() + offset),
        1,
    )
    .expect("failed to read test page");
    byte
}

/// Writes the byte at `offset` in a test page, as the kernel writes user memory.
fn write(vmem: &mut Vmem, index: usize, offset: usize, byte: u8) {
    vmem.copy_to_user_unaligned(
        VirtualAddress::new(page(index).into_raw_value() + offset),
        VirtualAddress::new(::core::ptr::addr_of!(byte) as usize),
        1,
    )
    .expect("failed to write test page");
}

/// Asserts that a call failed with `code`.
fn assert_fails<T>(result: Result<T, Error>, code: ErrorCode, what: &str) {
    assert_eq!(result.err().map(|error| error.code), Some(code), "{what} did not fail as expected");
}

/// Creates a table that holds an object of `size` bytes, which [`OWNER`] owns.
fn setup(size: usize) -> (MemoryObjectTable, MemoryObjectIdentifier) {
    let mut table: MemoryObjectTable = MemoryObjectTable::new();
    let id: MemoryObjectIdentifier = table.create(OWNER).expect("failed to create object");
    table
        .resize(OWNER, id, size)
        .expect("failed to resize object");
    (table, id)
}

//==================================================================================================
// Tests
//==================================================================================================

/// Maps an object shared in two address spaces, at different addresses, and private in the second
/// one. The pages map the same frames: the shared ones see each other's writes at once, and the
/// private ones see them until they are written, which gives them copies of their own, also after
/// their protection changes. The shared pages stay shared with the child of a `fork()`, and the
/// frames outlive the object until their pages are unmapped.
fn test_shared_and_private_mappings(root: &Vmem) -> bool {
    // SAFETY: the memory manager is initialized and these tests run sequentially.
    let mm: &mut VirtMemoryManager = unsafe { VirtMemoryManager::get_mut() };
    let mut first: Vmem = mm.new_vmem(root).expect("failed to create address space");
    let mut second: Vmem = mm.new_vmem(root).expect("failed to create address space");
    let mut child: Vmem = mm.new_vmem(root).expect("failed to create address space");
    let baseline: usize = free_frames();

    let (mut table, id): (MemoryObjectTable, MemoryObjectIdentifier) = setup(2 * PAGE_SIZE);
    let mapped: Result<(), Error> = table
        .map(OWNER, &mut first, id, 0, 2, page(0), RDWR, true)
        .and_then(|()| table.map(OWNER, &mut second, id, 0, 2, page(4), RDWR, true))
        .and_then(|()| table.map(OWNER, &mut second, id, 0, 1, page(6), RDWR, false))
        .and_then(|()| table.map(OWNER, &mut second, id, 0, 1, page(7), RDONLY, false));
    mapped.expect("failed to map object");
    let shared: PageTableEntry = pte(&first, 0);
    assert!(shared.is_shared() && shared.flags().is_writable(), "page is not shared");
    assert_eq!(pte(&second, 4).frame_address(), shared.frame_address(), "pages differ");
    assert!(pte(&second, 4).is_shared(), "page of the second address space is not shared");
    assert!(pte(&second, 6).is_cow(), "private writable page is not copy-on-write");
    assert!(!pte(&second, 7).is_shared(), "private read-only page is shared");
    assert_eq!(refcount(&first, 0), 5, "frame has a wrong reference count");
    assert_eq!(read(&first, 1, 0), 0, "new page is not zeroed");

    write(&mut first, 0, 0, 0x5a);
    write(&mut second, 5, 7, 0xa5);
    assert_eq!(read(&first, 1, 7), 0xa5, "shared page misses a write");
    for index in [4, 6, 7] {
        assert_eq!(read(&second, index, 0), 0x5a, "page {index} misses a write");
    }
    mm.ctrl_upage(&mut second, page(7), RDWR)
        .expect("failed to make page writable");
    assert!(pte(&second, 7).is_cow(), "private read-only page became writable in place");
    write(&mut second, 6, 0, 0xa5);
    write(&mut second, 7, 0, 0xa5);
    assert_eq!(read(&first, 0, 0), 0x5a, "a private write reached the object");

    mm.link_user_pages(&mut first, &mut child)
        .expect("failed to link pages into child");
    write(&mut child, 1, 1, 0x3c);
    assert_eq!(read(&second, 5, 1), 0x3c, "shared page misses a write of the child");
    table.destroy(OWNER, id).expect("failed to destroy object");
    assert_eq!(refcount(&first, 0), 3, "destruction kept a reference of the object");
    assert_eq!(read(&child, 0, 0), 0x5a, "destruction changed a mapped page");

    for vmem in [&mut first, &mut second, &mut child] {
        vmem.clear_user_space()
            .expect("failed to reclaim test pages");
    }
    assert_eq!(free_frames(), baseline, "test pages leaked frames");

    info!("passed: test_shared_and_private_mappings");
    true
}

/// Resizes a mapped object across the boundary between two leaf pages of its frame index. The pages
/// get distinct frames. Shrinking releases the frames of the pages wholly past the new size, which
/// the mapping keeps, frees the leaf page that no page needs, and zeroes the rest of the last page.
/// Growing zeroes what a mapping wrote past the old size in its last page, and gives the object new
/// zeroed frames. Every frame, those of the index included, returns to the allocator.
fn test_resize_zeroes_and_releases(root: &Vmem) -> bool {
    // SAFETY: the memory manager is initialized and these tests run sequentially.
    let mm: &mut VirtMemoryManager = unsafe { VirtMemoryManager::get_mut() };
    let mut vmem: Vmem = mm.new_vmem(root).expect("failed to create address space");
    let baseline: usize = free_frames();

    // The first page lies in the first leaf page of the index, and the second one in the next.
    let first: usize = INDEX_ENTRIES - 1;
    let (mut table, id): (MemoryObjectTable, MemoryObjectIdentifier) =
        setup((first + 2) * PAGE_SIZE);
    table
        .map(OWNER, &mut vmem, id, first, 2, page(0), RDWR, true)
        .expect("failed to map object");
    write(&mut vmem, 0, 99, 0x5a);
    write(&mut vmem, 0, PAGE_SIZE - 1, 0xa5);
    write(&mut vmem, 1, 0, 0xa5);
    let released: usize = pte(&vmem, 1).frame_address();
    assert_ne!(pte(&vmem, 0).frame_address(), released, "pages share a frame");

    table
        .resize(OWNER, id, first * PAGE_SIZE + 100)
        .expect("failed to shrink object");
    assert_eq!(read(&vmem, 0, 99), 0x5a, "shrinking changed a byte of the object");
    assert_eq!(read(&vmem, 0, PAGE_SIZE - 1), 0, "shrinking kept a byte past the size");
    assert_eq!(refcount(&vmem, 1), 1, "shrinking kept the frame of a page past the size");
    assert_eq!(read(&vmem, 1, 0), 0xa5, "shrinking changed a mapped page");
    assert_fails(
        table.map(OWNER, &mut vmem, id, first + 1, 1, page(4), RDWR, true),
        ErrorCode::NoSuchDeviceOrAddress,
        "mapping past the end of the object",
    );

    write(&mut vmem, 0, 200, 0xa5);
    table
        .resize(OWNER, id, (first + 2) * PAGE_SIZE)
        .and_then(|()| table.map(OWNER, &mut vmem, id, first + 1, 1, page(4), RDWR, true))
        .expect("failed to grow and map object");
    assert_eq!(read(&vmem, 0, 200), 0, "growing kept a byte written past the old size");
    assert_ne!(pte(&vmem, 4).frame_address(), released, "object got back a released frame");
    assert_eq!(read(&vmem, 4, 0), 0, "new page is not zeroed");

    drop(table);
    vmem.clear_user_space()
        .expect("failed to reclaim test pages");
    assert_eq!(free_frames(), baseline, "test pages leaked frames");

    info!("passed: test_resize_zeroes_and_releases");
    true
}

/// Counts the frames that the frame index allocates for pages, and checks that a failed allocation
/// frees the index pages that it allocated, so that failed mappings hold no kernel frames.
fn test_index_allocation() -> bool {
    let baseline: usize = free_frames();
    let mut index: FrameIndex = FrameIndex { root: 0 };
    assert_eq!(index.missing(INDEX_ENTRIES - 1, 2), 5, "wrong count for an empty index");
    let fail = || Err(Error::new(ErrorCode::OutOfMemory, "test allocation failure"));
    assert_fails(index.get_or_alloc(INDEX_ENTRIES, fail), ErrorCode::OutOfMemory, "allocation");
    assert_eq!(free_frames(), baseline, "failed allocation kept the index pages");

    // A failure keeps the index pages that the index held already.
    // SAFETY: the kernel is single-threaded and runs with interrupts disabled.
    let alloc = || unsafe { PhysMemoryManager::get_mut() }.alloc_user_frame();
    index
        .get_or_alloc(0, alloc)
        .expect("failed to allocate frame");
    let allocated: usize = free_frames();
    assert_eq!(index.missing(0, 2), 1, "wrong count for a partly filled leaf page");
    assert_eq!(index.missing(INDEX_ENTRIES - 1, 2), 3, "wrong count for a missing leaf page");
    assert_fails(index.get_or_alloc(INDEX_ENTRIES, fail), ErrorCode::OutOfMemory, "allocation");
    assert_fails(index.get_or_alloc(1, fail), ErrorCode::OutOfMemory, "allocation");
    assert_eq!(free_frames(), allocated, "failed allocation changed the index pages");

    drop(index);
    assert_eq!(free_frames(), baseline, "frame index leaked frames");

    info!("passed: test_index_allocation");
    true
}

/// Checks who may do what with an object, and the limits of objects: only the owner manages and
/// maps an object, a destroyed object is gone, the table holds [`MEMORY_OBJECTS_MAX`] objects,
/// releasing a process destroys its objects, and a mapping fails with [`ErrorCode::OutOfMemory`],
/// mapping no page, when a frame can take no reference more.
fn test_ownership_and_limits(root: &Vmem) -> bool {
    // SAFETY: the memory manager is initialized and these tests run sequentially.
    let mm: &mut VirtMemoryManager = unsafe { VirtMemoryManager::get_mut() };
    let mut vmem: Vmem = mm.new_vmem(root).expect("failed to create address space");
    let baseline: usize = free_frames();

    let (mut table, id): (MemoryObjectTable, MemoryObjectIdentifier) = setup(2 * PAGE_SIZE);
    let unknown: MemoryObjectIdentifier = MemoryObjectIdentifier::new(0);
    let denied: ErrorCode = ErrorCode::OperationNotPermitted;
    assert_fails(table.resize(OTHER, id, 0), denied, "foreign resize");
    assert_fails(table.map(OTHER, &mut vmem, id, 0, 1, page(0), RDWR, true), denied, "map");
    assert_fails(table.destroy(OTHER, id), denied, "foreign destroy");
    assert_fails(table.destroy(OWNER, unknown), ErrorCode::NoSuchEntry, "unknown destroy");
    let size: usize = MEMORY_OBJECT_SIZE_MAX + 1;
    assert_fails(table.resize(OWNER, id, size), ErrorCode::FileTooLarge, "oversized resize");
    table
        .map(OWNER, &mut vmem, id, 0, 2, page(0), RDWR, true)
        .expect("failed to map object");
    assert_fails(
        table.map(OWNER, &mut vmem, id, 0, 0, page(4), RDWR, true),
        ErrorCode::InvalidArgument,
        "empty mapping",
    );
    assert_fails(
        table.map(OWNER, &mut vmem, id, 0, 1, page(1), RDWR, true),
        ErrorCode::ResourceBusy,
        "mapping over a mapped page",
    );

    // Take every reference that the frame of page 1, which is mapped last, can take.
    let saturated: FrameAddress =
        FrameAddress::from_frame_number(pte(&vmem, 1).frame_number()).expect("invalid frame");
    let probe: ManuallyDrop<UserFrame> = ManuallyDrop::new(UserFrame::new(saturated));
    let mut taken: usize = 0;
    while let Ok(reference) = probe.share() {
        reference.leak();
        taken += 1;
    }
    assert_fails(
        table.map(OWNER, &mut vmem, id, 0, 2, page(4), RDWR, true),
        ErrorCode::OutOfMemory,
        "mapping a frame that can take no reference more",
    );
    assert!(!vmem.is_user_page_mapped(page(4)).expect("lookup failed"), "page 4 is mapped");
    assert_eq!(refcount(&vmem, 0), 2, "failed mapping kept a reference");
    for _ in 0..taken {
        drop(UserFrame::new(saturated));
    }

    table.destroy(OWNER, id).expect("failed to destroy object");
    assert_fails(table.resize(OWNER, id, 0), ErrorCode::NoSuchEntry, "resize of a destroyed one");
    for _ in 0..MEMORY_OBJECTS_MAX {
        table.create(OWNER).expect("failed to fill object table");
    }
    assert_fails(table.create(OTHER), ErrorCode::FileTableOVerflow, "creation in a full table");
    table.release_process(OWNER);
    table
        .create(OTHER)
        .expect("released objects kept their slots");

    drop(table);
    vmem.clear_user_space()
        .expect("failed to reclaim test pages");
    assert_eq!(free_frames(), baseline, "test pages leaked frames");

    info!("passed: test_ownership_and_limits");
    true
}

/// Grants other processes the right to map an object. A writable grant maps it shared and writable,
/// and a read-only one maps it shared and read-only, or private, and its pages never write the
/// object, also after their protection changes. Grants get broader but never narrower, only the
/// owner gives them, and releasing a process drops its grants.
fn test_grants(root: &Vmem) -> bool {
    // SAFETY: the memory manager is initialized and these tests run sequentially.
    let mm: &mut VirtMemoryManager = unsafe { VirtMemoryManager::get_mut() };
    let mut writer: Vmem = mm.new_vmem(root).expect("failed to create address space");
    let mut reader: Vmem = mm.new_vmem(root).expect("failed to create address space");
    let baseline: usize = free_frames();

    let (mut table, id): (MemoryObjectTable, MemoryObjectIdentifier) = setup(PAGE_SIZE);
    let denied: ErrorCode = ErrorCode::OperationNotPermitted;
    assert_fails(table.grant(OTHER, id, OTHER, RDWR), denied, "grant of a non-owner");
    let wronly: AccessPermission = AccessPermission::WRONLY;
    assert_fails(table.grant(OWNER, id, OTHER, wronly), ErrorCode::InvalidArgument, "grant");
    for (pid, access) in [
        (OTHER, RDONLY),
        (OTHER, RDWR),
        (OTHER, RDONLY),
        (READER, RDONLY),
    ] {
        table
            .grant(OWNER, id, pid, access)
            .expect("failed to grant object");
    }
    table
        .map(OTHER, &mut writer, id, 0, 1, page(0), RDWR, true)
        .expect("broader grant does not hold");
    assert_fails(
        table.map(READER, &mut reader, id, 0, 1, page(0), RDWR, true),
        ErrorCode::PermissionDenied,
        "shared writable mapping with a read-only grant",
    );
    table
        .map(READER, &mut reader, id, 0, 1, page(0), RDONLY, true)
        .expect("failed to map object with a read-only grant");
    assert!(pte(&writer, 0).is_shared(), "page of a writable grant is not shared");
    assert!(!pte(&reader, 0).is_shared(), "page of a read-only grant is shared");

    write(&mut writer, 0, 0, 0x5a);
    assert_eq!(read(&reader, 0, 0), 0x5a, "page of a read-only grant misses a write");
    mm.ctrl_upage(&mut reader, page(0), RDWR)
        .expect("failed to make page writable");
    assert!(pte(&reader, 0).is_cow(), "page of a read-only grant became writable in place");
    write(&mut reader, 0, 0, 0xa5);
    assert_eq!(read(&writer, 0, 0), 0x5a, "a write of a read-only grant reached the object");

    table.release_process(READER);
    assert_fails(
        table.map(READER, &mut reader, id, 0, 1, page(1), RDONLY, false),
        denied,
        "mapping after the release of the grant",
    );

    // An object holds a grant for each process that may exist.
    let last: i32 = 0x1000 + i32::try_from(MAX_PROCESSES).expect("too many processes");
    for raw in 0x1000..last {
        table
            .grant(OWNER, id, ProcessIdentifier::from(raw), RDONLY)
            .expect("failed to grant object to many processes");
    }
    table
        .map(ProcessIdentifier::from(last - 1), &mut reader, id, 0, 1, page(1), RDONLY, false)
        .expect("failed to map object with the last grant");

    drop(table);
    for vmem in [&mut writer, &mut reader] {
        vmem.clear_user_space()
            .expect("failed to reclaim test pages");
    }
    assert_eq!(free_frames(), baseline, "test pages leaked frames");

    info!("passed: test_grants");
    true
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Runs the tests of memory objects.
pub fn test(root: &Vmem) -> bool {
    let mut passed: bool = true;
    passed &= test_shared_and_private_mappings(root);
    passed &= test_resize_zeroes_and_releases(root);
    passed &= test_index_allocation();
    passed &= test_ownership_and_limits(root);
    passed &= test_grants(root);
    passed
}
