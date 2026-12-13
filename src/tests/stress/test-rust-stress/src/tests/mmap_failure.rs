// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use super::common::StressError;
use ::config::{
    kernel::MEMORY_SIZE,
    memory_layout::USER_MMAP_SIZE,
};
use ::core::convert::TryFrom;
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    mm::VirtualAddress,
};
use ::sysalloc::PAGE_SIZE;
use ::sysapi::sys_mman::prot_flags;
use ::syscall::sys::mman::{
    MemoryMapProtectionFlags,
    mmap,
    mmap_reserve,
    munmap,
};

//==================================================================================================
// Constants
//==================================================================================================

/// Size of the mappings that fail. It is larger than half of the mmap region, so that the region
/// has no room left for another such mapping if one of them leaks its range.
const FAILED_MAPPING_SIZE: usize = USER_MMAP_SIZE / 2 + PAGE_SIZE;

/// Number of mappings that fail.
const FAILED_MAPPINGS: usize = 2;

// The failed mappings need more address space than the mmap region has.
const _: () = assert!(FAILED_MAPPINGS * FAILED_MAPPING_SIZE > USER_MMAP_SIZE);

//==================================================================================================
// Public Functions
//==================================================================================================

///
/// # Description
///
/// Checks that `mmap()` releases the range that it reserved when mapping fails. Mappings larger
/// than physical memory fail after their range is reserved, when physical memory runs out. Each of
/// them is larger than half of the mmap region, so the region would have room for neither the next
/// one nor a range of the same size if one of them leaked its range.
///
/// The test is skipped if physical memory could hold such a mapping.
///
/// # Returns
///
/// `Ok(())` on success or an error if a mapping succeeds or leaks its range.
///
pub fn run() -> Result<(), StressError> {
    if FAILED_MAPPING_SIZE <= MEMORY_SIZE {
        return Ok(());
    }

    // The mappings must fail after their range is reserved, so the region must have room for them.
    reserve_and_release(FAILED_MAPPING_SIZE).map_err(|_| {
        Error::new(ErrorCode::OutOfMemory, "mmap region has no room for the failed mappings")
    })?;

    let prot: MemoryMapProtectionFlags =
        MemoryMapProtectionFlags::try_from(prot_flags::PROT_READ | prot_flags::PROT_WRITE)?;
    for _ in 0..FAILED_MAPPINGS {
        if let Ok(base) = mmap(FAILED_MAPPING_SIZE, prot) {
            munmap(base, FAILED_MAPPING_SIZE)?;
            return Err(Error::new(
                ErrorCode::InvalidArgument,
                "mapping larger than physical memory succeeded",
            ));
        }
    }

    reserve_and_release(FAILED_MAPPING_SIZE)
        .map_err(|_| Error::new(ErrorCode::OutOfMemory, "failed mmap() leaked its range"))
}

//==================================================================================================
// Private Functions
//==================================================================================================

/// Reserves a range of `size` bytes of the mmap region, and releases it at once.
fn reserve_and_release(size: usize) -> Result<(), Error> {
    let base: VirtualAddress = mmap_reserve(size)?;
    ::sysalloc::vaddr::release(base, size)
}
