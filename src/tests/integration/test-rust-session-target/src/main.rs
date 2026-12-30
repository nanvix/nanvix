// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! # Session Target
//!
//! Program that the `session` test of nanvix-test runs through `session-init`. Its arguments select
//! what it does:
//!
//! - `exit <status>`: exits with `status`.
//! - `wait <tag>`: writes [`WAIT_READY`], `tag`, and its process identifier on a line, and waits
//!   until a signal terminates it.
//! - `orphan`: forks a child that holds the ends of a pipe and waits until a signal terminates it,
//!   and exits with 0, so that the child joins the supervisor.

#![no_std]
#![no_main]
#![deny(clippy::all)]
#![deny(clippy::as_conversions)]
#![deny(clippy::unwrap_used)]
#![deny(clippy::expect_used)]

extern crate alloc;
extern crate libc_string;
extern crate nvx;
extern crate nvx_crt0;

use ::alloc::{
    format,
    string::String,
};
use ::core::{
    ffi::CStr,
    sync::atomic::Ordering,
    time::Duration,
};
use ::sys::{
    error::Error,
    kcall::pm,
};
use ::sysapi::{
    ffi::c_int,
    unistd::STDOUT_FILENO,
};
use ::syscall::unistd::{
    bindings,
    fork::do_fork,
    pipe,
    write,
};

/// Exit status of the program when its arguments are invalid, or when one of its steps fails.
const FAILED: c_int = 1;

/// Start of the line that the `wait` mode writes to the console once it runs, before its tag.
const WAIT_READY: &str = "session-target: wait ready";

#[unsafe(no_mangle)]
pub fn main() -> Result<(), Error> {
    match (argument(1), argument(2)) {
        (Some("exit"), Some(status)) => exit(status.parse().unwrap_or(FAILED)),
        (Some("wait"), Some(tag)) => {
            // The tag tells this run apart from earlier ones, whose lines may come later, and the
            // process identifier tells whether `STARTED` named this process.
            let pid: i32 = i32::from(pm::getpid()?);
            let line: String = format!("{WAIT_READY} {tag} {pid}\n");
            write(STDOUT_FILENO, line.as_bytes())?;
            wait_forever()
        },
        (Some("orphan"), None) => {
            // The child shares the pipe, which stays open as long as the child runs.
            let _pipe: [c_int; 2] = pipe()?;
            match do_fork() {
                Ok(0) => wait_forever(),
                Ok(_) => exit(0),
                Err(_) => exit(FAILED),
            }
        },
        _ => exit(FAILED),
    }
}

/// Returns argument `index` of the program, if it has one.
fn argument(index: usize) -> Option<&'static str> {
    let argc: usize = usize::try_from(nvx_crt0::ARGC.load(Ordering::SeqCst)).ok()?;
    let argv: *mut *const u8 = nvx_crt0::ARGV.load(Ordering::SeqCst);
    if index >= argc || argv.is_null() {
        return None;
    }
    // SAFETY: `argv` holds `argc` NUL-terminated strings, which live as long as the program.
    let argument: &CStr = unsafe { CStr::from_ptr((*argv.add(index)).cast()) };
    argument.to_str().ok()
}

/// Waits until a signal terminates the program.
fn wait_forever() -> ! {
    loop {
        let _ = pm::__kcall_sleep(Duration::from_secs(60), None);
    }
}

/// Exits with `status`.
fn exit(status: c_int) -> ! {
    // SAFETY: the program holds no resource that needs cleanup.
    unsafe { bindings::_exit::_exit(status) }
}
