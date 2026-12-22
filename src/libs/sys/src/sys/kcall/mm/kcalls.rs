// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    error::{
        Error,
        ErrorCode,
    },
    kcall::address_argument,
    kcall2,
    kcall3,
    kcall4,
    mm::{
        AccessPermission,
        Address,
        MmioRegionInfo,
        VirtualAddress,
        MEMORY_MAP_SHARED,
    },
    number::KcallNumber,
    pm::ProcessIdentifier,
};

//==================================================================================================
// Helpers
//==================================================================================================

fn split_tag(tag: u64) -> (u32, u32) {
    // The tag is split into its lower and upper halves, so the truncations are intended.
    let lower: u32 = tag as u32;
    let upper: u32 = (tag >> 32) as u32;
    (lower, upper)
}

/// Issues the `MemoryMap` kernel call with an encoded access argument.
fn mmap(
    pid: ProcessIdentifier,
    vaddr: VirtualAddress,
    npages: usize,
    access: u32,
) -> Result<(), Error> {
    let vaddr_raw: u32 = address_argument(vaddr.into_raw_value())?;
    let npages_u32: u32 = u32::try_from(npages)
        .map_err(|_| Error::new(ErrorCode::InvalidArgument, "npages exceeds u32 range"))?;
    let result: i64 =
        kcall4!(KcallNumber::MemoryMap.into(), pid.try_into()?, vaddr_raw, npages_u32, access);

    if result == 0 {
        Ok(())
    } else {
        Err(Error::new(ErrorCode::try_from(result)?, "failed to mmap()"))
    }
}

//==================================================================================================
// Map Memory Pages
//==================================================================================================

#[unsafe(no_mangle)]
pub fn __kcall_mmap(
    pid: ProcessIdentifier,
    vaddr: VirtualAddress,
    npages: usize,
    access: AccessPermission,
) -> Result<(), Error> {
    mmap(pid, vaddr, npages, access.into())
}

//==================================================================================================
// Map Shared Memory Pages
//==================================================================================================

///
/// # Description
///
/// Maps zeroed pages, as [`__kcall_mmap`] does, but shared ones: the pages stay shared with the
/// children of `fork()` of the target process, instead of becoming copy-on-write, also when their
/// protection changes, so that a write to one of them is visible at once to every process that maps
/// it. Each process that maps a shared page releases it when it unmaps it, exits, or replaces its
/// image, and the frame of the page is freed once no process maps it.
///
/// # Parameters
///
/// - `pid`: Identifier of the target process.
/// - `vaddr`: Page-aligned virtual address of the first page.
/// - `npages`: Number of pages to map.
/// - `access`: Access permissions of the pages.
///
/// # Returns
///
/// Upon success, empty is returned. Upon failure, an error is returned instead, and no page is
/// mapped.
///
#[unsafe(no_mangle)]
pub fn __kcall_mmap_shared(
    pid: ProcessIdentifier,
    vaddr: VirtualAddress,
    npages: usize,
    access: AccessPermission,
) -> Result<(), Error> {
    mmap(pid, vaddr, npages, u32::from(access) | MEMORY_MAP_SHARED)
}

//==================================================================================================
// Unmap Memory Page
//==================================================================================================

#[unsafe(no_mangle)]
pub fn __kcall_munmap(pid: ProcessIdentifier, vaddr: VirtualAddress) -> Result<(), Error> {
    let vaddr_raw: u32 = address_argument(vaddr.into_raw_value())?;
    let result: i64 = kcall2!(KcallNumber::MemoryUnmap.into(), pid.try_into()?, vaddr_raw);

    if result == 0 {
        Ok(())
    } else {
        Err(Error::new(ErrorCode::try_from(result)?, "failed to munmap()"))
    }
}

//==================================================================================================
// Change Memory Protection
//==================================================================================================

#[unsafe(no_mangle)]
pub fn __kcall_mprotect(
    pid: ProcessIdentifier,
    vaddr: VirtualAddress,
    access: AccessPermission,
) -> Result<(), Error> {
    let vaddr_raw: u32 = address_argument(vaddr.into_raw_value())?;
    let result: i64 =
        kcall3!(KcallNumber::MemoryCtrl.into(), pid.try_into()?, vaddr_raw, access.into());

    if result == 0 {
        Ok(())
    } else {
        Err(Error::new(ErrorCode::try_from(result)?, "failed to mprotect()"))
    }
}

//==================================================================================================
// Allocate MMIO Region
//==================================================================================================

///
/// # Description
///
/// Requests the kernel to attach a memory-mapped I/O region identified by `tag` to the
/// calling process. The tag must match one registered via the hardware abstraction layer and must
/// be encoded as up to 16 hexadecimal digits packed into a 64-bit value (four bits per digit).
///
/// # Parameters
///
/// - `tag`: Encoded identifier of the MMIO region to allocate.
///
/// # Returns
///
/// `Ok(())` on success, or an error describing why the allocation failed.
///
#[unsafe(no_mangle)]
pub fn __kcall_mmio_alloc(tag: u64) -> Result<(), Error> {
    let (lower, upper): (u32, u32) = split_tag(tag);
    let result: i64 = kcall2!(KcallNumber::AllocMmio.into(), lower, upper);

    if result == 0 {
        Ok(())
    } else {
        Err(Error::new(ErrorCode::try_from(result)?, "failed to allocate mmio region"))
    }
}

//==================================================================================================
// Release MMIO Region
//==================================================================================================

///
/// # Description
///
/// Releases a previously allocated memory-mapped I/O region identified by `tag` from the calling
/// process. User access to the region is revoked before it is released, so accesses to the region
/// from the calling process fault while the region remains unallocated. MMIO mappings currently
/// live in page tables shared by all processes, so once any process allocates the region again,
/// the calling process can reach it as well.
///
/// # Parameters
///
/// - `tag`: Encoded identifier of the MMIO region to release.
///
/// # Returns
///
/// `Ok(())` on success, or an error describing why the release failed.
///
#[unsafe(no_mangle)]
pub fn __kcall_mmio_free(tag: u64) -> Result<(), Error> {
    let (lower, upper): (u32, u32) = split_tag(tag);
    let result: i64 = kcall2!(KcallNumber::FreeMmio.into(), lower, upper);

    if result == 0 {
        Ok(())
    } else {
        Err(Error::new(ErrorCode::try_from(result)?, "failed to free mmio region"))
    }
}

//==================================================================================================
// Query MMIO Region
//==================================================================================================

///
/// # Description
///
/// Queries metadata for the memory-mapped I/O region identified by `tag` and returns information
/// such as the mapped base address, size, and permissions.
///
/// # Parameters
///
/// - `tag`: Encoded identifier of the MMIO region to query.
///
/// # Returns
///
/// On success, returns an [`MmioRegionInfo`] structure populated by the kernel.
///
#[unsafe(no_mangle)]
pub fn __kcall_mmio_info(tag: u64) -> Result<MmioRegionInfo, Error> {
    let (lower, upper): (u32, u32) = split_tag(tag);
    let mut info: MmioRegionInfo = MmioRegionInfo::default();
    let buffer: *mut MmioRegionInfo = &mut info;
    let buffer_raw: u32 = address_argument(buffer as usize)?;

    let result: i64 = kcall3!(KcallNumber::MmioInfo.into(), lower, upper, buffer_raw);

    if result == 0 {
        Ok(info)
    } else {
        Err(Error::new(ErrorCode::try_from(result)?, "failed to query mmio region"))
    }
}
