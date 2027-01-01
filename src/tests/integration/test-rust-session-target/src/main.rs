// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! # Session Target
//!
//! Program that the `session` test of nanvix-test runs through `session-init`. Its arguments select
//! what it does:
//!
//! - `exit <status>`: exits with `status`.
//! - `wait <tag>`: ignores the realtime signals, writes [`WAIT_READY`], `tag`, and its process
//!   identifier on a line, and waits until a signal terminates it.
//! - `orphan [child]`: fails unless procd reaped `child`, the child of a previous run, if given,
//!   takes a lock on its own file, which fails while the child of a previous run holds it, forks a
//!   child that holds the lock and waits until a signal terminates it, fails unless the lock stays
//!   held once it closed its own descriptor, writes [`ORPHAN_CHILD`] and the child on a line, and
//!   exits with 0, so that the child joins the supervisor.
//! - `lock [child]`: checks `child` and takes the same lock, and exits with 0.
//! - `group`: ignores `SIGTERM`, forks a child that writes [`GROUP_READY`] once it takes the signal
//!   and waits until a signal terminates it, and exits with 0 once the child died of a signal, so
//!   that only a `SIGTERM` to its process group ends it.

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
use ::proc::{
    WaitOutcome,
    WaitTarget,
};
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    kcall::pm,
    pm::{
        ProcessIdentifier,
        SigAction,
    },
};
use ::sysapi::{
    fcntl::file_access_mode::O_RDONLY,
    ffi::c_int,
    signal::{
        SIG_DFL,
        SIG_IGN,
        SIGRTMAX,
        SIGRTMIN,
        SIGTERM,
    },
    sys_file::{
        LOCK_EX,
        LOCK_NB,
    },
    unistd::STDOUT_FILENO,
};
use ::syscall::{
    fcntl::open,
    sys::file::flock,
    unistd::{
        bindings,
        close,
        fork::do_fork,
        write,
    },
};

/// Exit status of the program when its arguments are invalid, or when one of its steps fails.
const FAILED: c_int = 1;

/// Start of the line that the `wait` mode writes to the console once it runs, before its tag.
const WAIT_READY: &str = "session-target: wait ready";

/// Start of the line that the `orphan` mode writes to the console, before the child that it forked.
const ORPHAN_CHILD: &str = "session-target: orphan child";

/// Line that the child of the `group` mode writes to the console once `SIGTERM` would end it.
const GROUP_READY: &str = "session-target: group ready\n";

#[unsafe(no_mangle)]
pub fn main() -> Result<(), Error> {
    match (argument(1), argument(2)) {
        (Some("exit"), Some(status)) => exit(status.parse().unwrap_or(FAILED)),
        (Some("wait"), Some(tag)) => {
            // The test sends a burst of realtime signals, which must not end the program.
            for signum in SIGRTMIN..=SIGRTMAX {
                set_action(signum, SIG_IGN)?;
            }
            // The tag tells this run apart from earlier ones, whose lines may come later, and the
            // process identifier tells whether `STARTED` named this process.
            let pid: i32 = i32::from(pm::getpid()?);
            let line: String = format!("{WAIT_READY} {tag} {pid}\n");
            write(STDOUT_FILENO, line.as_bytes())?;
            wait_forever()
        },
        (Some("orphan"), child) => {
            // The child shares the lock, which the next run takes only once the child is gone and
            // vfsd released its descriptors, and checks that procd reaped the child too.
            reaped(child)?;
            let held: c_int = lock()?;
            match do_fork() {
                Ok(0) => wait_forever(),
                Ok(child) => {
                    // The child holds the lock through the descriptor that it inherited, so a new
                    // lock fails with `EAGAIN` once this process closed its own.
                    close(held)?;
                    let probe: c_int = open(argument(0).unwrap_or_default(), O_RDONLY, 0)?;
                    match flock(probe, LOCK_EX | LOCK_NB) {
                        Ok(()) => exit(FAILED),
                        Err(error) if error.code != ErrorCode::TryAgain => return Err(error),
                        Err(_) => close(probe)?,
                    }
                    let line: String = format!("{ORPHAN_CHILD} {child}\n");
                    write(STDOUT_FILENO, line.as_bytes())?;
                    exit(0)
                },
                Err(code) => Err(Error::new(code, "failed to fork the orphan")),
            }
        },
        (Some("lock"), child) => {
            reaped(child)?;
            lock()?;
            exit(0)
        },
        (Some("group"), None) => {
            // The child shares the process group, to which a `CANCEL` sends its signal.
            set_action(SIGTERM, SIG_IGN)?;
            match do_fork() {
                Ok(0) => {
                    set_action(SIGTERM, SIG_DFL)?;
                    write(STDOUT_FILENO, GROUP_READY.as_bytes())?;
                    wait_forever()
                },
                Ok(child) => {
                    let signaled: i32 = ErrorCode::Interrupted.get();
                    match ::proc::wait(WaitTarget::Pid(ProcessIdentifier::from(child)), 0) {
                        Ok(WaitOutcome::Reaped { status, .. }) if status == signaled => exit(0),
                        _ => exit(FAILED),
                    }
                },
                Err(_) => exit(FAILED),
            }
        },
        _ => exit(FAILED),
    }
}

/// Fails unless procd reaped the process `child`, which a previous run left behind, if any.
fn reaped(child: Option<&str>) -> Result<(), Error> {
    let Some(child) = child else {
        return Ok(());
    };
    let child: i32 = child
        .parse()
        .map_err(|_| Error::new(ErrorCode::InvalidArgument, "invalid process identifier"))?;
    match ::proc::getpgid(ProcessIdentifier::from(child)) {
        Ok(_) => {
            Err(Error::new(ErrorCode::ResourceBusy, "the child of a previous run is still there"))
        },
        Err(error) if error.code == ErrorCode::NoSuchProcess => Ok(()),
        Err(error) => Err(error),
    }
}

/// Takes a lock on the file of the program, without waiting for it, and returns its descriptor.
fn lock() -> Result<c_int, Error> {
    let lock: c_int = open(argument(0).unwrap_or_default(), O_RDONLY, 0)?;
    flock(lock, LOCK_EX | LOCK_NB).map(|()| lock)
}

/// Sets the action of signal `signum` to `handler`, such as [`SIG_IGN`].
fn set_action(signum: c_int, handler: usize) -> Result<(), Error> {
    let action: SigAction = SigAction {
        sa_handler: handler,
        ..SigAction::default()
    };
    // SAFETY: `action` is a valid signal action, and the old-action pointer is null.
    unsafe { pm::__kcall_sigaction(signum, &raw const action, ::core::ptr::null_mut()) }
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
