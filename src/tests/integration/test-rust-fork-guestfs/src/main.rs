// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Configuration
//==================================================================================================

#![no_std]
#![no_main]
#![deny(clippy::all)]
#![deny(clippy::as_conversions)]
#![deny(clippy::unwrap_used)]
#![deny(clippy::expect_used)]

//==================================================================================================
// Modules
//==================================================================================================

/// Must come first.
extern crate alloc;
extern crate libc_string;
extern crate nvx;
extern crate nvx_crt0;

mod tests;

//==================================================================================================
// Imports
//==================================================================================================

use ::sys::{
    error::Error,
    kcall::pm,
};

//==================================================================================================
// Types
//==================================================================================================

/// A test module: its name, and the function that runs it.
type Module = (&'static str, fn() -> Result<(), Error>);

//==================================================================================================
// Constants
//==================================================================================================

/// Exit status of the parent process once every test module passed.
///
/// Success is signaled through a distinctive non-zero exit status rather than a stdout marker, so
/// the test harness can assert on an exact value. As in `test-rust-kernel`, no error code, signal,
/// or failure of the kernel gives this status, so that no failure can pass for success.
const SUCCESS_EXIT_STATUS: i32 = 210;

/// Exit status of the parent process when the first test module fails. As in `test-rust-kernel`,
/// the module at index `i` of [`tests::MODULES`] makes it exit with
/// `FIRST_FAILURE_EXIT_STATUS + i`, so that the status names it.
const FIRST_FAILURE_EXIT_STATUS: i32 = SUCCESS_EXIT_STATUS + 1;

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Runs the test modules in order, and stops at the first one that fails.
///
/// # Returns
///
/// [`SUCCESS_EXIT_STATUS`] if every module passed. Otherwise, the exit status of the module that
/// failed.
///
fn run_modules() -> i32 {
    for (status, (name, run)) in (FIRST_FAILURE_EXIT_STATUS..).zip(tests::MODULES) {
        if let Err(error) = run() {
            ::syslog::error!(
                "test-fork-guestfs: module {name} failed (error={error:?}, exit_status={status})"
            );
            return status;
        }
    }

    SUCCESS_EXIT_STATUS
}

#[unsafe(no_mangle)]
pub fn main() -> Result<(), Error> {
    let status: i32 = run_modules();

    // Only the parent process reaches this point; the child terminates via `exit()` inside the
    // test. Exit with the status directly, as returning from this function can only exit with zero
    // or with an error code, which a failing test could return as well.
    pm::__kcall_exit(status)?
}
