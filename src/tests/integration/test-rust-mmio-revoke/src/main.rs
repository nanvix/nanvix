// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Configuration
//==================================================================================================

#![no_std]
#![no_main]

//==================================================================================================
// Imports
//==================================================================================================

extern crate libc_string;
extern crate nvx;
extern crate nvx_crt0;

use ::core::ptr;
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    kcall::{
        mm,
        pm,
    },
    mm::{
        Address,
        MmioRegionInfo,
    },
    pm::Capability,
};
use ::sysapi::unistd::STDOUT_FILENO;
use ::syscall::unistd;

//==================================================================================================
// Constants
//==================================================================================================

/// Encoded 8-byte "RAMFS   " tag exposed by the MicroVM RAMFS MMIO region.
const RAMFS_MMIO_TAG: u64 = u64::from_be_bytes(*b"RAMFS   ");

//==================================================================================================
// Entry Point
//==================================================================================================

///
/// # Description
///
/// Entry point of the MMIO revocation test. This test validates that freeing an MMIO region revokes
/// the access of the calling process to it.
///
/// The test allocates the RAMFS MMIO region and reads its first byte, which proves that the region
/// is accessible while it is allocated, and then reports this on the standard output. It then frees
/// the region and reads the same byte again. Because freeing the region revokes access to it, the
/// second read triggers a page fault.
///
/// # Expected Behavior
///
/// The test writes `ok` to the standard output, and then the read after free triggers a page fault
/// that no mapping resolves and that no exception owner has claimed. The kernel maps the fault to
/// `SIGSEGV` on the faulting thread; with no handler installed, the signal's default action
/// terminates the process. The kernel spawned the process, so it exits with 128 + the signal number
/// (139), as a shell reports a process that `SIGSEGV` terminated.
///
#[no_mangle]
pub fn main() -> Result<(), Error> {
    // Acquire IO management capability.
    pm::__kcall_capctl(Capability::IoManagement, true)?;

    // Allocate the RAMFS MMIO region and query its base address.
    mm::__kcall_mmio_alloc(RAMFS_MMIO_TAG)?;
    let info: MmioRegionInfo = mm::__kcall_mmio_info(RAMFS_MMIO_TAG)?;
    let base: *const u8 = info.base().as_ptr();

    // SAFETY: the region is allocated, so its first byte is mapped and readable. The read is
    // volatile so that it is not optimized away.
    let byte: u8 = unsafe { ptr::read_volatile(base) };

    ::syslog::info!(
        "test-mmio-revoke: ramfs base={:#010x}, first byte={:#04x}",
        info.base().into_raw_value(),
        byte,
    );

    // Report that the region was accessible before it was freed.
    unistd::write(STDOUT_FILENO, b"ok")?;

    // Free the region, which revokes access to it.
    mm::__kcall_mmio_free(RAMFS_MMIO_TAG)?;

    // SAFETY: this read intentionally triggers a page fault, because freeing the region revoked
    // access to it. The read is volatile so that it is not optimized away.
    let _byte: u8 = unsafe { ptr::read_volatile(base) };

    // Unreachable: the read above always triggers a page fault.
    Err(Error::new(ErrorCode::BadAddress, "read after free did not fault"))
}
