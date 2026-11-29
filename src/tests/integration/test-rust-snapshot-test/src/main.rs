// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Configuration
//==================================================================================================

#![no_std]
#![no_main]
#![deny(clippy::all)]

//==================================================================================================
// Imports
//==================================================================================================

extern crate alloc;
extern crate libc_string;
extern crate nvx;
extern crate nvx_crt0;

use ::core::{
    sync::atomic::Ordering,
    time::Duration,
};
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    time::SystemTime,
};

//==================================================================================================
// Constants
//==================================================================================================

/// Sentinel exit-code returned after the restored guest validates its clocks. The save phase
/// exits with zero in the VMM, before the snapshot call returns. `BrokenPipe` (POSIX `EPIPE` = 32)
/// distinguishes successful restore from that host-side exit.
const SNAPSHOT_RESTORE_SENTINEL: ErrorCode = ErrorCode::BrokenPipe;

/// Flag passed by the test harness to request that the workload trigger a snapshot.
const SNAPSHOT_FLAG: &[u8] = b"--snapshot";

/// Flag passed by the test harness to keep the guest running indefinitely after
/// `pm::snapshot()` returns, so any clean host exit must originate from the snapshot-completion
/// path rather than guest termination.
const NO_EXIT_FLAG: &[u8] = b"--no-exit";

/// The snapshot-restore executor waits two seconds before restoring.
const MIN_SNAPSHOT_AGE: Duration = Duration::from_secs(1);

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Returns `true` if `--snapshot` was passed as a command-line argument.
fn should_snapshot() -> bool {
    has_flag(SNAPSHOT_FLAG)
}

/// Returns `true` if `--no-exit` was passed as a command-line argument.
fn should_loop_after_snapshot() -> bool {
    has_flag(NO_EXIT_FLAG)
}

/// Returns `true` if `flag` appears as a standalone argument (followed by a NUL terminator) in
/// `argv`.
fn has_flag(flag: &[u8]) -> bool {
    let argc: i32 = nvx_crt0::ARGC.load(Ordering::SeqCst);
    let argv: *mut *const u8 = nvx_crt0::ARGV.load(Ordering::SeqCst);

    if argv.is_null() || argc <= 1 {
        return false;
    }

    for i in 1..argc {
        let ptr: *const u8 = unsafe { *argv.add(i as usize) };
        if ptr.is_null() {
            continue;
        }
        let mut matches: bool = true;
        for (j, &expected) in flag.iter().enumerate() {
            let byte: u8 = unsafe { *ptr.add(j) };
            if byte == 0 || byte != expected {
                matches = false;
                break;
            }
        }
        if matches && unsafe { *ptr.add(flag.len()) } == 0 {
            return true;
        }
    }

    false
}

///
/// # Description
///
/// Minimal integration-test workload for the snapshot save / restore lifecycle. When invoked
/// with `--snapshot` it calls `pm::snapshot()` and, on return, exits with
/// `SNAPSHOT_RESTORE_SENTINEL` to mark that the post-snapshot region executed. Without the
/// flag it exits successfully (`Ok(())`) so the workload can also be used in non-snapshot
/// configurations.
///
/// Only the restored guest returns from `pm::snapshot()`. It checks that monotonic time has not
/// decreased and that wall-clock time includes the delay imposed by the snapshot-restore executor,
/// then exits with the sentinel.
///
#[unsafe(no_mangle)]
pub fn main() -> Result<(), Error> {
    if !should_snapshot() {
        return Ok(());
    }

    let (before, monotonic_before): (SystemTime, SystemTime) = sample_clocks()?;
    ::sys::kcall::pm::snapshot()?;

    if should_loop_after_snapshot() {
        // Spin forever so guest exit cannot mask a host-side snapshot-completion hang.
        loop {
            ::core::hint::spin_loop();
        }
    }

    let (after, monotonic_after): (SystemTime, SystemTime) = sample_clocks()?;
    let elapsed: Duration = after
        .checked_sub(&before)
        .expect("wall clock went backwards");
    let monotonic_elapsed: Duration = monotonic_after
        .checked_sub(&monotonic_before)
        .expect("monotonic clock decreased across restore");
    let snapshot_age: Duration = elapsed
        .checked_sub(monotonic_elapsed)
        .expect("wall clock must advance at least as far as monotonic time");
    assert!(snapshot_age >= MIN_SNAPSHOT_AGE, "only wall clock must include the snapshot's age");

    Err(Error::new(SNAPSHOT_RESTORE_SENTINEL, "post-snapshot region executed"))
}

/// Records the guest clock for host-side comparison with the restore time.
fn sample_clocks() -> Result<(SystemTime, SystemTime), Error> {
    let mut realtime: SystemTime = SystemTime::default();
    let mut monotonic: SystemTime = SystemTime::default();
    ::sys::kcall::pm::__kcall_getmonotonic(&mut monotonic)?;
    ::sys::kcall::pm::__kcall_gettime(&mut realtime)?;
    let message =
        alloc::format!("snapshot clocks: realtime={realtime:?}, monotonic={monotonic:?}\n");
    ::sys::kcall::debug::__kcall_debug(message.as_ptr(), message.len())?;
    Ok((realtime, monotonic))
}
