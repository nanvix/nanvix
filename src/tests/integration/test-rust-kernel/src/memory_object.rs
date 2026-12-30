// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! # Memory-Object Kernel Call Tests
//!
//! A process creates a memory object, sizes it, grants itself the right to map it, and maps it
//! through the kernel-call interface, as its owner. The tests below verify that:
//!
//! 1. Two shared mappings of an object in one process map the same frames, at different
//!    addresses, so a write through either one is visible at once through the other, while a
//!    private mapping sees them only until it is written. The mappings outlive the object, also in
//!    the private pages that were never written.
//! 2. The kernel calls fail as documented: for a process that does not exist, with unreadable or
//!    invalid access permissions, past the end of the object, beyond its largest size, and for an
//!    object that is gone. The in-kernel tests check the grants between processes: a process maps
//!    an object that it does not own only with a grant.

//==================================================================================================
// Imports
//==================================================================================================

use ::arch::mem::PAGE_SIZE;
use ::config::memory_layout::USER_MMAP_END_RAW;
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
        AccessPermission,
        MemoryObjectIdentifier,
        MemoryObjectMapArgs,
        VirtualAddress,
    },
    number::KcallNumber,
    pm::ProcessIdentifier,
};

//==================================================================================================
// Constants
//==================================================================================================

/// First page that the tests map, between the memory-mapping region and the MMIO window, past the
/// pages of the push/pull buffer tests.
const BASE: usize = USER_MMAP_END_RAW + 16 * PAGE_SIZE;

/// Number of pages of the objects of the tests.
const NPAGES: usize = 2;

/// First page of the error cases, past those of the other cases, which may leave theirs mapped.
const ERRORS: usize = 4 * NPAGES;

/// Size that exceeds that of the largest memory object.
const OVERSIZED: usize = 0xffff_f000;

/// Access permissions of writable pages.
const RDWR: AccessPermission = AccessPermission::RDWR;

//==================================================================================================
// Helpers
//==================================================================================================

/// Returns the address of the `index`-th page that the tests map.
fn page(index: usize) -> VirtualAddress {
    VirtualAddress::from_raw_value(BASE + index * PAGE_SIZE)
}

/// Reads the byte at `offset` in the `index`-th page that the tests map.
fn read(index: usize, offset: usize) -> u8 {
    // SAFETY: the tests read only pages that they mapped.
    unsafe { ptr::read_volatile(ptr::with_exposed_provenance(BASE + index * PAGE_SIZE + offset)) }
}

/// Writes the byte at `offset` in the `index`-th page that the tests map.
fn write(index: usize, offset: usize, byte: u8) {
    let address: usize = BASE + index * PAGE_SIZE + offset;
    // SAFETY: the tests write only pages that they mapped writable.
    unsafe { ptr::write_volatile(ptr::with_exposed_provenance_mut(address), byte) }
}

/// Fails a test with `reason` unless `condition` holds.
fn check(test: &str, condition: bool, reason: &'static str) -> Result<(), Error> {
    if condition {
        return Ok(());
    }
    ::syslog::error!("test-kernel: memory_object: {test}: FAIL - {reason}");
    Err(Error::new(ErrorCode::InvalidArgument, reason))
}

/// Fails a test with `reason` unless `result` is an error with `code`.
fn check_error(
    test: &str,
    result: Result<(), Error>,
    code: ErrorCode,
    reason: &'static str,
) -> Result<(), Error> {
    match result {
        Err(ref error) if error.code == code => Ok(()),
        _ => {
            ::syslog::error!(
                "test-kernel: memory_object: {test}: expected {code:?}, got {result:?}"
            );
            check(test, false, reason)
        },
    }
}

//==================================================================================================
// Tests
//==================================================================================================

/// Maps an object twice shared and once private in this process, and its second page alone.
fn test_shared_aliases() -> Result<(), Error> {
    const TEST: &str = "shared_aliases";
    let pid: ProcessIdentifier = pm::getpid_uncached()?;
    let object: MemoryObjectIdentifier = mm::__kcall_memory_object_create()?;
    mm::__kcall_memory_object_resize(object, NPAGES * PAGE_SIZE)?;
    // The owner needs no grant to map its objects: this only checks that it may grant itself one.
    mm::__kcall_memory_object_grant(object, pid, RDWR)?;
    for (first, shared) in [(0, true), (NPAGES, true), (2 * NPAGES, false)] {
        mm::__kcall_memory_object_map(object, 0, NPAGES, page(first), RDWR, shared)?;
    }

    write(0, 10, 0x5a);
    write(NPAGES + 1, 20, 0xa5);
    check(TEST, read(NPAGES, 10) == 0x5a, "second mapping misses a write of the first")?;
    check(TEST, read(1, 20) == 0xa5, "first mapping misses a write of the second")?;
    write(0, 20, 0x11);
    check(TEST, read(1, 20) == 0xa5, "pages 0 and 1 of the object share a frame")?;
    // A mapping from a nonzero offset starts at that page of the object.
    mm::__kcall_memory_object_map(object, 1, 1, page(3 * NPAGES), RDWR, true)?;
    check(TEST, read(3 * NPAGES, 20) == 0xa5, "mapping from page 1 misses its first page")?;
    check(TEST, read(2 * NPAGES, 10) == 0x5a, "private mapping misses an earlier write")?;
    write(2 * NPAGES, 10, 0xa5);
    check(TEST, read(0, 10) == 0x5a, "a private write reached the object")?;
    write(0, 10, 0x3c);
    check(TEST, read(2 * NPAGES, 10) == 0xa5, "private mapping lost its write")?;
    check(TEST, read(2 * NPAGES, 20) == 0x11, "copy-on-write lost the rest of the page")?;

    mm::__kcall_memory_object_destroy(object)?;
    write(0, 30, 0x3c);
    check(TEST, read(NPAGES, 30) == 0x3c, "shared mappings stopped aliasing each other")?;
    // The private page that was never written keeps the frame that it shares, and so sees the
    // writes of the shared pages, until it copies it.
    let untouched: usize = 2 * NPAGES + 1;
    check(TEST, read(untouched, 20) == 0xa5, "untouched private page lost its frame")?;
    write(3 * NPAGES, 20, 0x99);
    check(TEST, read(1, 20) == 0x99, "mapping from page 1 is not shared")?;
    check(TEST, read(untouched, 20) == 0x99, "untouched private page misses a shared write")?;
    write(untouched, 20, 0x77);
    check(TEST, read(1, 20) == 0x99, "a write to an untouched private page reached the others")?;
    check(TEST, read(untouched, 20) == 0x77, "untouched private page lost its write")?;
    mm::__kcall_munmap_range(pid, page(0), 3 * NPAGES + 1)
}

/// Fails the kernel calls as documented.
fn test_errors() -> Result<(), Error> {
    const TEST: &str = "errors";
    let pid: ProcessIdentifier = pm::getpid_uncached()?;
    let object: MemoryObjectIdentifier = mm::__kcall_memory_object_create()?;
    let map = |offset: usize, npages: usize, index: usize| -> Result<(), Error> {
        mm::__kcall_memory_object_map(object, offset, npages, page(index), RDWR, false)
    };
    check_error(TEST, map(0, 1, ERRORS), ErrorCode::NoSuchDeviceOrAddress, "mapped empty object")?;
    mm::__kcall_memory_object_resize(object, PAGE_SIZE)?;

    let missing: ProcessIdentifier = ProcessIdentifier::from(i32::MAX);
    let granted: Result<(), Error> = mm::__kcall_memory_object_grant(object, missing, RDWR);
    check_error(TEST, granted, ErrorCode::NoSuchProcess, "granted a missing process")?;
    let wronly: AccessPermission = AccessPermission::WRONLY;
    let granted: Result<(), Error> = mm::__kcall_memory_object_grant(object, pid, wronly);
    check_error(TEST, granted, ErrorCode::InvalidArgument, "granted unreadable access")?;
    check_error(TEST, map(1, 1, ERRORS), ErrorCode::NoSuchDeviceOrAddress, "mapped past the end")?;
    // A range that crosses the end of the object maps none of its pages.
    let mapped: Result<(), Error> = map(0, 2, ERRORS);
    check_error(TEST, mapped, ErrorCode::NoSuchDeviceOrAddress, "mapped across the end")?;
    let remapped: Result<(), Error> = (0..2).try_for_each(|index: usize| map(0, 1, ERRORS + index));
    let busy: bool = matches!(remapped, Err(ref error) if error.code == ErrorCode::ResourceBusy);
    check(TEST, !busy, "a failed mapping left a page mapped")?;
    remapped.map_err(|error| Error::new(error.code, "probe after a rejected mapping failed"))?;
    mm::__kcall_munmap_range(pid, page(ERRORS), 2)?;
    let resized: Result<(), Error> = mm::__kcall_memory_object_resize(object, OVERSIZED);
    check_error(TEST, resized, ErrorCode::FileTooLarge, "resized beyond the largest size")?;

    // Access permissions with an unknown bit.
    let args: MemoryObjectMapArgs = MemoryObjectMapArgs {
        object: object.raw(),
        npages: 1,
        vaddr: u32::try_from(BASE + ERRORS * PAGE_SIZE).unwrap_or(u32::MAX),
        access: 1 << 9,
        ..MemoryObjectMapArgs::default()
    };
    let args_raw: u32 = u32::try_from(&args as *const MemoryObjectMapArgs as usize).unwrap_or(0);
    let result: i64 = ::sys::kcall1!(KcallNumber::MemoryObjectMap.into(), args_raw);
    let invalid: bool = result == -i64::from(ErrorCode::InvalidArgument);
    if !invalid {
        ::syslog::error!("test-kernel: memory_object: {TEST}: expected -EINVAL, got {result}");
    }
    check(TEST, invalid, "mapped invalid access permissions")?;

    mm::__kcall_memory_object_destroy(object)?;
    // The C library reports a mapping of a destroyed object, which fails with `ENOENT`, as `EBADF`.
    check_error(TEST, map(0, 1, ERRORS), ErrorCode::NoSuchEntry, "mapped a destroyed object")?;
    let destroyed: Result<(), Error> = mm::__kcall_memory_object_destroy(object);
    check_error(TEST, destroyed, ErrorCode::NoSuchEntry, "destroyed an object twice")
}

//==================================================================================================
// Public Interface
//==================================================================================================

/// A test case: its name, and the function that runs it.
type TestCase = (&'static str, fn() -> Result<(), Error>);

///
/// # Description
///
/// Runs all memory-object kernel call tests, each one even if an earlier one failed.
///
/// # Returns
///
/// Upon successful completion, empty is returned. Otherwise, the error of the first test that
/// failed is returned instead.
///
pub fn run() -> Result<(), Error> {
    const TESTS: [TestCase; 2] = [
        ("shared_aliases", test_shared_aliases),
        ("errors", test_errors),
    ];
    let mut result: Result<(), Error> = Ok(());
    for (name, test) in TESTS {
        let outcome: Result<(), Error> = test();
        match &outcome {
            Ok(()) => ::syslog::info!("test-kernel: memory_object: PASS - {name}"),
            Err(error) => ::syslog::error!("test-kernel: memory_object: FAIL - {name} ({error:?})"),
        }
        result = result.and(outcome);
    }
    result
}
