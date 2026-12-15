// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::hal::mem::{
    KernelAddress,
    UserAddress,
    VirtualAddress,
};
use ::arch::mem::PAGE_SIZE;
use ::core::fmt::Debug;
use ::sys::{
    config::memory_layout::{
        KERNEL_BASE,
        KERNEL_BASE_RAW,
        USER_BASE,
        USER_BASE_RAW,
        USER_END,
        USER_END_RAW,
    },
    error::{
        Error,
        ErrorCode,
    },
};

//==================================================================================================
// Constants
//==================================================================================================

/// Raw address of the last page of user space.
const LAST_USER_PAGE_RAW: usize = USER_END_RAW - PAGE_SIZE;

/// Address of the last page of user space.
const LAST_USER_PAGE: VirtualAddress = VirtualAddress::new(LAST_USER_PAGE_RAW);

/// Size of user space in bytes.
const USER_SIZE: usize = USER_END_RAW - USER_BASE_RAW;

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Checks whether a constructor accepted or rejected an address as expected.
///
/// # Parameters
///
/// - `case`: Description of the tested case.
/// - `result`: Result of the constructor.
/// - `accept`: Whether the constructor should accept the address.
///
/// # Returns
///
/// `true` if the constructor behaved as expected, `false` otherwise.
///
fn check<T: Debug>(case: &str, result: Result<T, Error>, accept: bool) -> bool {
    match result {
        Ok(_) if accept => true,
        Err(error) if !accept && error.code == ErrorCode::BadAddress => true,
        Ok(addr) => {
            error!("accepted an invalid address (case={case}, addr={addr:?})");
            false
        },
        Err(error) => {
            error!("unexpected error (case={case}, error={error:?})");
            false
        },
    }
}

//==================================================================================================
// Tests
//==================================================================================================

/// Tests if [`UserAddress::new()`] accepts the first and last pages of user space, and rejects the
/// addresses around user space, including the kernel base.
fn test_user_address_new() -> bool {
    let mut passed: bool = true;

    passed &= check("first user page", UserAddress::new(USER_BASE), true);
    passed &= check("last user page", UserAddress::new(LAST_USER_PAGE), true);
    passed &=
        check("last user byte", UserAddress::new(VirtualAddress::new(USER_END_RAW - 1)), true);
    passed &= check("kernel base", UserAddress::new(KERNEL_BASE), false);
    passed &=
        check("below user space", UserAddress::new(VirtualAddress::new(USER_BASE_RAW - 1)), false);
    passed &= check("user end", UserAddress::new(USER_END), false);

    passed
}

/// Tests if [`UserAddress::from_region()`] accepts the regions that lie entirely in user space, and
/// rejects empty regions and the regions that cross the bounds of user space.
fn test_user_address_from_region() -> bool {
    let mut passed: bool = true;

    passed &= check("first user page", UserAddress::from_region(USER_BASE, PAGE_SIZE), true);
    passed &= check("last user page", UserAddress::from_region(LAST_USER_PAGE, PAGE_SIZE), true);
    passed &= check("user space", UserAddress::from_region(USER_BASE, USER_SIZE), true);
    passed &= check("empty region", UserAddress::from_region(USER_BASE, 0), false);
    passed &= check("kernel base", UserAddress::from_region(KERNEL_BASE, PAGE_SIZE), false);
    passed &= check(
        "across user base",
        UserAddress::from_region(VirtualAddress::new(USER_BASE_RAW - 1), 2),
        false,
    );
    passed &=
        check("across user end", UserAddress::from_region(LAST_USER_PAGE, PAGE_SIZE + 1), false);

    passed
}

/// Tests if [`UserAddress::from_region()`] rejects a region whose end overflows the virtual address
/// space, even though the end would wrap around to the first byte of user space.
fn test_user_address_from_region_overflow() -> bool {
    let size: usize = (usize::MAX - LAST_USER_PAGE_RAW) + USER_BASE_RAW + 2;
    check("overflow", UserAddress::from_region(LAST_USER_PAGE, size), false)
}

/// Tests if [`KernelAddress::new()`] accepts the kernel base and the addresses around user space,
/// and rejects the first and last pages of user space.
fn test_kernel_address_new() -> bool {
    let mut passed: bool = true;

    passed &= check("kernel base", KernelAddress::new(KERNEL_BASE), true);
    passed &=
        check("below user space", KernelAddress::new(VirtualAddress::new(USER_BASE_RAW - 1)), true);
    passed &= check("user end", KernelAddress::new(USER_END), true);
    passed &= check("first user page", KernelAddress::new(USER_BASE), false);
    passed &= check("last user page", KernelAddress::new(LAST_USER_PAGE), false);
    passed &=
        check("last user byte", KernelAddress::new(VirtualAddress::new(USER_END_RAW - 1)), false);

    passed
}

/// Tests if [`KernelAddress::from_region()`] accepts the regions that lie entirely below or above
/// user space, and rejects empty regions and the regions that overlap user space.
fn test_kernel_address_from_region() -> bool {
    let mut passed: bool = true;

    passed &= check("kernel base", KernelAddress::from_region(KERNEL_BASE, PAGE_SIZE), true);
    passed &= check(
        "below user space",
        KernelAddress::from_region(KERNEL_BASE, USER_BASE_RAW - KERNEL_BASE_RAW),
        true,
    );
    passed &= check(
        "above user space",
        KernelAddress::from_region(USER_END, usize::MAX - USER_END_RAW + 1),
        true,
    );
    passed &= check("empty region", KernelAddress::from_region(KERNEL_BASE, 0), false);
    passed &= check(
        "across user base",
        KernelAddress::from_region(VirtualAddress::new(USER_BASE_RAW - 1), 2),
        false,
    );
    passed &= check(
        "across user end",
        KernelAddress::from_region(VirtualAddress::new(USER_END_RAW - 1), 2),
        false,
    );
    // The first and last bytes of this region lie in kernel space, but the region spans user space.
    passed &= check(
        "around user space",
        KernelAddress::from_region(
            VirtualAddress::new(USER_BASE_RAW - PAGE_SIZE),
            USER_SIZE + 2 * PAGE_SIZE,
        ),
        false,
    );

    passed
}

/// Tests if [`KernelAddress::from_region()`] rejects a region whose end overflows the virtual
/// address space, even though the end would wrap around to the kernel base.
fn test_kernel_address_from_region_overflow() -> bool {
    let size: usize = (usize::MAX - USER_END_RAW) + KERNEL_BASE_RAW + 2;
    check("overflow", KernelAddress::from_region(USER_END, size), false)
}

/// Runs all in-kernel tests of [`UserAddress`] and [`KernelAddress`].
pub fn test() -> bool {
    let mut passed: bool = true;

    passed &= run_test!(test_user_address_new);
    passed &= run_test!(test_user_address_from_region);
    passed &= run_test!(test_user_address_from_region_overflow);
    passed &= run_test!(test_kernel_address_new);
    passed &= run_test!(test_kernel_address_from_region);
    passed &= run_test!(test_kernel_address_from_region_overflow);

    passed
}
