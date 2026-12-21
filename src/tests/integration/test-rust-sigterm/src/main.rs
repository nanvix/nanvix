// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! # SIGTERM Test Program
//!
//! Program that a KILL request naming `SIGTERM` stops. It handles `SIGTERM`, and then exits with
//! [`HANDLED_EXIT_STATUS`], or it ignores `SIGTERM` if its first argument is `ignore`, so that only
//! a `SIGKILL` stops it. It writes `ready` once its disposition of `SIGTERM` is set, and then
//! waits for `SIGTERM` on its standard input, which the test leaves open.

#![no_std]
#![no_main]

//==================================================================================================
// Imports
//==================================================================================================

extern crate alloc;
extern crate libc_string;
extern crate nvx;
extern crate nvx_crt0;

use ::core::{
    ffi::CStr,
    ptr,
    sync::atomic::Ordering,
};
use ::sys::{
    error::Error,
    kcall::pm,
    pm::{
        SIG_IGN,
        SigAction,
    },
};
use ::sysapi::{
    ffi::c_int,
    signal::SIGTERM,
    unistd::{
        STDIN_FILENO,
        STDOUT_FILENO,
    },
};
use ::syscall::unistd;

//==================================================================================================
// Constants
//==================================================================================================

/// Exit status of the program once it handled `SIGTERM`.
const HANDLED_EXIT_STATUS: i32 = 42;

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Handler of `SIGTERM`, which exits with [`HANDLED_EXIT_STATUS`] at once (`_exit()` is
/// async-signal-safe): a flag that the program checked before it blocks on its standard input would
/// miss a `SIGTERM` that arrives in between.
extern "C" fn on_sigterm(_signum: c_int) {
    let _ = unistd::_exit(HANDLED_EXIT_STATUS);
}

/// Returns the address of [`on_sigterm`] for the `sa_handler` slot of a `SigAction`.
#[allow(clippy::as_conversions)]
fn on_sigterm_addr() -> usize {
    on_sigterm as *const () as usize
}

/// Returns whether the first argument of the program is `ignore`.
fn ignores_sigterm() -> bool {
    let argc: i32 = nvx_crt0::ARGC.load(Ordering::SeqCst);
    let argv: *mut *const u8 = nvx_crt0::ARGV.load(Ordering::SeqCst);
    if argv.is_null() || argc < 2 {
        return false;
    }
    // SAFETY: the runtime stores `argc` valid pointers to NUL-terminated arguments in `argv`.
    let argument: *const u8 = unsafe { *argv.add(1) };
    if argument.is_null() {
        return false;
    }
    // SAFETY: `argument` points to a NUL-terminated argument that lives as long as the program.
    unsafe { CStr::from_ptr(argument.cast()) }.to_bytes() == b"ignore"
}

#[unsafe(no_mangle)]
pub fn main() -> Result<(), Error> {
    let handler: usize = if ignores_sigterm() {
        SIG_IGN
    } else {
        on_sigterm_addr()
    };
    let action: SigAction = SigAction {
        sa_handler: handler,
        sa_mask: 0,
        sa_flags: 0,
        sa_sigaction: 0,
    };
    // SAFETY: `action` is a valid `SigAction`, and the old-action pointer is null.
    unsafe { pm::__kcall_sigaction(SIGTERM, &raw const action, ptr::null_mut()) }?;
    unistd::write(STDOUT_FILENO, b"ready\n")?;

    // SIGTERM interrupts the read, and its handler exits. An ignored SIGTERM does not.
    let mut buffer: [u8; 64] = [0; 64];
    loop {
        if let Ok(0) = unistd::read(STDIN_FILENO, &mut buffer) {
            return Ok(());
        }
    }
}
