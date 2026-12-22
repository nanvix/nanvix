// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

#![allow(clippy::expect_used)]

use super::*;
use ::alloc::vec::Vec;
use ::sys::config;

/// Page-table storage deliberately offset from a page boundary.
#[repr(C, align(4096))]
struct UnalignedDirectory {
    padding: PteWord,
    entries: [PteWord; PAGE_TABLE_LENGTH],
}

/// Used only by sequential in-kernel tests, with no overlapping borrows.
static mut DIRECTORY: UnalignedDirectory = UnalignedDirectory {
    padding: 0,
    entries: [0; PAGE_TABLE_LENGTH],
};

/// Checks that a failed CR3 address conversion cannot publish a kernel mapping.
fn check_bad_directory(existing_table: bool) -> bool {
    // SAFETY: in-kernel tests run sequentially with interrupts disabled. This Vmem is dropped
    // before the next test reuses the storage, and its unaligned directory is never loaded.
    let entries: &'static mut [PteWord; PAGE_TABLE_LENGTH] =
        unsafe { &mut *::core::ptr::addr_of_mut!(DIRECTORY.entries) };
    let mut vmem: Vmem = Vmem {
        pgdir: PageDirectory::new(PageDirectoryStorage::Bss(entries)),
        kernel_page_tables: LinkedList::new(),
        kernel_pages: LinkedList::new(),
        user_page_tables: LinkedList::new(),
        mmio_page_tables: LinkedList::new(),
        #[cfg(target_arch = "x86_64")]
        hw_pml4: 0,
    };
    let vaddr: PageAligned<VirtualAddress> =
        PageAligned::from_raw_value(0).expect("invalid test page address");
    let pt_vaddr: PageTableAddress = PageTableAddress::new(
        PageTableAligned::from_raw_value(0).expect("invalid test page table address"),
    );

    if existing_table {
        let page_table: PageTable<PageTableStorage> =
            Vmem::allocate_kernel_page_table().expect("failed to allocate test page table");
        vmem.pgdir
            .map(
                pt_vaddr,
                page_table
                    .physical_address()
                    .expect("invalid test page table physical address"),
                false,
                AccessPermission::RDWR,
            )
            .expect("failed to install test page table");
        vmem.kernel_page_tables
            .push_back(Rc::new(RefCell::new((pt_vaddr, page_table))));
    }

    let pde_before: PteWord = vmem
        .pgdir
        .read_pde(pt_vaddr)
        .expect("failed to read test PDE")
        .into_raw_value();
    let table_count: usize = vmem.kernel_page_tables.len();
    // SAFETY: the memory manager is initialized and these tests run without concurrent access.
    let kpage: KernelPage = unsafe { VirtMemoryManager::get_mut() }
        .alloc_kpage(true)
        .expect("failed to allocate test kernel page");

    let error: Error = vmem
        .map_kpage(kpage, vaddr)
        .expect_err("mapping with an unaligned page directory must fail");
    assert_eq!(error.code, ErrorCode::BadAddress, "unexpected mapping error");
    assert_eq!(
        vmem.pgdir
            .read_pde(pt_vaddr)
            .expect("failed to read test PDE after mapping")
            .into_raw_value(),
        pde_before,
        "failed mapping changed the page directory"
    );
    assert_eq!(
        vmem.kernel_page_tables.len(),
        table_count,
        "failed mapping retained a new page table"
    );
    assert!(vmem.kernel_pages.is_empty(), "failed mapping retained the kernel page");
    if let Some(entry) = vmem.kernel_page_tables.front() {
        let page_table: &PageTable<PageTableStorage> = &entry.borrow().1;
        assert_eq!(page_table.nmapped(), 0, "failed mapping changed the page count");
        assert!(
            !page_table
                .is_page_present(PageAddress::new(vaddr))
                .expect("failed to read test PTE"),
            "failed mapping published a page table entry"
        );
    }

    true
}

/// Rejects an invalid directory before publishing a newly allocated page table.
fn test_map_kpage_bad_directory_new_table() -> bool {
    check_bad_directory(false)
}

/// Rejects an invalid directory before modifying an existing shared page table.
fn test_map_kpage_bad_directory_existing_table() -> bool {
    check_bad_directory(true)
}

/// Exercises new and existing table mappings and preserves them when a duplicate is rejected.
fn test_map_kpage_success(root: &Vmem) -> bool {
    let original_pgdir: FrameAddress = root
        .pgdir
        .physical_address()
        .expect("invalid root page directory address");
    // SAFETY: the memory manager is initialized and these tests run without concurrent access.
    let pgdir_page: KernelPage = unsafe { VirtMemoryManager::get_mut() }
        .alloc_kpage(true)
        .expect("failed to allocate test page directory");
    let mut vmem: Vmem = Vmem::clone(root, pgdir_page).expect("failed to clone root address space");
    let table_count: usize = vmem.kernel_page_tables.len();
    let page_count: usize = vmem.kernel_pages.len();
    let pt_vaddr: PageTableAddress = PageTableAddress::new(
        PageTableAligned::from_raw_value(::config::kernel::MEMORY_SIZE)
            .expect("invalid test page table address"),
    );
    assert!(
        !vmem
            .pgdir
            .read_pde(pt_vaddr)
            .expect("failed to read test PDE")
            .is_present(),
        "test range must not already be mapped"
    );

    for offset in [0, ::arch::mem::PAGE_SIZE] {
        let vaddr: PageAligned<VirtualAddress> =
            PageAligned::from_raw_value(pt_vaddr.into_raw_value() + offset)
                .expect("invalid test page address");
        // SAFETY: the memory manager is initialized and access is exclusive.
        let kpage: KernelPage = unsafe { VirtMemoryManager::get_mut() }
            .alloc_kpage(true)
            .expect("failed to allocate test kernel page");
        let frame: FrameAddress = kpage.frame_address();
        vmem.map_kpage(kpage, vaddr)
            .expect("failed to map test kernel page");

        assert_eq!(vmem.kernel_page_tables.len(), table_count + 1, "unexpected table count");
        assert_eq!(
            vmem.kernel_pages.len(),
            page_count + offset / ::arch::mem::PAGE_SIZE + 1,
            "mapped page is not retained"
        );
        let entry: &Rc<RefCell<(PageTableAddress, PageTable<PageTableStorage>)>> = vmem
            .kernel_page_tables
            .back()
            .expect("missing new page table");
        let page_table: &PageTable<PageTableStorage> = &entry.borrow().1;
        assert_eq!(
            page_table
                .lookup(PageAddress::new(vaddr))
                .expect("missing mapped page"),
            frame,
            "mapped page has the wrong frame"
        );
        assert_eq!(
            vmem.pgdir
                .read_pde(pt_vaddr)
                .expect("missing test PDE")
                .frame_address(),
            page_table
                .physical_address()
                .expect("invalid test table address")
                .into_raw_value(),
            "directory does not point to the new page table"
        );
    }

    let vaddr: PageAligned<VirtualAddress> =
        PageAligned::from_raw_value(pt_vaddr.into_raw_value()).expect("invalid test page address");
    let original_frame: FrameAddress = vmem
        .kernel_page_tables
        .back()
        .expect("missing test table")
        .borrow()
        .1
        .lookup(PageAddress::new(vaddr))
        .expect("missing original mapping");
    // SAFETY: the memory manager is initialized and access is exclusive.
    let duplicate: KernelPage = unsafe { VirtMemoryManager::get_mut() }
        .alloc_kpage(true)
        .expect("failed to allocate duplicate kernel page");
    let error: Error = vmem
        .map_kpage(duplicate, vaddr)
        .expect_err("duplicate mapping must fail");
    assert_eq!(error.code, ErrorCode::ResourceBusy, "unexpected duplicate mapping error");
    assert_eq!(vmem.kernel_page_tables.len(), table_count + 1, "duplicate changed table count");
    assert_eq!(vmem.kernel_pages.len(), page_count + 2, "duplicate retained an extra page");
    assert_eq!(
        vmem.kernel_page_tables
            .back()
            .expect("missing test table")
            .borrow()
            .1
            .nmapped(),
        2,
        "duplicate changed the mapped page count"
    );
    assert_eq!(
        vmem.kernel_page_tables
            .back()
            .expect("missing test table")
            .borrow()
            .1
            .lookup(PageAddress::new(vaddr))
            .expect("missing original mapping after duplicate"),
        original_frame,
        "duplicate changed the original mapping"
    );

    // SAFETY: restore the live root directory before dropping the temporary address space
    // whose page directory map_kpage() loaded on x86.
    unsafe { mmu::load_page_directory(original_pgdir.into_raw_value()) };
    info!("passed: test_map_kpage_success");
    true
}

/// Checks user mappings across new and existing tables, including duplicate-frame ownership.
fn test_map_user_pages(root: &Vmem) -> bool {
    // SAFETY: the memory manager is initialized and these tests run without concurrent access.
    let pgdir_page: KernelPage = unsafe { VirtMemoryManager::get_mut() }
        .alloc_kpage(true)
        .expect("failed to allocate test page directory");
    let mut vmem: Vmem = Vmem::clone(root, pgdir_page).expect("failed to clone root address space");
    let base: usize = config::memory_layout::USER_BASE.into_raw_value();

    for (offset, table_count, page_count, access) in [
        (0, 1, 1, AccessPermission::RDONLY),
        (mem::PAGE_SIZE, 1, 2, AccessPermission::RDWR),
        (mem::PGTAB_SIZE, 2, 1, AccessPermission::RDWR),
    ] {
        let vaddr: PageAligned<VirtualAddress> =
            PageAligned::from_raw_value(base + offset).expect("invalid test user address");
        // SAFETY: the physical memory manager is initialized and access is exclusive.
        let owner: UserFrame = unsafe { PhysMemoryManager::get_mut() }
            .alloc_user_frame()
            .expect("failed to allocate test user frame");
        vmem.map(owner.share().expect("failed to share test frame"), vaddr, access)
            .expect("failed to map test user frame");
        assert_eq!(owner.refcount().expect("failed to read frame refcount"), 2);
        assert_eq!(vmem.user_page_tables.len(), table_count, "unexpected user table count");

        let (pt_vaddr, page_table): &(PageTableAddress, PageTable<PageTableStorage>) = vmem
            .user_page_tables
            .front()
            .expect("missing test user page table");
        let pte: PageTableEntry = page_table
            .read_pte_at(PageAddress::new(vaddr))
            .expect("missing test user PTE");
        assert_eq!(page_table.nmapped(), page_count, "unexpected mapped page count");
        assert_eq!(
            page_table
                .lookup(PageAddress::new(vaddr))
                .expect("missing test user frame"),
            owner.address(),
            "user mapping points to the wrong frame"
        );
        assert!(pte.flags().is_user(), "user mapping has supervisor permissions");
        assert_eq!(pte.flags().is_writable(), access.is_writable(), "wrong user permissions");
        assert_eq!(
            vmem.pgdir
                .read_pde(*pt_vaddr)
                .expect("missing test user PDE")
                .frame_address(),
            page_table
                .physical_address()
                .expect("invalid test user table address")
                .into_raw_value(),
            "directory does not point to the retained user table"
        );
    }

    let vaddr: PageAligned<VirtualAddress> =
        PageAligned::from_raw_value(base).expect("invalid duplicate test address");
    // SAFETY: the physical memory manager is initialized and access is exclusive.
    let rejected: UserFrame = unsafe { PhysMemoryManager::get_mut() }
        .alloc_user_frame()
        .expect("failed to allocate duplicate user frame");
    let original: FrameAddress = vmem
        .try_find_user_frame(vaddr)
        .expect("failed to find original user frame")
        .expect("original user page is not mapped");
    let error: Error = vmem
        .map(
            rejected.share().expect("failed to share duplicate frame"),
            vaddr,
            AccessPermission::RDWR,
        )
        .expect_err("duplicate user mapping must fail");
    assert_eq!(error.code, ErrorCode::ResourceBusy, "unexpected duplicate mapping error");
    assert_eq!(
        rejected
            .refcount()
            .expect("failed to read rejected frame refcount"),
        1,
        "failed mapping retained the rejected frame"
    );
    assert_eq!(vmem.user_page_tables.len(), 2, "duplicate retained an extra user table");
    let page_table: &mut PageTable<PageTableStorage> = vmem
        .lookup_user_page_table(PageTableAddress::new(
            PageTableAligned::from_raw_value(base).expect("invalid test table address"),
        ))
        .expect("missing original user table");
    assert_eq!(page_table.nmapped(), 2, "duplicate changed the mapped page count");
    assert_eq!(
        page_table
            .lookup(PageAddress::new(vaddr))
            .expect("missing original mapping after duplicate"),
        original,
        "duplicate replaced the original user frame"
    );
    assert!(
        !page_table
            .read_pte_at(PageAddress::new(vaddr))
            .expect("missing original user PTE")
            .flags()
            .is_writable(),
        "duplicate changed the original permissions"
    );

    vmem.clear_user_space()
        .expect("failed to reclaim test user mappings");
    assert!(vmem.user_page_tables.is_empty(), "unmapping retained empty user tables");
    info!("passed: test_map_user_pages");
    true
}

/// Keeps the page and its frame ownership intact when its directory entry is absent.
fn test_unmap_directory_error(root: &Vmem) -> bool {
    // SAFETY: the memory managers are initialized and these tests run sequentially.
    let pgdir_page: KernelPage = unsafe { VirtMemoryManager::get_mut() }
        .alloc_kpage(true)
        .expect("failed to allocate test page directory");
    let mut vmem: Vmem = Vmem::clone(root, pgdir_page).expect("failed to clone root address space");
    let vaddr: PageAligned<VirtualAddress> =
        PageAligned::from_raw_value(config::memory_layout::USER_BASE.into_raw_value())
            .expect("invalid test user address");
    // SAFETY: the physical memory manager is initialized and access is exclusive.
    let owner: UserFrame = unsafe { PhysMemoryManager::get_mut() }
        .alloc_user_frame()
        .expect("failed to allocate test user frame");
    vmem.map(owner.share().expect("failed to share test frame"), vaddr, AccessPermission::RDWR)
        .expect("failed to map test user frame");
    let pt_vaddr: PageTableAddress = vmem.user_page_tables.front().expect("missing test table").0;
    let table_address: FrameAddress = vmem
        .pgdir
        .unmap(pt_vaddr)
        .expect("failed to remove test directory entry");
    let pde_before: PteWord = vmem
        .pgdir
        .read_pde(pt_vaddr)
        .expect("missing test PDE")
        .into_raw_value();
    let pte_before: PteWord = vmem
        .try_find_user_pte(vaddr)
        .expect("failed to find test PTE")
        .expect("missing test PTE")
        .into_raw_value();

    let error: Error = vmem
        .unmap(vaddr)
        .expect_err("unmap with a missing directory must fail");
    assert_eq!(error.code, ErrorCode::NoSuchEntry, "unexpected unmap error");
    assert_eq!(vmem.user_page_tables.len(), 1, "failed unmap discarded the page table");
    assert_eq!(
        vmem.user_page_tables
            .front()
            .expect("missing test table")
            .1
            .nmapped(),
        1,
        "failed unmap changed the mapped page count"
    );
    assert_eq!(
        vmem.pgdir
            .read_pde(pt_vaddr)
            .expect("missing test PDE")
            .into_raw_value(),
        pde_before,
        "failed unmap changed the directory entry"
    );
    assert_eq!(
        vmem.try_find_user_pte(vaddr)
            .expect("failed to find test PTE after unmap")
            .expect("failed unmap discarded the page")
            .into_raw_value(),
        pte_before,
        "failed unmap changed the page entry"
    );
    assert_eq!(owner.refcount().expect("failed to read frame refcount"), 2);
    vmem.pgdir
        .map(pt_vaddr, table_address, false, AccessPermission::RDWR)
        .expect("failed to restore test directory entry");
    vmem.clear_user_space()
        .expect("failed to reclaim test user mapping");
    assert_eq!(owner.refcount().expect("failed to read frame refcount"), 1);
    info!("passed: test_unmap_directory_error");
    true
}

/// Checks frame transfer, retained siblings, last-page cleanup, and repeated unmapping.
fn test_unmap_user_pages(root: &Vmem) -> bool {
    // SAFETY: the memory managers are initialized and these tests run sequentially.
    let pgdir_page: KernelPage = unsafe { VirtMemoryManager::get_mut() }
        .alloc_kpage(true)
        .expect("failed to allocate test page directory");
    let mut vmem: Vmem = Vmem::clone(root, pgdir_page).expect("failed to clone root address space");
    let base: usize = config::memory_layout::USER_BASE.into_raw_value();
    let owners: [UserFrame; 3] = ::core::array::from_fn(|_| {
        // SAFETY: the physical memory manager is initialized and access is exclusive.
        unsafe { PhysMemoryManager::get_mut() }
            .alloc_user_frame()
            .expect("failed to allocate test user frame")
    });
    let addresses: [PageAligned<VirtualAddress>; 3] = [0, mem::PAGE_SIZE, mem::PGTAB_SIZE]
        .map(|offset| PageAligned::from_raw_value(base + offset).expect("invalid test address"));
    for (owner, vaddr) in owners.iter().zip(addresses) {
        vmem.map(owner.share().expect("failed to share test frame"), vaddr, AccessPermission::RDWR)
            .expect("failed to map test user frame");
    }

    for (index, table_count, sibling_present) in [(0, 2, true), (2, 1, false), (1, 0, false)] {
        let vaddr: PageAligned<VirtualAddress> = addresses[index];
        let frame: UserFrame = vmem
            .unmap(vaddr)
            .expect("failed to unmap test page")
            .expect("unmap did not return the frame");
        assert_eq!(frame.address(), owners[index].address(), "unmap returned the wrong frame");
        assert_eq!(
            owners[index]
                .refcount()
                .expect("failed to read frame refcount"),
            2
        );
        drop(frame);
        assert_eq!(
            owners[index]
                .refcount()
                .expect("failed to read frame refcount"),
            1
        );
        assert_eq!(vmem.user_page_tables.len(), table_count, "unexpected remaining table count");
        assert!(vmem.unmap(vaddr).expect("repeated unmap failed").is_none());

        let pt_vaddr: PageTableAddress = PageTableAddress::new(
            PageTableAligned::from_raw_value(::sys::mm::align_down(
                vaddr.into_raw_value(),
                PGTAB_ALIGNMENT,
            ))
            .expect("invalid test table address"),
        );
        assert_eq!(
            vmem.pgdir
                .read_pde(pt_vaddr)
                .expect("missing test PDE")
                .is_present(),
            sibling_present,
            "directory entry does not match the remaining mappings"
        );
        if sibling_present {
            let page_table: &mut PageTable<PageTableStorage> = vmem
                .lookup_user_page_table(pt_vaddr)
                .expect("unmap discarded the sibling page table");
            assert_eq!(page_table.nmapped(), 1, "wrong remaining page count");
            assert_eq!(
                page_table
                    .lookup(PageAddress::new(addresses[1]))
                    .expect("missing sibling page"),
                owners[1].address(),
                "unmap changed the sibling mapping"
            );
        }
    }
    info!("passed: test_unmap_user_pages");
    true
}

/// Copies to writable and copy-on-write user pages, and fails without writing anything when the
/// destination spans an unmapped or a read-only page.
fn test_copy_to_user_checks_destination(root: &Vmem) -> bool {
    const INITIAL_BYTE: u8 = 0x5a;
    const COPIED_BYTE: u8 = 0xa5;
    const COPY_SIZE: usize = 16;

    // SAFETY: the memory managers are initialized and these tests run sequentially.
    let pgdir_page: KernelPage = unsafe { VirtMemoryManager::get_mut() }
        .alloc_kpage(true)
        .expect("failed to allocate test page directory");
    let mut vmem: Vmem = Vmem::clone(root, pgdir_page).expect("failed to clone root address space");
    let base: usize = config::memory_layout::USER_BASE.into_raw_value();
    let page = |index: usize| -> PageAligned<VirtualAddress> {
        PageAligned::from_raw_value(base + index * mem::PAGE_SIZE).expect("invalid test address")
    };
    // Consecutive pages: writable, copy-on-write, read-only, and unmapped. A read-only alias of the
    // copy-on-write frame stands in for the address space that shares it.
    let (writable, cow, read_only, unmapped, alias): (
        PageAligned<VirtualAddress>,
        PageAligned<VirtualAddress>,
        PageAligned<VirtualAddress>,
        PageAligned<VirtualAddress>,
        PageAligned<VirtualAddress>,
    ) = (page(0), page(1), page(2), page(3), page(4));
    let alloc = || -> UserFrame {
        // SAFETY: the physical memory manager is initialized and access is exclusive.
        unsafe { PhysMemoryManager::get_mut() }
            .alloc_user_frame()
            .expect("failed to allocate test user frame")
    };
    let shared: UserFrame = alloc();
    for (vaddr, frame, access) in [
        (writable, alloc(), AccessPermission::RDWR),
        (cow, shared.share().expect("failed to share test frame"), AccessPermission::RDWR),
        (read_only, alloc(), AccessPermission::RDONLY),
        (alias, shared.share().expect("failed to share test frame"), AccessPermission::RDONLY),
    ] {
        vmem.map(frame, vaddr, access)
            .expect("failed to map test user page");
        vmem.memset(vaddr, u32::from(INITIAL_BYTE))
            .expect("failed to fill test user page");
    }
    vmem.mark_user_page_cow(cow)
        .expect("failed to mark test page copy-on-write");

    let source: [u8; COPY_SIZE] = [COPIED_BYTE; COPY_SIZE];
    let src: VirtualAddress = VirtualAddress::new(source.as_ptr() as usize);
    let at = |vaddr: PageAligned<VirtualAddress>, offset: usize| -> VirtualAddress {
        VirtualAddress::new(vaddr.into_raw_value() + offset)
    };
    // Address of a copy that spans the end of a page and the start of the next one.
    let across = |vaddr: PageAligned<VirtualAddress>| -> VirtualAddress {
        at(vaddr, mem::PAGE_SIZE - COPY_SIZE / 2)
    };
    let read = |vmem: &Vmem, address: VirtualAddress| -> [u8; COPY_SIZE] {
        let mut bytes: [u8; COPY_SIZE] = [0; COPY_SIZE];
        vmem.copy_from_user_unaligned(
            VirtualAddress::new(bytes.as_mut_ptr() as usize),
            address,
            COPY_SIZE,
        )
        .expect("failed to read test user memory");
        bytes
    };

    for (destination, dst) in [
        ("a read-only page", at(read_only, 0)),
        ("an unmapped page", at(unmapped, 0)),
        ("a copy-on-write page and a read-only one", across(cow)),
        ("a read-only page and an unmapped one", across(read_only)),
    ] {
        let error: Error = vmem
            .copy_to_user_unaligned(dst, src, COPY_SIZE)
            .expect_err("copy to an unwritable destination must fail");
        assert_eq!(error.code, ErrorCode::BadAddress, "unexpected error for {destination}");
    }
    for address in [
        across(cow),
        at(read_only, 0),
        at(read_only, mem::PAGE_SIZE - COPY_SIZE),
    ] {
        assert_eq!(read(&vmem, address), [INITIAL_BYTE; COPY_SIZE], "failed copy wrote memory");
    }
    let pte: PageTableEntry = vmem
        .try_find_user_pte(cow)
        .expect("failed to find copy-on-write PTE")
        .expect("missing copy-on-write PTE");
    assert!(pte.is_cow(), "failed copy resolved a copy-on-write page");

    // The copy pass fails, instead of panicking, when it finds an unmapped page.
    let error: Error = vmem
        .copy_to_user_unaligned_unchecked(at(unmapped, 0), src, COPY_SIZE, false)
        .expect_err("unchecked copy to an unmapped page must fail");
    assert_eq!(error.code, ErrorCode::BadAddress, "unexpected unchecked copy error");

    let error: Error = vmem
        .copy_to_user_unaligned(at(writable, 0), src, 0)
        .expect_err("zero-length copy must fail");
    assert_eq!(error.code, ErrorCode::InvalidArgument, "unexpected zero-length copy error");

    vmem.copy_to_user_unaligned(across(writable), src, COPY_SIZE)
        .expect("copy to a writable page and a copy-on-write one failed");
    assert_eq!(read(&vmem, across(writable)), source, "copy did not write its destination");
    let pte: PageTableEntry = vmem
        .try_find_user_pte(cow)
        .expect("failed to find resolved PTE")
        .expect("missing resolved PTE");
    assert!(
        pte.flags().is_writable()
            && !pte.is_cow()
            && pte.frame_address() != shared.address().into_raw_value(),
        "copy did not resolve the copy-on-write page"
    );
    assert_eq!(
        read(&vmem, at(alias, 0)),
        [INITIAL_BYTE; COPY_SIZE],
        "copy to a copy-on-write page wrote the shared frame"
    );

    vmem.clear_user_space()
        .expect("failed to reclaim test user mappings");
    info!("passed: test_copy_to_user_checks_destination");
    true
}

/// Allocates a run of contiguous user frames for the mapping tests. The free frames below the run
/// are held until the returned vector is dropped.
fn alloc_run(count: usize) -> (UserFrameRange, Vec<UserFrameRange>) {
    let held: Vec<UserFrameRange> =
        crate::mm::phys::test::hold_frames_below_run(count).expect("failed to hold free frames");
    // SAFETY: the physical memory manager is initialized and access is exclusive.
    let frames: UserFrameRange = unsafe { PhysMemoryManager::get_mut() }
        .alloc_contiguous_user_frames(count, 0)
        .expect("failed to allocate test frame run")
        .expect("physical memory is too fragmented for the test frame run");
    (frames, held)
}

/// Maps a run of frames across three page tables, the first of which already exists, and checks
/// that the two missing tables are counted and that each table is filled with the matching frames.
fn test_map_range_across_page_tables(root: &Vmem) -> bool {
    // The run covers the last page of a table, all pages of the next one, and a page of a third.
    const COUNT: usize = PAGE_TABLE_LENGTH + 2;

    // SAFETY: the memory managers are initialized and these tests run sequentially.
    let pgdir_page: KernelPage = unsafe { VirtMemoryManager::get_mut() }
        .alloc_kpage(true)
        .expect("failed to allocate test page directory");
    let mut vmem: Vmem = Vmem::clone(root, pgdir_page).expect("failed to clone root address space");
    let base: usize = config::memory_layout::USER_BASE.into_raw_value();
    let page = |address: usize| -> PageAligned<VirtualAddress> {
        PageAligned::from_raw_value(address).expect("invalid test user address")
    };
    // SAFETY: the physical memory manager is initialized and access is exclusive.
    let owner: UserFrame = unsafe { PhysMemoryManager::get_mut() }
        .alloc_user_frame()
        .expect("failed to allocate test user frame");
    vmem.map(owner, page(base), AccessPermission::RDWR)
        .expect("failed to map test user frame");

    let (frames, _held): (UserFrameRange, Vec<UserFrameRange>) = alloc_run(COUNT);
    let first_frame: usize = frames
        .frame(0)
        .expect("missing first frame of the run")
        .into_raw_value();
    let start: usize = base + mem::PGTAB_SIZE - mem::PAGE_SIZE;
    let missing: usize = vmem
        .check_unmapped_user_range(page(start), COUNT)
        .expect("test range is not free");
    assert_eq!(missing, 2, "unexpected count of missing user tables");
    vmem.map_range(frames, page(start), AccessPermission::RDWR)
        .expect("failed to map test frame run");

    assert_eq!(vmem.user_page_tables.len(), 3, "unexpected user table count");
    for (index, nmapped) in [(0, 2), (1, PAGE_TABLE_LENGTH), (2, 1)] {
        let pt_vaddr: PageTableAddress = PageTableAddress::new(
            PageTableAligned::from_raw_value(base + index * mem::PGTAB_SIZE)
                .expect("invalid test table address"),
        );
        assert!(
            vmem.pgdir
                .read_pde(pt_vaddr)
                .expect("missing test user PDE")
                .is_present(),
            "user table {index} is not in the page directory"
        );
        let page_table: &mut PageTable<PageTableStorage> = vmem
            .lookup_user_page_table(pt_vaddr)
            .expect("missing test user table");
        assert_eq!(page_table.nmapped(), nmapped, "unexpected page count in table {index}");
    }
    for index in 0..COUNT {
        let pte: PageTableEntry = vmem
            .try_find_user_pte(page(start + index * mem::PAGE_SIZE))
            .expect("failed to find test user PTE")
            .expect("page of the run is not mapped");
        assert_eq!(pte.frame_address(), first_frame + index * mem::PAGE_SIZE, "wrong frame");
        assert!(pte.flags().is_user() && pte.flags().is_writable(), "wrong user permissions");
    }

    vmem.clear_user_space()
        .expect("failed to reclaim test user mappings");
    info!("passed: test_map_range_across_page_tables");
    true
}

/// Fails to map a run that collides with a mapped page in its second page table, and checks that
/// the pages and the page table mapped before the collision are rolled back.
fn test_map_range_rolls_back(root: &Vmem) -> bool {
    // SAFETY: the memory managers are initialized and these tests run sequentially.
    let pgdir_page: KernelPage = unsafe { VirtMemoryManager::get_mut() }
        .alloc_kpage(true)
        .expect("failed to allocate test page directory");
    let mut vmem: Vmem = Vmem::clone(root, pgdir_page).expect("failed to clone root address space");
    let base: usize = config::memory_layout::USER_BASE.into_raw_value();
    let busy: PageAligned<VirtualAddress> =
        PageAligned::from_raw_value(base + mem::PGTAB_SIZE).expect("invalid test user address");
    // SAFETY: the physical memory manager is initialized and access is exclusive.
    let owner: UserFrame = unsafe { PhysMemoryManager::get_mut() }
        .alloc_user_frame()
        .expect("failed to allocate test user frame");
    vmem.map(owner, busy, AccessPermission::RDONLY)
        .expect("failed to map test user frame");
    let busy_pte: PteWord = vmem
        .try_find_user_pte(busy)
        .expect("failed to find busy PTE")
        .expect("missing busy PTE")
        .into_raw_value();

    // The run fills the last two pages of the first table, and then reaches the busy page.
    let start: PageAligned<VirtualAddress> =
        PageAligned::from_raw_value(busy.into_raw_value() - 2 * mem::PAGE_SIZE)
            .expect("invalid test user address");
    let (frames, _held): (UserFrameRange, Vec<UserFrameRange>) = alloc_run(4);
    let error: Error = vmem
        .map_range(frames, start, AccessPermission::RDWR)
        .expect_err("mapping a run over a mapped page must fail");
    assert_eq!(error.code, ErrorCode::ResourceBusy, "unexpected mapping error");
    assert_eq!(vmem.user_page_tables.len(), 1, "failed mapping retained a new page table");
    assert_eq!(
        vmem.try_find_user_pte(busy)
            .expect("failed to find busy PTE after mapping")
            .expect("failed mapping unmapped the busy page")
            .into_raw_value(),
        busy_pte,
        "failed mapping changed the busy page"
    );

    vmem.clear_user_space()
        .expect("failed to reclaim test user mappings");
    info!("passed: test_map_range_rolls_back");
    true
}

/// Returns the frame that the MMIO window tests map first. The tests never access the frames that
/// they map, and never load the address spaces that map them.
fn test_mmio_frame() -> FrameAddress {
    FrameAddress::from_raw_value(::config::microvm::DEFAULT_PVCLOCK_PAGE)
        .expect("invalid test mmio frame")
}

/// Returns the page of the MMIO window that lies `offset` bytes above its base.
fn mmio_page(offset: usize) -> PageAligned<VirtualAddress> {
    PageAligned::from_raw_value(USER_MMIO_BASE_RAW + offset).expect("invalid test mmio address")
}

/// Returns the address of the page table that maps `vaddr`.
fn page_table_of(vaddr: PageAligned<VirtualAddress>) -> PageTableAddress {
    PageTableAddress::new(
        PageTableAligned::from_raw_value(::sys::mm::align_down(
            vaddr.into_raw_value(),
            PGTAB_ALIGNMENT,
        ))
        .expect("invalid test table address"),
    )
}

/// Reads the frame and the writable permission of a user page in the hardware page table of an
/// address space (x86_64).
#[cfg(target_arch = "x86_64")]
fn hardware_user_page(vmem: &Vmem, vaddr: PageAligned<VirtualAddress>) -> Option<(usize, bool)> {
    // SAFETY: the address space is alive and never loaded, and tests run with interrupts disabled.
    unsafe {
        crate::hal::arch::x86::mem::mmu::hwpt::query_user_page(vmem.hw_pml4, vaddr.into_raw_value())
    }
}

/// Reads whether a user page sets the write-through and the cache-disable flags in the hardware
/// page table of an address space (x86_64).
#[cfg(target_arch = "x86_64")]
fn hardware_user_page_cache(
    vmem: &Vmem,
    vaddr: PageAligned<VirtualAddress>,
) -> Option<(bool, bool)> {
    // SAFETY: the address space is alive and never loaded, and tests run with interrupts disabled.
    unsafe {
        crate::hal::arch::x86::mem::mmu::hwpt::query_user_page_cache(
            vmem.hw_pml4,
            vaddr.into_raw_value(),
        )
    }
}

/// Maps a run of frames across three page tables of the MMIO window, and checks that each page maps
/// the matching frame with the requested permissions and cache policy, and that the operations on
/// user pages neither see nor change the pages of the window. Unmapping the run releases the tables.
fn test_map_mmio_across_page_tables(root: &Vmem) -> bool {
    // The run covers the last page of a table, all pages of the next one, and a page of a third.
    const COUNT: usize = PAGE_TABLE_LENGTH + 2;

    // SAFETY: the memory managers are initialized and these tests run sequentially.
    let pgdir_page: KernelPage = unsafe { VirtMemoryManager::get_mut() }
        .alloc_kpage(true)
        .expect("failed to allocate test page directory");
    let mut vmem: Vmem = Vmem::clone(root, pgdir_page).expect("failed to clone root address space");
    let start: PageAligned<VirtualAddress> = mmio_page(mem::PGTAB_SIZE - mem::PAGE_SIZE);
    let page = |index: usize| -> PageAligned<VirtualAddress> {
        PageAligned::from_raw_value(start.into_raw_value() + index * mem::PAGE_SIZE)
            .expect("invalid test mmio address")
    };
    let frame: FrameAddress = test_mmio_frame();

    vmem.map_mmio(start, frame, COUNT, AccessPermission::RDWR, MmioCachePolicy::UNCACHEABLE)
        .expect("failed to map test mmio run");
    assert_eq!(vmem.mmio_page_tables.len(), 3, "unexpected mmio table count");
    assert!(vmem.user_page_tables.is_empty(), "mmio pages were mapped in user tables");

    let flags: PageTableEntryFlags = PageTableEntryFlags::new(
        PresentFlag::Present,
        ReadWriteFlag::ReadWrite,
        UserSupervisorFlag::User,
        PageWriteThroughFlag::WriteThrough,
        PageCacheDisableFlag::CacheDisabled,
        AccessedFlag::NotAccessed,
        DirtyFlag::NotDirty,
    );
    let expected = |index: usize| -> PteWord {
        let frame: FrameAddress = Vmem::nth_frame(frame, index).expect("invalid test frame");
        PageTableEntry::new(flags, frame.into_frame_number()).into_raw_value()
    };
    for index in 0..COUNT {
        let pte: PageTableEntry = vmem
            .find_mmio_pte(page(index))
            .expect("page of the run is not mapped");
        assert_eq!(pte.into_raw_value(), expected(index), "wrong mmio entry {index}");
        assert!(
            vmem.try_find_user_pte(page(index))
                .expect("failed to look up the user page")
                .is_none(),
            "mmio page is a user page"
        );
    }
    #[cfg(target_arch = "x86_64")]
    {
        assert_eq!(
            hardware_user_page(&vmem, start),
            Some((frame.into_raw_value(), true)),
            "hardware page table does not map the mmio page"
        );
        assert_eq!(
            hardware_user_page_cache(&vmem, start),
            Some((true, true)),
            "hardware page table does not map the mmio page uncacheable"
        );
    }

    // The operations on user pages do not reach the pages of the window.
    assert!(vmem.unmap(start).expect("unmap failed").is_none(), "unmap reached an mmio page");
    assert!(vmem.uctrl(start, AccessPermission::RDONLY).is_err(), "uctrl reached an mmio page");
    assert!(
        !vmem.is_user_region_mapped(start.into_inner(), mem::PAGE_SIZE),
        "mmio page is a mapped user region"
    );
    let mut buffer: [u8; 1] = [0; 1];
    assert!(
        vmem.copy_from_user_unaligned(
            VirtualAddress::new(buffer.as_mut_ptr() as usize),
            start.into_inner(),
            buffer.len(),
        )
        .is_err(),
        "copy from user read an mmio page"
    );
    vmem.clear_user_space()
        .expect("failed to clear the user space");
    assert_eq!(
        vmem.find_mmio_pte(start)
            .expect("clearing the user space unmapped an mmio page")
            .into_raw_value(),
        expected(0),
        "clearing the user space changed an mmio page"
    );

    vmem.unmap_mmio(start, COUNT)
        .expect("failed to unmap test mmio run");
    assert!(vmem.mmio_page_tables.is_empty(), "unmapping retained mmio tables");
    for index in [0, 1, COUNT - 1] {
        assert!(
            !vmem
                .pgdir
                .read_pde(page_table_of(page(index)))
                .expect("missing test PDE")
                .is_present(),
            "unmapping retained an mmio directory entry"
        );
    }
    #[cfg(target_arch = "x86_64")]
    assert_eq!(hardware_user_page(&vmem, start), None, "hardware page table maps the mmio page");

    info!("passed: test_map_mmio_across_page_tables");
    true
}

/// Rejects mappings of the MMIO window that do not lie entirely in it, and user pages in it.
fn test_mmio_window_is_apart(root: &Vmem) -> bool {
    // SAFETY: the memory managers are initialized and these tests run sequentially.
    let pgdir_page: KernelPage = unsafe { VirtMemoryManager::get_mut() }
        .alloc_kpage(true)
        .expect("failed to allocate test page directory");
    let mut vmem: Vmem = Vmem::clone(root, pgdir_page).expect("failed to clone root address space");
    let below: PageAligned<VirtualAddress> =
        PageAligned::from_raw_value(USER_MMIO_BASE_RAW - mem::PAGE_SIZE)
            .expect("invalid test address");
    let last: PageAligned<VirtualAddress> =
        PageAligned::from_raw_value(USER_MMIO_END_RAW - mem::PAGE_SIZE)
            .expect("invalid test address");

    for (vaddr, count) in [(below, 1), (below, 2), (last, 2), (mmio_page(0), 0)] {
        let error: Error = vmem
            .map_mmio(
                vaddr,
                test_mmio_frame(),
                count,
                AccessPermission::RDONLY,
                MmioCachePolicy::UNCACHEABLE,
            )
            .expect_err("a mapping that is not entirely in the mmio window must fail");
        assert_eq!(error.code, ErrorCode::BadAddress, "unexpected mmio mapping error");
    }

    // SAFETY: the physical memory manager is initialized and access is exclusive.
    let owner: UserFrame = unsafe { PhysMemoryManager::get_mut() }
        .alloc_user_frame()
        .expect("failed to allocate test user frame");
    for vaddr in [mmio_page(0), last] {
        let error: Error = vmem
            .map(owner.share().expect("failed to share test frame"), vaddr, AccessPermission::RDWR)
            .expect_err("a user page in the mmio window must be rejected");
        assert_eq!(error.code, ErrorCode::BadAddress, "unexpected user mapping error");
    }
    assert_eq!(
        owner.refcount().expect("failed to read frame refcount"),
        1,
        "failed mapping retained the frame"
    );
    let error: Error = vmem
        .check_unmapped_user_range(below, 2)
        .expect_err("a user range that reaches the mmio window must be rejected");
    assert_eq!(error.code, ErrorCode::BadAddress, "unexpected user range error");

    assert!(vmem.mmio_page_tables.is_empty(), "failed mappings retained an mmio table");
    assert!(vmem.user_page_tables.is_empty(), "failed mappings retained a user table");
    info!("passed: test_mmio_window_is_apart");
    true
}

/// Fails to map a run of the MMIO window that collides with a mapped page in its second page table,
/// and checks that the pages and the page table mapped before the collision are rolled back.
fn test_map_mmio_rolls_back(root: &Vmem) -> bool {
    // SAFETY: the memory managers are initialized and these tests run sequentially.
    let pgdir_page: KernelPage = unsafe { VirtMemoryManager::get_mut() }
        .alloc_kpage(true)
        .expect("failed to allocate test page directory");
    let mut vmem: Vmem = Vmem::clone(root, pgdir_page).expect("failed to clone root address space");
    let busy: PageAligned<VirtualAddress> = mmio_page(mem::PGTAB_SIZE);
    vmem.map_mmio(
        busy,
        test_mmio_frame(),
        1,
        AccessPermission::RDONLY,
        MmioCachePolicy::WRITE_BACK,
    )
    .expect("failed to map test mmio page");
    let busy_pte: PteWord = vmem
        .find_mmio_pte(busy)
        .expect("missing busy mmio page")
        .into_raw_value();
    let write_back: PageTableEntryFlags = PageTableEntryFlags::new(
        PresentFlag::Present,
        ReadWriteFlag::ReadOnly,
        UserSupervisorFlag::User,
        PageWriteThroughFlag::NotWriteThrough,
        PageCacheDisableFlag::CacheEnabled,
        AccessedFlag::NotAccessed,
        DirtyFlag::NotDirty,
    );
    assert_eq!(
        busy_pte,
        PageTableEntry::new(write_back, test_mmio_frame().into_frame_number()).into_raw_value(),
        "wrong write-back mmio entry"
    );
    #[cfg(target_arch = "x86_64")]
    {
        assert_eq!(
            hardware_user_page(&vmem, busy),
            Some((test_mmio_frame().into_raw_value(), false)),
            "hardware page table does not map the busy page"
        );
        assert_eq!(
            hardware_user_page_cache(&vmem, busy),
            Some((false, false)),
            "hardware page table does not map the busy page write-back"
        );
    }

    // The run fills the last two pages of the first table, and then reaches the busy page.
    let start: PageAligned<VirtualAddress> = mmio_page(mem::PGTAB_SIZE - 2 * mem::PAGE_SIZE);
    let error: Error = vmem
        .map_mmio(start, test_mmio_frame(), 4, AccessPermission::RDWR, MmioCachePolicy::UNCACHEABLE)
        .expect_err("mapping a run over a mapped page must fail");
    assert_eq!(error.code, ErrorCode::ResourceBusy, "unexpected mapping error");
    assert_eq!(vmem.mmio_page_tables.len(), 1, "failed mapping retained a new mmio table");
    assert!(
        !vmem
            .pgdir
            .read_pde(page_table_of(start))
            .expect("missing test PDE")
            .is_present(),
        "failed mapping retained a directory entry"
    );
    assert_eq!(
        vmem.find_mmio_pte(busy)
            .expect("failed mapping unmapped the busy page")
            .into_raw_value(),
        busy_pte,
        "failed mapping changed the busy page"
    );

    // Unmapping a range skips the pages that are not mapped.
    vmem.unmap_mmio(start, 4)
        .expect("failed to unmap test mmio range");
    assert!(vmem.mmio_page_tables.is_empty(), "unmapping retained an mmio table");
    info!("passed: test_map_mmio_rolls_back");
    true
}

/// Runs the virtual address space mapping regression tests.
pub fn test(root: &Vmem) -> bool {
    let mut passed: bool = true;
    passed &= test_unmap_directory_error(root);
    passed &= test_unmap_user_pages(root);
    passed &= run_test!(test_map_kpage_bad_directory_new_table);
    passed &= run_test!(test_map_kpage_bad_directory_existing_table);
    passed &= test_map_kpage_success(root);
    passed &= test_map_user_pages(root);
    passed &= test_copy_to_user_checks_destination(root);
    passed &= test_map_range_across_page_tables(root);
    passed &= test_map_range_rolls_back(root);
    passed &= test_map_mmio_across_page_tables(root);
    passed &= test_mmio_window_is_apart(root);
    passed &= test_map_mmio_rolls_back(root);
    passed
}

impl Vmem {
    ///
    /// # Description
    ///
    /// Reads the entry that maps a kernel page in the shared kernel page tables. In-kernel tests use
    /// it to check the access permissions of kernel pages.
    ///
    /// # Parameters
    ///
    /// - `vaddr`: Virtual address of the target kernel page.
    ///
    /// # Returns
    ///
    /// A decoded copy of the page table entry, or [`None`] if no kernel page table covers `vaddr`.
    ///
    pub(crate) fn find_kernel_pte(
        &self,
        vaddr: PageAligned<VirtualAddress>,
    ) -> Option<PageTableEntry> {
        let pt_vaddr: PageTableAddress = PageTableAddress::new(
            PageTableAligned::from_raw_value(::sys::mm::align_down(
                vaddr.into_raw_value(),
                PGTAB_ALIGNMENT,
            ))
            .ok()?,
        );
        let pde: PageDirectoryEntry = self.pgdir.read_pde(pt_vaddr)?;
        if !pde.is_present() {
            return None;
        }
        let pgtab_addr: FrameAddress = FrameAddress::from_frame_number(pde.frame_number()).ok()?;
        self.kernel_page_tables
            .iter()
            .find(|entry| entry.borrow().1.physical_address().ok() == Some(pgtab_addr))
            .and_then(|entry| entry.borrow().1.read_pte_at(PageAddress::new(vaddr)))
    }

    ///
    /// # Description
    ///
    /// Reads the entry that maps a page of the MMIO window. In-kernel tests use it to check how the
    /// pages of the window are mapped.
    ///
    /// # Parameters
    ///
    /// - `vaddr`: Virtual address of the target page.
    ///
    /// # Returns
    ///
    /// A decoded copy of the page table entry, or [`None`] if the page is not mapped.
    ///
    pub(crate) fn find_mmio_pte(
        &self,
        vaddr: PageAligned<VirtualAddress>,
    ) -> Option<PageTableEntry> {
        let pt_vaddr: PageTableAddress = PageTableAddress::new(
            PageTableAligned::from_raw_value(::sys::mm::align_down(
                vaddr.into_raw_value(),
                PGTAB_ALIGNMENT,
            ))
            .ok()?,
        );
        self.mmio_page_tables
            .iter()
            .find(|(addr, _)| *addr == pt_vaddr)
            .and_then(|(_, page_table)| page_table.read_pte_at(PageAddress::new(vaddr)))
    }
}
