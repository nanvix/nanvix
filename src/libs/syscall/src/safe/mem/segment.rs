// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//===================================================================================================

use crate::sys::mman::segments::split_capacities;
use ::arch::mem::{
    PAGE_ALIGNMENT,
    PAGE_SIZE,
};
use ::core::{
    mem::ManuallyDrop,
    ptr,
};
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    kcall,
    kcall::mm::{
        __kcall_memory_object_map,
        __kcall_mmap,
        __kcall_mmap_shared,
        __kcall_mprotect,
        __kcall_munmap_range,
    },
    mm::{
        AccessPermission,
        Address,
        MemoryObjectIdentifier,
        VirtualAddress,
    },
    pm::ProcessIdentifier,
};

//==================================================================================================
// MemorySegment
//==================================================================================================

///
/// # Description
///
/// A structure that represents a memory segment.
///
#[derive(Debug)]
pub struct MemorySegment {
    /// Base address.
    base: VirtualAddress,
    /// Capacity of the segment.
    capacity: usize,
    /// Access permissions of the pages of the segment.
    access: AccessPermission,
    /// Whether the pages of the segment are shared rather than private (see [`Self::map`]).
    shared: bool,
    /// Whether the pages of the segment may become writable: the shared pages of a shared-memory
    /// object that the process may not write may not (see [`Self::map_object`]).
    may_write: bool,
}

impl MemorySegment {
    ///
    /// # Description
    ///
    /// Creates a new memory segment.
    ///
    /// # Parameters
    ///
    /// - `base`: Base address of the segment.
    /// - `capacity`: Capacity of the segment in bytes.
    /// - `access`: Access permissions for the segment.
    ///
    /// # Returns
    ///
    /// On success, this function returns a `MemorySegment` with the specified base address and capacity.
    /// On failure, it returns an `Error` indicating the reason for the failure.
    ///
    pub fn new(
        base: VirtualAddress,
        capacity: usize,
        access: AccessPermission,
    ) -> Result<Self, Error> {
        Self::map(base, capacity, access, false)
    }

    ///
    /// # Description
    ///
    /// Creates a new memory segment of private or shared pages. A write to a shared page is visible
    /// at once to every process that maps it: the pages stay shared with the children of `fork()`,
    /// instead of being copied on write, also when their protection changes.
    ///
    /// # Parameters
    ///
    /// - `base`: Base address of the segment.
    /// - `capacity`: Capacity of the segment in bytes.
    /// - `access`: Access permissions for the segment.
    /// - `shared`: Whether the pages of the segment are shared rather than private.
    ///
    /// # Returns
    ///
    /// On success, this function returns a `MemorySegment` with the specified base address and capacity.
    /// On failure, it returns an `Error` indicating the reason for the failure.
    ///
    pub fn map(
        base: VirtualAddress,
        capacity: usize,
        access: AccessPermission,
        shared: bool,
    ) -> Result<Self, Error> {
        ::syslog::trace!(
            "map(): base={:#x?}, capacity={:?}, access={:?}, shared={:?}",
            base.into_raw_value(),
            capacity,
            access,
            shared
        );

        // Check if base address is not page-aligned.
        if !base.is_aligned(PAGE_ALIGNMENT) {
            let reason: &str = "unaligned base address";
            ::syslog::warn!("map(): {}", reason);
            return Err(Error::new(ErrorCode::BadAddress, reason));
        }

        // Check if capacity is zero.
        if capacity == 0 {
            let reason: &str = "zero capacity";
            ::syslog::warn!("map(): {}", reason);
            return Err(Error::new(ErrorCode::BadAddress, reason));
        }

        // Check if capacity is page-aligned.
        if !capacity.is_multiple_of(PAGE_SIZE) {
            let reason: &str = "unaligned capacity";
            ::syslog::warn!("map(): {}", reason);
            return Err(Error::new(ErrorCode::BadAddress, reason));
        }

        // Resolve the owning pid. The kernel rejects an mmap whose target pid differs from the
        // calling process (its memory-management capability check), so the mapping must name the
        // current process. The cached getpid() is correct here: CACHED_PID is a single per-image
        // instance, and every fork path invalidates it, so a forked child re-resolves to its own
        // identity before mapping.
        let pid: ProcessIdentifier = kcall::pm::getpid()?;

        map_range(
            pid,
            base,
            VirtualAddress::from_raw_value(base.into_raw_value() + capacity),
            access,
            shared,
        )?;

        Ok(MemorySegment {
            base,
            capacity,
            access,
            shared,
            may_write: true,
        })
    }

    ///
    /// # Description
    ///
    /// Creates a memory segment that maps pages of a memory object, from page `first` on, shared or
    /// private (see [`Self::map`]), with a kernel call. The memory object holds the memory of a
    /// shared-memory object, whose descriptor gave the process the right to map it.
    ///
    /// # Parameters
    ///
    /// - `base`: Base address of the segment, which is page-aligned.
    /// - `capacity`: Capacity of the segment in bytes, which is a multiple of the page size.
    /// - `access`: Access permissions for the segment.
    /// - `shared`: Whether the pages of the segment are shared rather than private.
    /// - `object`: Memory object to map.
    /// - `first`: First page of the memory object to map.
    /// - `writable`: Whether the process may write the memory object, so that shared pages may become
    ///   writable.
    ///
    /// # Returns
    ///
    /// On success, this function returns the memory segment. On failure, it returns an `Error`
    /// indicating the reason for the failure, and no page is mapped.
    ///
    pub fn map_object(
        base: VirtualAddress,
        capacity: usize,
        access: AccessPermission,
        shared: bool,
        object: MemoryObjectIdentifier,
        first: usize,
        writable: bool,
    ) -> Result<Self, Error> {
        ::syslog::trace!(
            "map_object(): base={base:?}, capacity={capacity}, access={access:?}, \
             shared={shared}, object={object:?}, first={first}"
        );
        if !base.is_aligned(PAGE_ALIGNMENT) || capacity == 0 || !capacity.is_multiple_of(PAGE_SIZE)
        {
            let reason: &str = "unaligned or empty segment";
            ::syslog::warn!("map_object(): {reason} (base={base:?}, capacity={capacity})");
            return Err(Error::new(ErrorCode::BadAddress, reason));
        }
        __kcall_memory_object_map(object, first, capacity / PAGE_SIZE, base, access, shared)?;
        Ok(MemorySegment {
            base,
            capacity,
            access,
            shared,
            may_write: !shared || writable,
        })
    }

    ///
    /// # Description
    ///
    /// Returns the base address of the memory segment.
    ///
    /// # Returns
    ///
    /// The base address of the memory segment.
    ///
    pub fn base(&self) -> VirtualAddress {
        self.base
    }

    ///
    /// # Description
    ///
    /// Returns the capacity of the memory segment.
    ///
    /// # Returns
    ///
    /// The capacity of the memory segment in bytes.
    ///
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    ///
    /// # Description
    ///
    /// Tells whether the pages of the memory segment are shared (see [`Self::map`]).
    ///
    /// # Returns
    ///
    /// `true` if the pages of the memory segment are shared, `false` if they are private.
    ///
    pub fn is_shared(&self) -> bool {
        self.shared
    }

    ///
    /// # Description
    ///
    /// Tells whether the pages of the memory segment may become writable (see [`Self::map_object`]).
    ///
    /// # Returns
    ///
    /// `false` if the segment maps shared pages of a shared-memory object that the process may not
    /// write, `true` otherwise.
    ///
    pub fn may_write(&self) -> bool {
        self.may_write
    }

    ///
    /// # Description
    ///
    /// Splits the memory segment in two at a page boundary. The segment keeps its pages below `at`,
    /// and the ownership of its other pages moves to the returned segment. No page is remapped: the
    /// pages keep their contents and protection, and each segment unmaps only its own pages when it
    /// is dropped.
    ///
    /// # Parameters
    ///
    /// - `at`: Page-aligned address that lies strictly inside the segment.
    ///
    /// # Returns
    ///
    /// On success, this function returns the memory segment that owns the pages at and above `at`.
    /// On failure, it returns an `Error` indicating the reason for the failure, and the segment is
    /// left unchanged.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::InvalidArgument`]: `at` is not page-aligned, or it does not lie strictly inside
    ///   the segment.
    ///
    pub fn split_off(&mut self, at: VirtualAddress) -> Result<MemorySegment, Error> {
        ::syslog::trace!(
            "split_off(): base={:#x?}, capacity={:?}, at={:#x?}",
            self.base.into_raw_value(),
            self.capacity,
            at.into_raw_value()
        );

        let (head, tail): (usize, usize) = match split_capacities(self.base, self.capacity, at) {
            Ok(capacities) => capacities,
            Err(error) => {
                ::syslog::warn!("split_off(): {} (at={:#x?})", error.reason, at.into_raw_value());
                return Err(error);
            },
        };

        self.capacity = head;
        Ok(MemorySegment {
            base: at,
            capacity: tail,
            access: self.access,
            shared: self.shared,
            may_write: self.may_write,
        })
    }

    ///
    /// # Description
    ///
    /// Loads data into the target memory segment.
    ///
    /// # Parameters
    ///
    /// - `offset`: Offset in the segment where the data should be loaded.
    /// - `bytes`: Slice of bytes to be loaded into the segment.
    ///
    /// # Returns
    ///
    /// On success, this function returns empty. On failure, it returns an `Error` indicating the
    /// reason for the failure.
    ///
    pub fn load(&mut self, offset: usize, bytes: &[u8]) -> Result<(), Error> {
        ::syslog::trace!(
            "load(): base={:#x?}, offset={:#x?}, bytes.len={:?}",
            self.base.into_raw_value(),
            offset,
            bytes.len()
        );
        // Check if bytes exceed capacity.
        if offset + bytes.len() > self.capacity {
            let reason: &str = "bytes exceed capacity";
            ::syslog::warn!("load(): {}", reason);
            return Err(Error::new(ErrorCode::BadAddress, reason));
        }

        // Copy data.
        // SAFETY: the following unsafe block is safe because:
        // - `src` is valid for reads of `count` bytes.
        // - `dst` is valid for writes of `count` bytes.
        // - Both `src` and `dst` are properly aligned.
        // - The region of memory beginning at `src` with a size of `count` bytes does not overlap
        //   with the region of memory beginning at `dst` with the same size.
        unsafe {
            let base_addr: usize = bytes.as_ptr() as usize;
            let src: usize = base_addr;
            let dst: usize = offset + self.base.into_raw_value();
            let count: usize = bytes.len();
            ptr::copy_nonoverlapping(src as *const u8, dst as *mut u8, count);
        }

        Ok(())
    }

    ///
    /// # Description
    ///
    /// Copies bytes of the memory segment into a buffer. The pages that hold the bytes are made
    /// readable while they are copied, if they cannot be read, which is why the segment is borrowed
    /// mutably: no other reader can restore their protection meanwhile.
    ///
    /// # Parameters
    ///
    /// - `offset`: Offset in the segment of the first byte to copy.
    /// - `bytes`: Buffer that receives the bytes.
    ///
    /// # Returns
    ///
    /// On success, this function returns empty. On failure, it returns an `Error` indicating the
    /// reason for the failure.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::BadAddress`]: The bytes do not all lie in the segment.
    /// - Any error of the kernel calls that change the protection of the pages.
    ///
    pub fn read(&mut self, offset: usize, bytes: &mut [u8]) -> Result<(), Error> {
        // Check if the bytes do not all lie in the segment.
        match offset.checked_add(bytes.len()) {
            Some(end) if end <= self.capacity => {},
            _ => {
                let reason: &str = "bytes exceed capacity";
                ::syslog::warn!("read(): {reason} (offset={offset}, len={})", bytes.len());
                return Err(Error::new(ErrorCode::BadAddress, reason));
            },
        }
        if bytes.is_empty() {
            return Ok(());
        }
        let start: usize = self.base.into_raw_value() + offset;
        let end: usize = start + bytes.len();

        // Make the pages readable while they are copied, keeping their other permissions. See map()
        // for why the cached getpid() is correct.
        let pages: (VirtualAddress, VirtualAddress) = (
            VirtualAddress::from_raw_value(::sys::mm::align_down(start, PAGE_ALIGNMENT)),
            VirtualAddress::from_raw_value(end)
                .align_up(PAGE_ALIGNMENT)
                .ok_or_else(|| Error::new(ErrorCode::BadAddress, "address overflow"))?,
        );
        let unreadable: bool = !self.access.is_readable();
        let pid: ProcessIdentifier = kcall::pm::getpid()?;
        if unreadable {
            let readable: AccessPermission = AccessPermission::try_from(
                u8::from(self.access) | u8::from(AccessPermission::RDONLY),
            )?;
            protect_range(pid, pages.0, pages.1, readable)?;
        }

        // SAFETY: the segment owns its pages, which are mapped and readable for `bytes.len()` bytes
        // from `start`, and the buffer of the caller is not one of them.
        unsafe {
            ptr::copy_nonoverlapping(start as *const u8, bytes.as_mut_ptr(), bytes.len());
        }

        if unreadable {
            protect_range(pid, pages.0, pages.1, self.access)?;
        }

        Ok(())
    }

    ///
    /// # Description
    ///
    /// Copies the contents of the memory segment to the start of another memory segment, which then
    /// gets the protection of the memory segment. Pages of the memory segment that cannot be read
    /// are made readable while they are copied.
    ///
    /// # Parameters
    ///
    /// - `dst`: Memory segment to copy into. It must be writable, and at least as large as the
    ///   memory segment.
    ///
    /// # Returns
    ///
    /// On success, this function returns empty. On failure, it returns an `Error` indicating the
    /// reason for the failure.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::InvalidArgument`]: `dst` cannot be written, or it is smaller than the memory
    ///   segment.
    /// - Any error of the kernel calls that change the protection of the pages.
    ///
    pub fn copy_to(&self, dst: &mut MemorySegment) -> Result<(), Error> {
        ::syslog::trace!(
            "copy_to(): base={:#x?}, capacity={:?}, dst={:#x?}",
            self.base.into_raw_value(),
            self.capacity,
            dst.base.into_raw_value()
        );

        // Check if the destination cannot hold the contents of the segment.
        if !dst.access.is_writable() || dst.capacity < self.capacity {
            let reason: &str = "destination cannot hold the segment";
            ::syslog::warn!("copy_to(): {reason} (dst={dst:?})");
            return Err(Error::new(ErrorCode::InvalidArgument, reason));
        }

        // Make the pages readable while they are copied, keeping their other permissions. See map()
        // for why the cached getpid() is correct.
        let pid: ProcessIdentifier = kcall::pm::getpid()?;
        let end: VirtualAddress =
            VirtualAddress::from_raw_value(self.base.into_raw_value() + self.capacity);
        let unreadable: bool = !self.access.is_readable();
        if unreadable {
            let readable: AccessPermission = AccessPermission::try_from(
                u8::from(self.access) | u8::from(AccessPermission::RDONLY),
            )?;
            protect_range(pid, self.base, end, readable)?;
        }

        // SAFETY: the following unsafe block is safe because:
        // - Both segments own their pages, which are mapped, so the source is valid for reads, and
        //   the destination for writes, of `self.capacity` bytes.
        // - Bytes have no alignment requirement.
        // - The regions do not overlap, because each mapped page is owned by a single segment.
        unsafe {
            ptr::copy_nonoverlapping(
                self.base.into_raw_value() as *const u8,
                dst.base.into_raw_value() as *mut u8,
                self.capacity,
            );
        }

        if unreadable {
            protect_range(pid, self.base, end, self.access)?;
        }

        if dst.access != self.access {
            dst.set_protection(self.access)?;
        }

        Ok(())
    }

    ///
    /// # Description
    ///
    /// Grows the memory segment in place, by mapping zeroed pages right past its end, with its
    /// protection, and shared if its pages are.
    ///
    /// # Parameters
    ///
    /// - `size`: Number of bytes by which the segment grows, which is a multiple of the page size.
    ///
    /// # Returns
    ///
    /// On success, this function returns empty. On failure, it returns an `Error` indicating the
    /// reason for the failure, and the segment is left unchanged.
    ///
    pub fn grow(&mut self, size: usize) -> Result<(), Error> {
        // Check if size is not a non-zero multiple of the page size, or if the segment would wrap.
        let start: usize = self.base.into_raw_value() + self.capacity;
        let end: usize = match start.checked_add(size) {
            Some(end) if size != 0 && size.is_multiple_of(PAGE_SIZE) => end,
            _ => {
                let reason: &str = "invalid size";
                ::syslog::warn!("grow(): {reason} (base={:?}, size={size})", self.base);
                return Err(Error::new(ErrorCode::InvalidArgument, reason));
            },
        };

        // Resolve the owning pid; see map() for the rationale.
        let pid: ProcessIdentifier = kcall::pm::getpid()?;
        map_range(
            pid,
            VirtualAddress::from_raw_value(start),
            VirtualAddress::from_raw_value(end),
            self.access,
            self.shared,
        )?;
        self.capacity += size;

        Ok(())
    }

    ///
    /// # Description
    ///
    /// Changes protection of the memory segment.
    ///
    /// # Parameters
    ///
    /// - `prot`: New protection flags.
    ///
    /// # Returns
    ///
    /// On success, this function returns empty. On failure, it returns an `Error` indicating the
    /// reason for the failure.
    ///
    pub fn set_protection(&mut self, prot: AccessPermission) -> Result<(), Error> {
        ::syslog::trace!(
            "set_protection(): base={:#x?}, capacity={:?}, prot={:?}",
            self.base.into_raw_value(),
            self.capacity,
            prot
        );

        // Resolve the owning pid; see map() for why the cached getpid() is correct for a
        // capability-sensitive mapping.
        let pid: ProcessIdentifier = kcall::pm::getpid()?;

        protect_range(
            pid,
            self.base,
            VirtualAddress::from_raw_value(self.base.into_raw_value() + self.capacity),
            prot,
        )?;
        self.access = prot;

        Ok(())
    }

    ///
    /// # Description
    ///
    /// Unmaps the pages of the memory segment with one kernel call, which unmaps them from the
    /// lowest one up, skipping the pages that are not mapped, and stops at a page that it fails to
    /// unmap, so that the pages that are still mapped are always the highest ones of the segment.
    /// The child of a `fork()` relies on this to finish unmapping a segment that another thread of
    /// its parent was unmapping. Unlike dropping the segment, this reports whether every page was
    /// unmapped, so that the caller can release the range of the segment only when none of its
    /// pages is still mapped.
    ///
    /// # Returns
    ///
    /// On success, this function returns empty. On failure, it returns an `Error` indicating the
    /// reason for the failure: [`ErrorCode::NoSuchEntry`] if some pages were not mapped, the other
    /// pages being unmapped, and otherwise the pages from the one that could not be unmapped up are
    /// still mapped.
    ///
    pub fn unmap(self) -> Result<(), Error> {
        // The pages are unmapped here, so dropping the segment must not unmap them again.
        let segment: ManuallyDrop<MemorySegment> = ManuallyDrop::new(self);

        // Resolve the owning pid; see map() for the rationale.
        let pid: ProcessIdentifier = kcall::pm::getpid()?;

        unmap_range(
            pid,
            segment.base,
            VirtualAddress::from_raw_value(segment.base.into_raw_value() + segment.capacity),
        )
    }
}

impl Drop for MemorySegment {
    fn drop(&mut self) {
        ::syslog::trace!("drop(): base={:X?}, capacity={:X?}", self.base, self.capacity);

        // Resolve the owning pid; see map() for the rationale. Drop cannot propagate errors, so
        // skip unmapping if the pid cannot be determined.
        let pid: ProcessIdentifier = match kcall::pm::getpid() {
            Ok(pid) => pid,
            Err(_error) => {
                ::syslog::warn!("drop(): failed to query pid, skipping unmap (error={:?})", _error);
                return;
            },
        };

        // Unmap pages.
        if let Err(_error) = unmap_range(
            pid,
            self.base,
            VirtualAddress::from_raw_value(self.base.into_raw_value() + self.capacity),
        ) {
            ::syslog::warn!("drop(): failed to unmap pages (error={:?})", _error);
        }
    }
}

/// Map pages in the range [start, end), shared ones if `shared` is set.
fn map_range(
    pid: ProcessIdentifier,
    start: VirtualAddress,
    end: VirtualAddress,
    access: AccessPermission,
    shared: bool,
) -> Result<(), Error> {
    ::syslog::trace!(
        "map_range(): start={start:X?}, end={end:X?}, access={access:?}, shared={shared:?}"
    );

    debug_assert!(start.is_aligned(PAGE_ALIGNMENT));
    debug_assert!(end.is_aligned(PAGE_ALIGNMENT));
    debug_assert!(start < end);

    let start: usize = start.into_raw_value();
    let end: usize = end.into_raw_value();

    // Compute the length of the range using checked arithmetic to avoid wraparound.
    let len: usize = match end.checked_sub(start) {
        Some(len) if len != 0 && len % PAGE_SIZE == 0 => len,
        _ => {
            ::syslog::warn!("map_range(): invalid range {:X?}..{:X?}", start, end);

            return Err(Error::new(ErrorCode::InvalidArgument, "invalid range"));
        },
    };

    // Compute the number of pages to map in a single kernel transition.
    let npages: usize = len / PAGE_SIZE;

    // Attempt to map all pages at once.
    // NOTE: pages allocated with __kcall_mmap() are always zeroed.
    let mapped: Result<(), Error> = if shared {
        __kcall_mmap_shared(pid, VirtualAddress::new(start), npages, access)
    } else {
        __kcall_mmap(pid, VirtualAddress::new(start), npages, access)
    };
    if let Err(error) = mapped {
        ::syslog::warn!(
            "map_range(): failed to map pages at {:X?}..{:X?} (error={:?})",
            start,
            end,
            error
        );

        return Err(error);
    }

    Ok(())
}

/// Unmap pages in the range [start, end), with one kernel call (see [`__kcall_munmap_range`]).
fn unmap_range(
    pid: ProcessIdentifier,
    start: VirtualAddress,
    end: VirtualAddress,
) -> Result<(), Error> {
    ::syslog::trace!("unmap_range(): start={:X?}, end={:X?}", start, end);

    debug_assert!(start.is_aligned(PAGE_ALIGNMENT));
    debug_assert!(end.is_aligned(PAGE_ALIGNMENT));
    debug_assert!(start < end);

    // If the range is empty, there's nothing to do.
    let npages: usize = end.into_raw_value().saturating_sub(start.into_raw_value()) / PAGE_SIZE;
    if npages == 0 {
        return Ok(());
    }

    if let Err(error) = __kcall_munmap_range(pid, start, npages) {
        ::syslog::warn!(
            "unmap_range(): failed to unmap pages at {:X?}..{:X?} (error={:?})",
            start,
            end,
            error
        );
        return Err(error);
    }

    Ok(())
}

/// Changes protection of pages in the range [start, end).
fn protect_range(
    pid: ProcessIdentifier,
    start: VirtualAddress,
    end: VirtualAddress,
    prot: AccessPermission,
) -> Result<(), Error> {
    ::syslog::trace!("protect_range(): start={:X?}, end={:X?}, prot={:?}", start, end, prot);

    debug_assert!(start.is_aligned(PAGE_ALIGNMENT));
    debug_assert!(end.is_aligned(PAGE_ALIGNMENT));
    debug_assert!(start < end);

    let start: usize = start.into_raw_value();
    let end: usize = end.into_raw_value();
    for vaddr in (start..end).step_by(PAGE_SIZE) {
        debug_assert!(vaddr != end);

        let vaddr: VirtualAddress = VirtualAddress::from_raw_value(vaddr);
        if let Err(error) = __kcall_mprotect(pid, vaddr, prot) {
            ::syslog::warn!(
                "protect_range(): failed to change protection of page at {:X?}, skipping \
                 (error={:?})",
                vaddr,
                error
            );
            return Err(error);
        }
    }

    Ok(())
}
