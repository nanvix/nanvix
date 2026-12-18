// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use super::entry_point;
use crate::hal::mem::VirtualAddress;
use ::sys::{
    config::memory_layout::{
        USER_BASE_RAW,
        USER_END_RAW,
    },
    error::ErrorCode,
};

//==================================================================================================
// Constants
//==================================================================================================

/// Lowest non-canonical address of the 48-bit virtual address space of x86_64.
const NON_CANONICAL_RAW: u64 = 1 << 47;

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Checks whether [`entry_point()`] accepted or rejected an entry point as expected.
///
/// # Parameters
///
/// - `case`: Description of the tested case.
/// - `e_entry`: Entry point recorded in the ELF header.
/// - `load_base`: Offset by which the image is relocated.
/// - `accept`: Whether [`entry_point()`] should accept the entry point.
///
/// # Returns
///
/// `true` if [`entry_point()`] behaved as expected, `false` otherwise.
///
fn check(case: &str, e_entry: usize, load_base: usize, accept: bool) -> bool {
    match entry_point(e_entry, load_base) {
        Ok(entry) if accept && entry == VirtualAddress::new(e_entry.wrapping_add(load_base)) => {
            true
        },
        Err(error) if !accept && error.code == ErrorCode::BadFile => true,
        Ok(entry) => {
            error!("unexpected entry point (case={case}, entry={entry:?})");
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

/// Tests if [`entry_point()`] accepts the entry points that lie in user space, relocated or not, and
/// rejects the entry points below and above user space.
fn test_entry_point_user_space() -> bool {
    let mut passed: bool = true;

    passed &= check("first user byte", USER_BASE_RAW, 0, true);
    passed &= check("relocated", 0, USER_BASE_RAW, true);
    passed &= check("last user byte", USER_END_RAW - 1, 0, true);
    passed &= check("below user space", USER_BASE_RAW - 1, 0, false);
    passed &= check("user end", USER_END_RAW, 0, false);

    passed
}

/// Tests if [`entry_point()`] rejects an entry point that overflows the address space when the
/// image is relocated.
fn test_entry_point_overflow() -> bool {
    check("overflow", usize::MAX, USER_BASE_RAW, false)
}

/// Tests if [`entry_point()`] rejects a non-canonical entry point, at which a 64-bit kernel cannot
/// return to user mode.
fn test_entry_point_non_canonical() -> bool {
    // A 32-bit kernel has no addresses that wide, so there is nothing to check there.
    match usize::try_from(NON_CANONICAL_RAW) {
        Ok(e_entry) => check("non-canonical", e_entry, 0, false),
        Err(_) => true,
    }
}

/// Runs all in-kernel tests of the ELF loader.
pub fn test() -> bool {
    let mut passed: bool = true;

    passed &= run_test!(test_entry_point_user_space);
    passed &= run_test!(test_entry_point_overflow);
    passed &= run_test!(test_entry_point_non_canonical);

    passed
}
