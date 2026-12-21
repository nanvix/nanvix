// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    hal::mem::{
        Address,
        PageAligned,
        VirtualAddress,
    },
    kcall::KcallResult,
    mm::VirtMemoryManager,
    pm::ProcessManager,
};
use ::arch::mem;
use ::sys::{
    error::ErrorCode,
    pm::{
        Capability,
        ProcessIdentifier,
    },
};

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Kernel call handler for unmapping a range of memory pages with one kernel call. The pages are
/// unmapped from the lowest one up. A page that is not mapped is skipped. A page that is mapped but
/// cannot be unmapped stops the call: that page and the pages above it are left as they are.
///
/// # Parameters
///
/// - `caller_pid`: Identifier of the calling process.
/// - `arg0`: Target process identifier.
/// - `arg1`: Virtual address of the first page to unmap.
/// - `arg2`: Number of pages to unmap.
///
/// # Returns
///
/// A [`KcallResult`] indicating success or the error code: an invalid argument fails the call
/// before any page is unmapped, and [`ErrorCode::NoSuchEntry`] reports that some pages of the
/// range were not mapped, once the other pages are unmapped.
///
pub fn munmap_range(caller_pid: ProcessIdentifier, arg0: u32, arg1: u32, arg2: u32) -> KcallResult {
    // SAFETY: the process manager is initialized and access is synchronized.
    let pm: &mut ProcessManager = unsafe { ProcessManager::get_mut() };
    // SAFETY: the virtual memory manager is initialized and access is synchronized.
    let mm: &mut VirtMemoryManager = unsafe { VirtMemoryManager::get_mut() };

    // Unpack kernel call arguments.
    let pid: ProcessIdentifier = match ProcessIdentifier::try_from(arg0) {
        Ok(pid) => pid,
        Err(error) => {
            error!("{error:?}");
            return KcallResult::Error(error.code.into());
        },
    };
    let vaddr: PageAligned<VirtualAddress> = match PageAligned::from_raw_value(arg1 as usize) {
        Ok(vaddr) => vaddr,
        Err(e) => return KcallResult::Error(e.code.into()),
    };
    let npages: usize = arg2 as usize;

    // Validate npages.
    if npages == 0 {
        let reason: &str = "zero page count";
        error!("{reason}");
        return KcallResult::Error(ErrorCode::InvalidArgument.into());
    }

    // Cap npages to the maximum number of pages that fit in the user mmap region, as mmap() does,
    // which bounds the work of the kernel call.
    const MUNMAP_MAX_PAGES: usize = ::config::memory_layout::USER_MMAP_SIZE / mem::PAGE_SIZE;
    if npages > MUNMAP_MAX_PAGES {
        let reason: &str = "page count exceeds mmap region capacity";
        error!("{reason} (npages={npages}, max={MUNMAP_MAX_PAGES})");
        return KcallResult::Error(ErrorCode::InvalidArgument.into());
    }

    // Check if attempting to unmap memory from a different process.
    if pid != caller_pid {
        // Check if the calling process has memory management capabilities.
        match pm.has_capability(caller_pid, Capability::MemoryManagement) {
            Ok(true) => (),
            Ok(false) => {
                let reason: &str = "process does not have memory management capabilities";
                error!("{reason}");
                return KcallResult::Error(ErrorCode::PermissionDenied.into());
            },
            Err(e) => return KcallResult::Error(e.code.into()),
        }
    }

    match pm.munmap_range(mm, pid, vaddr, npages) {
        Ok(()) => KcallResult::ok(),
        Err(e) => KcallResult::Error(e.code.into()),
    }
}
