// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Tests of the memory management kernel calls with addresses above 4 GiB, which exist only on
//! 64-bit targets. The kernel calls carry addresses in 32-bit registers, so their wrappers must
//! reject such an address with `BadAddress`, rather than truncate it to the address 4 GiB lower,
//! and map, unmap, or change the protection of the page there.

//==================================================================================================
// Imports
//==================================================================================================

use ::sys::{
    config::memory_layout::USER_MMAP_END,
    error::ErrorCode,
    mm::{
        AccessPermission,
        Address,
        VirtualAddress,
    },
    pm::{
        Capability,
        ProcessIdentifier,
    },
};

//==================================================================================================
// Helper Functions
//==================================================================================================

///
/// # Description
///
/// Returns the address 4 GiB above `USER_MMAP_END`, which a wrapper that truncated it to 32 bits
/// would turn into `USER_MMAP_END`, where the tests map a page.
///
/// # Returns
///
/// The address 4 GiB above `USER_MMAP_END`.
///
fn alias_above_4_gib() -> VirtualAddress {
    VirtualAddress::from_raw_value(USER_MMAP_END.into_raw_value() + (1 << 32))
}

//==================================================================================================
// Tests
//==================================================================================================

///
/// # Description
///
/// Checks that `mmap()` rejects an address 4 GiB above `USER_MMAP_END` with `BadAddress`, and does
/// not map the page at `USER_MMAP_END` instead.
///
/// # Returns
///
/// If the test passed, `true` is returned. Otherwise, `false` is returned instead.
///
fn test_mmap_rejects_address_above_4_gib() -> bool {
    // Acquire memory management capability.
    if ::sys::kcall::pm::__kcall_capctl(Capability::MemoryManagement, true).is_err() {
        return false;
    }

    let mypid: ProcessIdentifier = match ::sys::kcall::pm::getpid_uncached() {
        Ok(pid) => pid,
        Err(_) => return false,
    };

    match ::sys::kcall::mm::__kcall_mmap(mypid, alias_above_4_gib(), 1, AccessPermission::RDWR) {
        Err(error) if error.code == ErrorCode::BadAddress => (),
        _ => return false,
    }

    // The page at USER_MMAP_END is still not mapped.
    match ::sys::kcall::mm::__kcall_munmap(mypid, USER_MMAP_END) {
        Err(error) if error.code == ErrorCode::NoSuchEntry => (),
        _ => return false,
    }

    // Release memory management capability.
    ::sys::kcall::pm::__kcall_capctl(Capability::MemoryManagement, false).is_ok()
}

///
/// # Description
///
/// Checks that `munmap()` rejects an address 4 GiB above a mapped page with `BadAddress`, and
/// leaves the page mapped.
///
/// # Returns
///
/// If the test passed, `true` is returned. Otherwise, `false` is returned instead.
///
fn test_munmap_rejects_address_above_4_gib() -> bool {
    // Acquire memory management capability.
    if ::sys::kcall::pm::__kcall_capctl(Capability::MemoryManagement, true).is_err() {
        return false;
    }

    let mypid: ProcessIdentifier = match ::sys::kcall::pm::getpid_uncached() {
        Ok(pid) => pid,
        Err(_) => return false,
    };

    if ::sys::kcall::mm::__kcall_mmap(mypid, USER_MMAP_END, 1, AccessPermission::RDONLY).is_err() {
        return false;
    }

    match ::sys::kcall::mm::__kcall_munmap(mypid, alias_above_4_gib()) {
        Err(error) if error.code == ErrorCode::BadAddress => (),
        _ => return false,
    }

    // The page is still mapped, so unmapping it succeeds.
    if ::sys::kcall::mm::__kcall_munmap(mypid, USER_MMAP_END).is_err() {
        return false;
    }

    // Release memory management capability.
    ::sys::kcall::pm::__kcall_capctl(Capability::MemoryManagement, false).is_ok()
}

///
/// # Description
///
/// Checks that `mprotect()` rejects an address 4 GiB above a writable page with `BadAddress`, and
/// leaves the page writable.
///
/// # Returns
///
/// If the test passed, `true` is returned. Otherwise, `false` is returned instead.
///
fn test_mprotect_rejects_address_above_4_gib() -> bool {
    // Acquire memory management capability.
    if ::sys::kcall::pm::__kcall_capctl(Capability::MemoryManagement, true).is_err() {
        return false;
    }

    let mypid: ProcessIdentifier = match ::sys::kcall::pm::getpid_uncached() {
        Ok(pid) => pid,
        Err(_) => return false,
    };

    if ::sys::kcall::mm::__kcall_mmap(mypid, USER_MMAP_END, 1, AccessPermission::RDWR).is_err() {
        return false;
    }

    match ::sys::kcall::mm::__kcall_mprotect(mypid, alias_above_4_gib(), AccessPermission::RDONLY) {
        Err(error) if error.code == ErrorCode::BadAddress => (),
        _ => return false,
    }

    // The page is still writable.
    let ptr: *mut u8 = USER_MMAP_END.into_raw_value() as *mut u8;
    unsafe {
        ptr.write_volatile(0xA5);
    }
    if unsafe { ptr.read_volatile() } != 0xA5 {
        return false;
    }

    if ::sys::kcall::mm::__kcall_munmap(mypid, USER_MMAP_END).is_err() {
        return false;
    }

    // Release memory management capability.
    ::sys::kcall::pm::__kcall_capctl(Capability::MemoryManagement, false).is_ok()
}

//==================================================================================================
// Public Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Tests the memory management kernel calls with addresses above 4 GiB.
///
pub fn test() {
    crate::test!(test_mmap_rejects_address_above_4_gib());
    crate::test!(test_munmap_rejects_address_above_4_gib());
    crate::test!(test_mprotect_rejects_address_above_4_gib());
}
