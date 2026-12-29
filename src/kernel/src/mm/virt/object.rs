// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Memory objects.
//!
//! A memory object holds the frames of a range of memory that several processes may map, such as a
//! POSIX shared-memory object. The process that creates an object owns it: only that process may
//! resize it, grant processes the right to map it, and destroy it. The owner and the processes that
//! hold a grant map the pages of the object: shared, so that the pages write the frames of the
//! object in place, or private, so that they copy them on write.
//!
//! An object holds a reference to each of its frames, and so does each page that maps one, so a
//! frame outlives the object, or leaves it when the object shrinks, until its last page is unmapped.
//! An object gets the zeroed frame of a page when the page is first mapped. Its frames are indexed
//! in kernel pages, as the kernel heap cannot hold large arrays: a root page holds the frames of the
//! leaf pages, and each leaf page holds those of [`INDEX_ENTRIES`] pages of the object. A page
//! without a frame reads as zeros, so an object could also back a file filled on demand.

//==================================================================================================
// Modules
//==================================================================================================

#[cfg(feature = "test")]
pub(super) mod test;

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
            KernelFrame,
            PhysMemoryManager,
            UserFrame,
        },
        try_box,
        virt::{
            memset,
            Vmem,
        },
    },
};
use ::alloc::boxed::Box;
use ::arch::mem::PAGE_SIZE;
use ::config::memory_layout::USER_MMAP_SIZE;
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

/// Maximum number of memory objects that may exist at the same time.
pub const MEMORY_OBJECTS_MAX: usize = 128;

/// Maximum size of a memory object, in bytes: the size of the region where processes map memory.
pub const MEMORY_OBJECT_SIZE_MAX: usize = USER_MMAP_SIZE;

/// Number of entries of an index page.
const INDEX_ENTRIES: usize = PAGE_SIZE / ::core::mem::size_of::<u32>();

// The frame index covers the largest memory object.
::static_assert::assert_eq!(
    MEMORY_OBJECT_SIZE_MAX.div_ceil(PAGE_SIZE) <= INDEX_ENTRIES * INDEX_ENTRIES
);

//==================================================================================================
// Frame Index
//==================================================================================================

/// Encodes a frame as an entry of an index page: its frame number plus one, as zero means none.
fn encode(frame: FrameAddress) -> Result<u32, Error> {
    u32::try_from(frame.into_raw_value() / PAGE_SIZE)
        .ok()
        .and_then(|number: u32| number.checked_add(1))
        .ok_or_else(|| index_error("frame number does not fit in an index entry"))
}

/// Decodes an entry of an index page into the frame that it holds, if any.
fn decode(entry: u32) -> Option<FrameAddress> {
    let number: usize = usize::try_from(entry.checked_sub(1)?).ok()?;
    FrameAddress::from_raw_value(number.checked_mul(PAGE_SIZE)?).ok()
}

/// Returns the entries of the index page that `entry` holds, if it holds one.
///
/// # Safety
///
/// The index page must be live and owned by the caller, which may hold no other reference to its
/// entries. Index pages are kernel frames, which are identity-mapped in every address space.
unsafe fn entries<'a>(entry: u32) -> Option<&'a mut [u32]> {
    let page: FrameAddress = decode(entry)?;
    // SAFETY: the page is a live kernel frame that holds `INDEX_ENTRIES` entries.
    Some(unsafe {
        ::core::slice::from_raw_parts_mut(page.into_raw_value() as *mut u32, INDEX_ENTRIES)
    })
}

/// Fills `entry` with a zeroed index page, if it holds none.
fn fill_index_page(entry: &mut u32) -> Result<(), Error> {
    if *entry == 0 {
        // SAFETY: the kernel is single-threaded and runs with interrupts disabled.
        let mut page: KernelFrame = unsafe { PhysMemoryManager::get_mut() }.alloc_kernel_frame()?;
        page.clear()?;
        *entry = encode(page.base())?;
        page.leak();
    }
    Ok(())
}

/// Frees the index page that `entry` holds, if any.
fn free_index_page(entry: &mut u32) {
    if let Some(page) = decode(*entry) {
        // SAFETY: the index owns the page, which `fill_index_page()` leaked.
        drop(unsafe { KernelFrame::from_leaked(page) });
    }
    *entry = 0;
}

/// Builds the error of a frame index.
fn index_error(reason: &'static str) -> Error {
    error!("{reason}");
    Error::new(ErrorCode::ValueOutOfRange, reason)
}

/// Frame index of a memory object, which holds a reference to the frame of each page that has one.
struct FrameIndex {
    /// Entry that holds the root page, if any.
    root: u32,
}

impl FrameIndex {
    /// Returns the frame of page `page`, if it has one.
    fn get(&self, page: usize) -> Option<FrameAddress> {
        // SAFETY: the index owns its pages, and no reference to their entries outlives this call.
        let root: &[u32] = unsafe { entries(self.root) }?;
        let leaf: &[u32] = unsafe { entries(*root.get(page / INDEX_ENTRIES)?) }?;
        decode(leaf[page % INDEX_ENTRIES])
    }

    /// Returns the number of frames, index pages included, that giving a frame to each of `npages`
    /// pages from page `offset` on allocates.
    fn missing(&self, offset: usize, npages: usize) -> usize {
        let end: usize = offset.saturating_add(npages);
        // SAFETY: the index owns its pages, and no reference to their entries outlives this call.
        let root: Option<&[u32]> = unsafe { entries(self.root) }.map(|root| &*root);
        let mut count: usize = usize::from(root.is_none());
        let mut first: usize = offset;
        while first < end {
            let last: usize = end.min((first / INDEX_ENTRIES + 1) * INDEX_ENTRIES);
            // SAFETY: as above, for the leaf page, which differs from the root page.
            let leaf: Option<&mut [u32]> =
                root.and_then(|root| unsafe { entries(*root.get(first / INDEX_ENTRIES)?) });
            count += match leaf {
                Some(leaf) => (first..last)
                    .filter(|page| leaf[page % INDEX_ENTRIES] == 0)
                    .count(),
                None => 1 + last - first,
            };
            first = last;
        }
        count
    }

    /// Returns the frame of page `page`, giving it a zeroed frame that `alloc` allocates if it has
    /// none. Index pages are kernel frames, which the watermark of user frames does not cover, so
    /// they are allocated before the frame of the page, whose allocation then accounts for them, and
    /// a failed call frees the index pages that it allocated.
    fn get_or_alloc(
        &mut self,
        page: usize,
        alloc: impl FnOnce() -> Result<UserFrame, Error>,
    ) -> Result<FrameAddress, Error> {
        let had_root: bool = self.root != 0;
        let had_leaf: bool = self.leaf_slot(page).is_some_and(|slot| *slot != 0);
        let frame: Result<FrameAddress, Error> = self.fill(page, alloc);
        if frame.is_err() {
            // The index pages that the call allocated hold no frame.
            if let Some(slot) = self.leaf_slot(page).filter(|_| !had_leaf) {
                free_index_page(slot);
            }
            if !had_root {
                free_index_page(&mut self.root);
            }
        }
        frame
    }

    /// Returns the entry of the root page that holds the leaf page of page `page`, if the index has
    /// a root page.
    fn leaf_slot(&mut self, page: usize) -> Option<&mut u32> {
        // SAFETY: the index owns its pages, and the entry lives no longer than the borrow of the
        // index.
        unsafe { entries(self.root) }.and_then(|root| root.get_mut(page / INDEX_ENTRIES))
    }

    /// Fills the index pages of page `page`, and the entry of the page with a zeroed frame that
    /// `alloc` allocates if it holds none, and returns the frame of the page.
    fn fill(
        &mut self,
        page: usize,
        alloc: impl FnOnce() -> Result<UserFrame, Error>,
    ) -> Result<FrameAddress, Error> {
        fill_index_page(&mut self.root)?;
        let slot: &mut u32 = self
            .leaf_slot(page)
            .ok_or_else(|| index_error("page lies past the frame index"))?;
        fill_index_page(slot)?;
        // SAFETY: the index owns the leaf page, which differs from the root page, and no reference
        // to its entries outlives this call.
        let leaf: &mut [u32] =
            unsafe { entries(*slot) }.ok_or_else(|| index_error("missing leaf page"))?;
        let entry: &mut u32 = &mut leaf[page % INDEX_ENTRIES];
        if let Some(frame) = decode(*entry) {
            return Ok(frame);
        }
        let frame: UserFrame = alloc()?;
        memset(frame.address().into_raw_value() as *mut u8, 0, PAGE_SIZE)?;
        *entry = encode(frame.address())?;
        Ok(frame.leak())
    }

    /// Releases the frames of pages `npages` and up, and the index pages that no page below needs.
    fn truncate(&mut self, npages: usize) {
        // SAFETY: the index owns its pages, and no reference to their entries outlives this call.
        if let Some(root) = unsafe { entries(self.root) } {
            let first_leaf: usize = npages / INDEX_ENTRIES;
            for (index, slot) in root.iter_mut().enumerate().skip(first_leaf) {
                // The leaf of page `npages` keeps the entries of the pages below it.
                let first: usize = if index == first_leaf {
                    npages % INDEX_ENTRIES
                } else {
                    0
                };
                // SAFETY: as above, for the leaf page, which differs from the root page.
                if let Some(leaf) = unsafe { entries(*slot) } {
                    for entry in leaf.iter_mut().skip(first) {
                        // Release the reference of the index.
                        drop(decode(*entry).map(UserFrame::new));
                        *entry = 0;
                    }
                }
                if first == 0 {
                    free_index_page(slot);
                }
            }
        }
        if npages == 0 {
            free_index_page(&mut self.root);
        }
    }
}

impl Drop for FrameIndex {
    fn drop(&mut self) {
        self.truncate(0);
    }
}

//==================================================================================================
// Memory Object
//==================================================================================================

/// Grants for a memory object, in a kernel page once the owner gives one, as the kernel heap cannot
/// hold one for each process that may exist. Each entry of the page holds the identifier of a
/// process plus one, shifted left by one, with the lowest bit set if the grant is writable; a free
/// entry holds zero.
struct Grants {
    /// Entry that holds the page, if any (see [`fill_index_page()`]).
    page: u32,
}

// A grant page holds a grant for each process that may exist.
::static_assert::assert_eq!(::config::kernel::MAX_PROCESSES <= INDEX_ENTRIES);

impl Grants {
    /// Returns the key of the entry of the grant of process `pid`.
    fn key(pid: ProcessIdentifier) -> Option<u32> {
        let key: u32 = u32::try_from(i32::from(pid)).ok()?.checked_add(1)?;
        (key <= u32::MAX >> 1).then_some(key)
    }

    /// Returns whether process `pid` holds a writable grant, if it holds one.
    fn get(&self, pid: ProcessIdentifier) -> Option<bool> {
        let key: u32 = Self::key(pid)?;
        // SAFETY: the grants own their page, and no reference to its entries outlives this call.
        let entries: &[u32] = unsafe { entries(self.page) }?;
        entries
            .iter()
            .find(|entry| **entry >> 1 == key)
            .map(|entry| entry & 1 != 0)
    }

    /// Grants process `pid` the right to map the object, writable if `writable` is set. A process
    /// that holds a grant already keeps the broader of the two.
    fn insert(&mut self, pid: ProcessIdentifier, writable: bool) -> Result<(), Error> {
        let key: u32 = Self::key(pid).ok_or_else(|| index_error("invalid process identifier"))?;
        // The page counts against the kernel watermark, as the frames of user pages do.
        if self.page == 0 {
            PhysMemoryManager::check_user_watermark(1)?;
        }
        fill_index_page(&mut self.page)?;
        // SAFETY: the grants own their page, and no reference to its entries outlives this call.
        let entries: &mut [u32] =
            unsafe { entries(self.page) }.ok_or_else(|| index_error("missing grant page"))?;
        let index: usize = entries
            .iter()
            .position(|entry| *entry >> 1 == key)
            .or_else(|| entries.iter().position(|entry| *entry == 0))
            .ok_or_else(|| index_error("grant page is full"))?;
        entries[index] |= key << 1 | u32::from(writable);
        Ok(())
    }

    /// Drops the grant of process `pid`, if it holds one.
    fn remove(&mut self, pid: ProcessIdentifier) {
        // SAFETY: the grants own their page, and no reference to its entries outlives this call.
        if let (Some(key), Some(entries)) = (Self::key(pid), unsafe { entries(self.page) }) {
            for entry in entries.iter_mut().filter(|entry| **entry >> 1 == key) {
                *entry = 0;
            }
        }
    }
}

impl Drop for Grants {
    fn drop(&mut self) {
        free_index_page(&mut self.page);
    }
}

/// Memory object.
struct MemoryObject {
    /// Identifier of the object.
    id: MemoryObjectIdentifier,
    /// Process that owns the object.
    owner: ProcessIdentifier,
    /// Size of the object, in bytes.
    size: usize,
    /// Frames of the object.
    index: FrameIndex,
    /// Grants for the object.
    grants: Grants,
}

impl MemoryObject {
    /// Sets the size of the object (see [`MemoryObjectTable::resize()`]).
    fn resize(&mut self, size: usize) -> Result<(), Error> {
        // Zero the bytes of the last page that the object keeps past the smaller of its old and new
        // sizes, which a mapping may have written, as the object reads as zeros past its size.
        let boundary: usize = self.size.min(size);
        let offset: usize = boundary % PAGE_SIZE;
        if let Some(frame) = self.index.get(boundary / PAGE_SIZE).filter(|_| offset != 0) {
            memset((frame.into_raw_value() + offset) as *mut u8, 0, PAGE_SIZE - offset)?;
        }
        self.index.truncate(size.div_ceil(PAGE_SIZE));
        self.size = size;
        Ok(())
    }

    /// Maps page `page` of the object at `vaddr`, in place or copy-on-write.
    fn map_page(
        &mut self,
        vmem: &mut Vmem,
        page: usize,
        vaddr: PageAligned<VirtualAddress>,
        access: AccessPermission,
        in_place: bool,
    ) -> Result<(), Error> {
        // SAFETY: the kernel is single-threaded and runs with interrupts disabled.
        let alloc = || unsafe { PhysMemoryManager::get_mut() }.alloc_user_frame();
        let frame: FrameAddress = self.index.get_or_alloc(page, alloc)?;
        // Take a reference for the page, without releasing that of the object.
        let reference: UserFrame = ManuallyDrop::new(UserFrame::new(frame)).share()?;
        if in_place {
            return vmem.map_shared(reference, vaddr, access);
        }
        vmem.map(reference, vaddr, access)?;
        if access.is_writable() {
            if let Err(error) = vmem.mark_user_page_cow(vaddr) {
                // Unmapping the page releases its reference.
                if let Err(e) = vmem.unmap(vaddr) {
                    warn!("map_page(): rollback unmap failed (vaddr={vaddr:?}, error={e:?})");
                }
                return Err(error);
            }
        }
        Ok(())
    }
}

//==================================================================================================
// Memory Object Table
//==================================================================================================

///
/// # Description
///
/// Table of the memory objects of the system (see the module documentation).
///
pub struct MemoryObjectTable {
    /// Memory objects, each on the kernel heap, so that the table stays small.
    objects: [Option<Box<MemoryObject>>; MEMORY_OBJECTS_MAX],
    /// Raw value of the identifier of the next memory object.
    next: u32,
}

impl MemoryObjectTable {
    /// Creates an empty table of memory objects.
    pub const fn new() -> Self {
        Self {
            objects: [const { None }; MEMORY_OBJECTS_MAX],
            next: 1,
        }
    }

    ///
    /// # Description
    ///
    /// Creates an empty memory object, owned by process `owner`, and returns its identifier.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::FileTableOVerflow`]: [`MEMORY_OBJECTS_MAX`] objects exist.
    /// - [`ErrorCode::OutOfMemory`]: The kernel heap cannot hold the object.
    ///
    pub fn create(&mut self, owner: ProcessIdentifier) -> Result<MemoryObjectIdentifier, Error> {
        let Some(index) = self.objects.iter().position(Option::is_none) else {
            let reason: &str = "too many memory objects";
            error!("{reason} (owner={owner:?})");
            return Err(Error::new(ErrorCode::FileTableOVerflow, reason));
        };
        // Skip zero, and the identifiers of live objects if the counter wrapped around.
        let mut id: MemoryObjectIdentifier = MemoryObjectIdentifier::new(self.next);
        while id.raw() == 0 || self.objects.iter().flatten().any(|object| object.id == id) {
            id = MemoryObjectIdentifier::new(id.raw().wrapping_add(1));
        }
        self.objects[index] = Some(try_box(MemoryObject {
            id,
            owner,
            size: 0,
            index: FrameIndex { root: 0 },
            grants: Grants { page: 0 },
        })?);
        self.next = id.raw().wrapping_add(1);
        Ok(id)
    }

    ///
    /// # Description
    ///
    /// Sets the size of a memory object, which `caller` must own. The object reads as zeros past
    /// its size: its frames wholly past the new size leave it, and the bytes of its last page past
    /// the smaller of its old and new sizes are zeroed. The pages that map the frames that leave the
    /// object keep them. The object gets the frames of new pages only when they are mapped.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::FileTooLarge`]: `size` exceeds [`MEMORY_OBJECT_SIZE_MAX`].
    /// - [`ErrorCode::NoSuchEntry`]: No object has the identifier `id`.
    /// - [`ErrorCode::OperationNotPermitted`]: `caller` does not own the object.
    ///
    pub fn resize(
        &mut self,
        caller: ProcessIdentifier,
        id: MemoryObjectIdentifier,
        size: usize,
    ) -> Result<(), Error> {
        if size > MEMORY_OBJECT_SIZE_MAX {
            let reason: &str = "memory object size is too large";
            error!("{reason} (id={id:?}, size={size})");
            return Err(Error::new(ErrorCode::FileTooLarge, reason));
        }
        self.find(id, Some(caller))?.resize(size)
    }

    ///
    /// # Description
    ///
    /// Grants process `pid` the right to map a memory object, which `caller` must own (see
    /// [`Self::map()`]). A writable grant lets the process map the object shared and writable. A
    /// process that already holds a grant for the object keeps the broader of the two. The grant
    /// lasts until the object is destroyed, or the process is released.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::InvalidArgument`]: `access` is not readable.
    /// - [`ErrorCode::NoSuchEntry`]: No object has the identifier `id`.
    /// - [`ErrorCode::OperationNotPermitted`]: `caller` does not own the object.
    /// - [`ErrorCode::OutOfMemory`]: Memory is short.
    ///
    pub fn grant(
        &mut self,
        caller: ProcessIdentifier,
        id: MemoryObjectIdentifier,
        pid: ProcessIdentifier,
        access: AccessPermission,
    ) -> Result<(), Error> {
        if !access.is_readable() {
            let reason: &str = "grant is not readable";
            error!("{reason} (id={id:?}, pid={pid:?}, access={access:?})");
            return Err(Error::new(ErrorCode::InvalidArgument, reason));
        }
        self.find(id, Some(caller))?
            .grants
            .insert(pid, access.is_writable())
    }

    ///
    /// # Description
    ///
    /// Maps `npages` pages of a memory object, from page `offset` on, at `vaddr` in `vmem`, for
    /// `caller`, which must own the object or hold a grant for it. The object gets a zeroed frame
    /// for each page that has none yet, and each mapped page takes a reference to its frame.
    ///
    /// A shared mapping of the owner, or of a process with a writable grant, maps the frames as
    /// shared pages (see [`Vmem::map_shared()`]), which write the frames of the object in place,
    /// also when their protection changes or the process forks. Any other mapping maps them as
    /// private pages, which see the writes of the shared ones until they are written: a writable
    /// one is copy-on-write, and a read-only one becomes so if its protection changes, as the
    /// object holds a reference to its frame. So no process with a read-only grant ever writes the
    /// frames of the object. A mapping that fails maps no page, and the object keeps the zeroed
    /// frames that it got.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::NoSuchEntry`]: No object has the identifier `id`.
    /// - [`ErrorCode::OperationNotPermitted`]: `caller` neither owns the object nor holds a grant
    ///   for it.
    /// - [`ErrorCode::PermissionDenied`]: The mapping is shared and writable, and the grant of
    ///   `caller` is read-only.
    /// - [`ErrorCode::InvalidArgument`]: `npages` is zero.
    /// - [`ErrorCode::NoSuchDeviceOrAddress`]: The pages extend past the last page of the object.
    /// - [`ErrorCode::BadAddress`]: The mapping does not lie in user space, outside the MMIO window.
    /// - [`ErrorCode::ResourceBusy`]: A page of the mapping is already mapped.
    /// - [`ErrorCode::OutOfMemory`]: Memory is short, or a frame can take no reference more.
    ///
    #[allow(clippy::too_many_arguments)]
    pub fn map(
        &mut self,
        caller: ProcessIdentifier,
        vmem: &mut Vmem,
        id: MemoryObjectIdentifier,
        offset: usize,
        npages: usize,
        vaddr: PageAligned<VirtualAddress>,
        access: AccessPermission,
        shared: bool,
    ) -> Result<(), Error> {
        let object: &mut MemoryObject = self.find(id, None)?;
        // The owner may map the object as if it held a writable grant.
        let writable: Option<bool> = match object.owner == caller {
            true => Some(true),
            false => object.grants.get(caller),
        };
        let reason: Option<(ErrorCode, &str)> = match writable {
            None => Some((ErrorCode::OperationNotPermitted, "process may not map object")),
            Some(false) if shared && access.is_writable() => {
                Some((ErrorCode::PermissionDenied, "process holds a read-only grant"))
            },
            _ if npages == 0 => Some((ErrorCode::InvalidArgument, "zero page count")),
            _ if offset
                .checked_add(npages)
                .is_none_or(|end: usize| end > object.size.div_ceil(PAGE_SIZE)) =>
            {
                Some((ErrorCode::NoSuchDeviceOrAddress, "pages extend past the end of object"))
            },
            _ => None,
        };
        if let Some((code, reason)) = reason {
            error!("{reason} (id={id:?}, caller={caller:?}, offset={offset}, npages={npages})");
            return Err(Error::new(code, reason));
        }
        // The frames that the mapping allocates, for page tables, index pages, and pages that have no
        // frame yet, count against the kernel watermark, as the frames of other user pages do.
        let tables: usize = vmem.check_unmapped_user_range(vaddr, npages)?;
        PhysMemoryManager::check_user_watermark(tables + object.index.missing(offset, npages))?;

        let in_place: bool = shared && writable == Some(true);
        for index in 0..npages {
            let mapped: Result<(), Error> =
                PageAligned::from_raw_value(vaddr.into_raw_value() + index * PAGE_SIZE)
                    .and_then(|page| object.map_page(vmem, offset + index, page, access, in_place));
            if let Err(error) = mapped {
                // Unmapping the pages releases their references.
                vmem.unmap_range(vaddr, index);
                return Err(error);
            }
        }
        Ok(())
    }

    ///
    /// # Description
    ///
    /// Destroys a memory object, which `caller` must own. The object releases its frames, which the
    /// pages that map them keep, and the grants for it end.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::NoSuchEntry`]: No object has the identifier `id`.
    /// - [`ErrorCode::OperationNotPermitted`]: `caller` does not own the object.
    ///
    pub fn destroy(
        &mut self,
        caller: ProcessIdentifier,
        id: MemoryObjectIdentifier,
    ) -> Result<(), Error> {
        self.find(id, Some(caller))?;
        for slot in self.objects.iter_mut() {
            if slot.as_ref().is_some_and(|object| object.id == id) {
                *slot = None;
            }
        }
        Ok(())
    }

    /// Releases what process `pid`, which is gone, holds: its objects, which are destroyed, and its
    /// grants.
    pub fn release_process(&mut self, pid: ProcessIdentifier) {
        for slot in self.objects.iter_mut() {
            match slot {
                Some(object) if object.owner == pid => *slot = None,
                Some(object) => object.grants.remove(pid),
                None => {},
            }
        }
    }

    /// Returns the memory object `id`, which `owner` must own, if given.
    fn find(
        &mut self,
        id: MemoryObjectIdentifier,
        owner: Option<ProcessIdentifier>,
    ) -> Result<&mut MemoryObject, Error> {
        let Some(object) = self
            .objects
            .iter_mut()
            .flatten()
            .find(|object| object.id == id)
        else {
            let reason: &str = "no such memory object";
            error!("{reason} (id={id:?})");
            return Err(Error::new(ErrorCode::NoSuchEntry, reason));
        };
        if let Some(caller) = owner.filter(|caller| object.owner != *caller) {
            let reason: &str = "process does not own memory object";
            error!("{reason} (id={id:?}, caller={caller:?})");
            return Err(Error::new(ErrorCode::OperationNotPermitted, reason));
        }
        Ok(&mut **object)
    }
}
