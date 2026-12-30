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

use ::alloc::string::String;
use ::core::{
    fmt::Write,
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
use ::sysapi::{
    ffi::{
        c_int,
        c_void,
    },
    unistd::{
        STDIN_FILENO,
        STDOUT_FILENO,
    },
};
use ::syscall::{
    safe::{
        FileSystem,
        FileSystemPath,
        RegularFile,
        RegularFileOpenFlags,
    },
    unistd::{
        self,
        bindings::getentropy::getentropy,
    },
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

/// Flag passed by the test harness to mount hostfs and hold a host file open when the workload
/// requests the snapshot, which the VMM must then refuse.
const HOSTFS_OPEN_FLAG: &[u8] = b"--hostfs-open";

/// Flag passed by the test harness to mount hostfs and use it before the snapshot, closing the
/// host file again, and to use it again after the restore.
const HOSTFS_IDLE_FLAG: &[u8] = b"--hostfs-idle";

/// Host file that the hostfs modes read, which the build creates in the mounted host directory.
const HOSTFS_FILE: &str = "/mnt/input.txt";

/// Line printed once the workload holds the host file open, right before it requests the snapshot.
const HOSTFS_OPEN_MARKER: &[u8] = b"hostfs file open\n";

/// Flag passed by the test harness to request the snapshot first thing, before any request to
/// vfsd, while replies of the host to the startup of the daemons may still be in transit.
const EARLY_FLAG: &[u8] = b"--early";

/// Flag passed by the test harness to read the standard input to its end after the restore. The
/// snapshot-restore executor keeps the input of the save phase open, and ends that of the restore
/// phase at once: vfsd learns of that end only from the restoring host, under the console-input
/// subscription that vfsd took before the snapshot.
const READ_STDIN_FLAG: &[u8] = b"--read-stdin";

/// The snapshot-restore executor waits two seconds before restoring.
const MIN_SNAPSHOT_AGE: Duration = Duration::from_secs(1);

/// Number of random bytes that the workload prints before the snapshot and after each restore.
const ENTROPY_SAMPLE_SIZE: usize = 32;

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
/// The workload prints a sample of `getentropy()` output before the snapshot and after each
/// restore, so that the executor can check that cold boots and restores of the same snapshot do
/// not share a random stream.
///
/// With `--hostfs-open`, the workload mounts hostfs and requests the snapshot while it holds a
/// host file open: the VMM refuses the snapshot and ends the VM, so `pm::snapshot()` never
/// returns. With `--hostfs-idle`, it mounts hostfs and reads a host file before the snapshot,
/// closing the file again, so the VMM takes the snapshot; the restored guest then reads the host
/// file again through the hostfs worker of the restoring host.
///
/// With `--early`, the workload requests the snapshot before any request to vfsd, without printing
/// a sample first, while replies of the host to the startup of the daemons may still be in transit:
/// the VMM then reports the snapshot busy, and the kernel requests it again once they arrived.
///
/// With `--read-stdin`, the workload reads its standard input to its end after the restore, which
/// waits for good unless the restoring host keeps the console-input subscription of vfsd, and
/// writes what it read to its standard output, instead of a sample.
///
#[unsafe(no_mangle)]
pub fn main() -> Result<(), Error> {
    if !should_snapshot() {
        return Ok(());
    }
    let hostfs_open: bool = has_flag(HOSTFS_OPEN_FLAG);
    let hostfs_idle: bool = has_flag(HOSTFS_IDLE_FLAG);

    if !has_flag(EARLY_FLAG) {
        print_entropy_sample()?;
    }
    let (before, monotonic_before): (SystemTime, SystemTime) = sample_clocks()?;
    let open_file: Option<RegularFile> = if hostfs_open {
        ::syscall::sys::mount::mount("", "/mnt", "hostfs", 0)?;
        let file: RegularFile = open_host_file()?;
        unistd::write(STDOUT_FILENO, HOSTFS_OPEN_MARKER)?;
        Some(file)
    } else {
        if hostfs_idle {
            ::syscall::sys::mount::mount("", "/mnt", "hostfs", 0)?;
            read_host_file()?;
        }
        None
    };
    ::sys::kcall::pm::snapshot()?;

    if open_file.is_some() {
        return Err(Error::new(ErrorCode::IoErr, "snapshot taken while a host file was open"));
    }

    if should_loop_after_snapshot() {
        // Spin forever so guest exit cannot mask a host-side snapshot-completion hang.
        loop {
            ::core::hint::spin_loop();
        }
    }

    if hostfs_idle {
        read_host_file()?;
    }
    if has_flag(READ_STDIN_FLAG) {
        read_stdin_to_end()?;
    } else {
        print_entropy_sample()?;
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

/// Opens the host file of the hostfs modes for reading.
fn open_host_file() -> Result<RegularFile, Error> {
    let pathname: FileSystemPath = FileSystemPath::new(HOSTFS_FILE)?;
    FileSystem::open_regular_file(&pathname, &RegularFileOpenFlags::read_only(), None)
}

/// Reads the host file of the hostfs modes, and closes it again.
fn read_host_file() -> Result<(), Error> {
    let file: RegularFile = open_host_file()?;
    let mut buffer: [u8; 64] = [0; 64];
    if file.read(&mut buffer)? == 0 {
        return Err(Error::new(ErrorCode::IoErr, "host file is empty"));
    }
    Ok(())
}

/// Reads the standard input until a read returns its end, and writes what it read to the standard
/// output.
fn read_stdin_to_end() -> Result<(), Error> {
    let mut buffer: [u8; 64] = [0; 64];
    loop {
        let count: usize = unistd::read(STDIN_FILENO, &mut buffer)? as usize;
        if count == 0 {
            return Ok(());
        }
        unistd::write(STDOUT_FILENO, &buffer[..count])?;
    }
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

/// Prints `getentropy()` output in hexadecimal to stdout, for host-side comparison between runs.
fn print_entropy_sample() -> Result<(), Error> {
    let mut sample: [u8; ENTROPY_SAMPLE_SIZE] = [0; ENTROPY_SAMPLE_SIZE];
    // SAFETY: `sample` is a valid and writable buffer of `ENTROPY_SAMPLE_SIZE` bytes.
    let status: c_int = unsafe { getentropy(sample.as_mut_ptr().cast::<c_void>(), sample.len()) };
    if status != 0 {
        return Err(Error::new(ErrorCode::IoErr, "getentropy() failed"));
    }

    let mut line: String = String::from("getentropy: ");
    for byte in sample {
        write!(line, "{byte:02x}").map_err(|_| Error::new(ErrorCode::IoErr, "format failed"))?;
    }
    line.push('\n');
    unistd::write(STDOUT_FILENO, line.as_bytes())?;
    Ok(())
}
