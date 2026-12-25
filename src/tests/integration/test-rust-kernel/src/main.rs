// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

#![no_std]
#![no_main]

//==================================================================================================
// Imports
//==================================================================================================

extern crate alloc;
extern crate libc_string;
extern crate nvx;
extern crate nvx_crt0;

use ::sys::{
    error::Error,
    kcall::pm,
};

//==================================================================================================
// Modules
//==================================================================================================

mod copy_to_user;
mod debug;
mod demand_paging;
mod detach;
mod direction_flag;
mod duplicate;
mod getppid;
mod lifecycle;
mod memory_object;
mod message_type;
mod mmio_isolation;
mod mmio_ramfs;
mod push_interrupt;
mod recv_guarded;
mod rendezvous;
mod signal_epoch;
mod source_spoofing;
mod thread_create_args;
mod thread_stacks;
mod timer_wait;
mod tls;
mod transfer_buffers;

//==================================================================================================
// Types
//==================================================================================================

/// A test module: its name, and the function that runs it.
type Module = (&'static str, fn() -> Result<(), Error>);

//==================================================================================================
// Constants
//==================================================================================================

/// Test modules, in the order in which they run.
const MODULES: &[Module] = &[
    ("lifecycle", lifecycle::run),
    ("detach", detach::run),
    ("duplicate", duplicate::run),
    ("getppid", getppid::run),
    ("mmio_ramfs", mmio_ramfs::run),
    ("mmio_isolation", mmio_isolation::run),
    ("tls", tls::run),
    ("direction_flag", direction_flag::run),
    ("signal_epoch", signal_epoch::run),
    ("recv_guarded", recv_guarded::run),
    ("demand_paging", demand_paging::run),
    ("thread_stacks", thread_stacks::run),
    ("rendezvous", rendezvous::run),
    ("push_interrupt", push_interrupt::run),
    ("source_spoofing", source_spoofing::run),
    ("message_type", message_type::run),
    ("thread_create_args", thread_create_args::run),
    ("copy_to_user", copy_to_user::run),
    ("transfer_buffers", transfer_buffers::run),
    ("timer_wait", timer_wait::run),
    ("memory_object", memory_object::run),
    ("debug", debug::run),
];

/// Exit status of this program once every module passed. It is not the exit status of an error code
/// (1 to 143), of a process that a signal terminated (129 to 192), or of a failure of the kernel
/// (200 to 202), so that no failure can pass for success.
const SUCCESS_EXIT_STATUS: i32 = 210;

/// Exit status of this program when the first module fails. The module at index `i` of [`MODULES`]
/// makes it exit with `FIRST_FAILURE_EXIT_STATUS + i` when it fails, so that the status names it.
const FIRST_FAILURE_EXIT_STATUS: i32 = SUCCESS_EXIT_STATUS + 1;

/// Largest exit status of a module: host exit codes fit in a byte, and the Nanvix Daemon reports a
/// larger exit status as 255, which therefore cannot name a module.
const MAX_FAILURE_EXIT_STATUS: i32 = 254;

// Every module must have an exit status of its own.
const _: () = assert!(
    MODULES.len() <= (MAX_FAILURE_EXIT_STATUS - FIRST_FAILURE_EXIT_STATUS + 1) as usize,
    "too many test modules for their exit statuses"
);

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
    for (status, (name, run)) in (FIRST_FAILURE_EXIT_STATUS..).zip(MODULES) {
        if let Err(error) = run() {
            ::syslog::error!(
                "test-kernel: module {name} failed (error={error:?}, exit_status={status})"
            );
            return status;
        }
    }

    SUCCESS_EXIT_STATUS
}

///
/// # Description
///
/// Entry point of the test program. This function runs the kernel interface tests, and exits with
/// [`SUCCESS_EXIT_STATUS`] once they all passed, which also tests that the `expected_exit_code`
/// assertion of nanvix-test works on a nonzero status. A module that fails makes it exit with a
/// status of its own instead (see [`FIRST_FAILURE_EXIT_STATUS`]).
///
/// # Returns
///
/// This function returns only if it fails to exit, with the error of the exit kernel call.
///
#[no_mangle]
pub fn main() -> Result<(), Error> {
    let status: i32 = run_modules();

    // Exit with the status directly, as returning from this function can only exit with zero or
    // with an error code, which a failing module could return as well.
    pm::__kcall_exit(status)?
}
