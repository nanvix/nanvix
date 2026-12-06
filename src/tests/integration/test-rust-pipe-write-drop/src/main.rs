// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Configuration
//==================================================================================================

#![no_std]
#![no_main]
#![deny(clippy::all)]
#![deny(clippy::unwrap_used)]
#![deny(clippy::expect_used)]

//! # Dropped Pipe-Write Regression Test
//!
//! vfsd waits a bounded time for the payload of a write request, and drops the request without a
//! response when the caller does not push the payload in time. These tests send such abandoned
//! requests by hand, as `WriteRequest` messages whose payload is never pushed. vfsd handles requests
//! in order and takes at least [`VFSD_PULL_TIMEOUT`] to drop each of them, so a backlog of abandoned
//! requests makes vfsd reach a later write a known minimum time after the backlog starts. vfsd may
//! drop part of the backlog while it is being sent, so each test checks the timing of the write
//! only if sending the backlog took less time than the margin that this minimum leaves.

//==================================================================================================
// Modules
//==================================================================================================

extern crate alloc;
extern crate libc_string;
extern crate nvx;
extern crate nvx_crt0;

//==================================================================================================
// Imports
//==================================================================================================

use ::alloc::{
    alloc::{
        Layout,
        alloc,
        dealloc,
    },
    vec::Vec,
};
use ::config::memory_layout::USER_THREAD_STACK_SIZE;
use ::core::{
    sync::atomic::{
        AtomicBool,
        AtomicU32,
        Ordering,
    },
    time::Duration,
};
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    ipc::{
        Message,
        RequestToken,
    },
    kcall::{
        ipc,
        pm,
        sched,
    },
    mm::VirtualAddress,
    pm::{
        ProcessIdentifier,
        SA_RESTART,
        SIGUSR1,
        SigAction,
        ThreadCreateArgs,
        ThreadIdentifier,
    },
    time::SystemTime,
};
use ::sysapi::{
    fcntl::file_control_request::F_GETFL,
    ffi::c_int,
    sys_types::{
        c_size_t,
        pid_t,
    },
    sys_wait::{
        wexitstatus,
        wifexited,
    },
    unistd::STDOUT_FILENO,
};
use ::syscall::{
    fcntl::fcntl,
    unistd::{
        bindings,
        close,
        message::WriteRequest,
        pipe,
        read,
        write,
    },
};

//==================================================================================================
// Constants
//==================================================================================================

/// Time that vfsd waits for the payload of a pipe write (`PIPE_REQUEST_PULL_TIMEOUT` in vfsd).
const VFSD_PULL_TIMEOUT: Duration = Duration::from_millis(100);

/// Time that each attempt of a write waits for vfsd to pull its payload (`BULK_PUSH_TIMEOUT` in the
/// syscall library).
const WRITE_PUSH_TIMEOUT: Duration = Duration::from_secs(1);

/// Number of attempts of a write that vfsd keeps dropping (one plus `MAX_DROPPED_WRITE_RETRIES` in
/// the syscall library).
const WRITE_ATTEMPTS: u32 = 4;

/// Abandoned requests queued before a write that vfsd must drop once: vfsd reaches the first
/// attempt of the write 1.2 s or more after the backlog starts, and the second one 0.1 s later.
const RESUBMIT_BACKLOG: u32 = 12;

/// Abandoned requests queued before a write that vfsd must drop every time: vfsd reaches the write
/// 5 s or more after the backlog starts.
const EXHAUST_BACKLOG: u32 = 50;

/// Abandoned requests queued before a write that a signal interrupts during its second attempt:
/// vfsd reaches the write 2 s or more after the backlog starts.
const INTERRUPT_BACKLOG: u32 = 20;

/// Time from the start of the backlog to a signal during the second attempt of the write.
const SECOND_ATTEMPT_SIGNAL: Duration = Duration::from_millis(1500);

/// Time from the start of the backlog to a signal during the last attempt of the write.
const LAST_ATTEMPT_SIGNAL: Duration = Duration::from_millis(3500);

// The attempts of the resubmitted write: vfsd reaches the first one once it expired, and the second
// one before it expires. Each attempt of the exhausted write expired when vfsd reaches it. The
// signals fall in the intended attempt, before vfsd reaches the write, and the push that the kernel
// restarts after the last signal expires before vfsd reaches it too.
const _: () = {
    let pull: u128 = VFSD_PULL_TIMEOUT.as_millis();
    let push: u128 = WRITE_PUSH_TIMEOUT.as_millis();
    let (second, last): (u128, u128) =
        (SECOND_ATTEMPT_SIGNAL.as_millis(), LAST_ATTEMPT_SIGNAL.as_millis());
    assert!(pull * (RESUBMIT_BACKLOG as u128) > push);
    assert!(pull * (RESUBMIT_BACKLOG as u128 + 1) < 2 * push);
    assert!(
        pull * ((EXHAUST_BACKLOG + WRITE_ATTEMPTS - 1) as u128) > WRITE_ATTEMPTS as u128 * push
    );
    assert!(push < second && second < 2 * push && second < pull * (INTERRUPT_BACKLOG as u128));
    assert!(3 * push < last && last < 4 * push && last + push < pull * (EXHAUST_BACKLOG as u128));
};

/// Bytes written by the tests.
const MARKER: &[u8] = b"PIPE-WRITE-DROP";

/// Byte written once a write ended, so that reading the pipe cannot block.
const PROBE: &[u8] = b"!";

//==================================================================================================
// Global Variables
//==================================================================================================

/// Thread identifier of the writer that the signaler interrupts.
static WRITER_TID: AtomicU32 = AtomicU32::new(0);

/// Whether the signaler started its delay.
static SIGNALER_READY: AtomicBool = AtomicBool::new(false);

/// Whether the handler of the interrupting signal ran.
static HANDLED: AtomicBool = AtomicBool::new(false);

//==================================================================================================
// Helpers
//==================================================================================================

/// Fails the running test with `reason` unless `condition` holds.
fn check(condition: bool, reason: &'static str) -> Result<(), Error> {
    if condition {
        return Ok(());
    }
    ::syslog::error!("test-rust-pipe-write-drop: {reason}");
    Err(Error::new(ErrorCode::OperationNotPermitted, reason))
}

/// Reads the clock that bounds rendezvous waits.
fn now() -> Result<SystemTime, Error> {
    let mut time: SystemTime = SystemTime::default();
    pm::__kcall_gettime(&mut time)?;
    Ok(time)
}

/// Returns the time from `earlier` to `later`.
fn between(earlier: SystemTime, later: SystemTime) -> Result<Duration, Error> {
    later
        .checked_sub(&earlier)
        .map_err(|_| Error::new(ErrorCode::InvalidArgument, "the clock went backwards"))
}

/// Sends `count` write requests for `fd` to vfsd without ever pushing their payload.
///
/// Each request has an identifier of its own, released at once, so that a response to any of them
/// would be dropped as stale.
fn abandon_write_requests(fd: c_int, count: u32) -> Result<(), Error> {
    let tid: ThreadIdentifier = pm::__kcall_gettid()?;
    for _ in 0..count {
        let mut request: Message = WriteRequest::build(
            tid,
            fd,
            MARKER.len() as c_size_t,
            [0u8; WriteRequest::BUFFER_SIZE],
            ::syscall::VFS_DESTINATION,
            ::syscall::VFS_MESSAGE_TYPE,
        );
        let token: RequestToken = RequestToken::allocate(tid, ProcessIdentifier::VFSD)?;
        token.identifier().write_to(&mut request);
        ipc::__kcall_send(&request)?;
    }
    Ok(())
}

/// Records the delivery of the interrupting signal.
extern "C" fn handle_signal(_signum: i32) {
    HANDLED.store(true, Ordering::SeqCst);
}

/// Sends the interrupting signal to the writer `delay_ms` milliseconds after it starts.
extern "C" fn signaler(delay_ms: usize) -> usize {
    SIGNALER_READY.store(true, Ordering::SeqCst);
    let delay: Duration = Duration::from_millis(delay_ms as u64);
    let signaled: Result<(), Error> = pm::__kcall_sleep(delay, None)
        .and_then(|()| ThreadIdentifier::try_from(WRITER_TID.load(Ordering::SeqCst)))
        .and_then(|writer| pm::__kcall_kill_thread(writer, SIGUSR1 as i32));
    match signaled {
        Ok(()) => 0,
        Err(error) => {
            ::syslog::error!("test-rust-pipe-write-drop: signaler failed (error={error:?})");
            1
        },
    }
}

/// A thread that sends a caught `SIGUSR1` to the calling thread after a delay.
struct Signaler {
    tid: ThreadIdentifier,
    stack: *mut u8,
    layout: Layout,
    previous: SigAction,
}

impl Signaler {
    /// Catches `SIGUSR1` with `flags`, and starts a thread that sends it to the calling thread
    /// `delay` after this function returns.
    fn start(delay: Duration, flags: i32) -> Result<Self, Error> {
        let action: SigAction = SigAction {
            sa_handler: handle_signal as *const () as usize,
            sa_flags: flags,
            ..SigAction::default()
        };
        let mut previous: SigAction = SigAction::default();
        // SAFETY: both actions are valid for the duration of the kernel call.
        unsafe { pm::__kcall_sigaction(SIGUSR1 as i32, &action, &mut previous)? };
        HANDLED.store(false, Ordering::SeqCst);
        SIGNALER_READY.store(false, Ordering::SeqCst);
        WRITER_TID.store(u32::try_from(pm::__kcall_gettid()?)?, Ordering::SeqCst);

        let layout: Layout =
            Layout::from_size_align(USER_THREAD_STACK_SIZE, ::core::mem::align_of::<usize>())
                .map_err(|_| Error::new(ErrorCode::InvalidArgument, "invalid stack layout"))?;
        // SAFETY: the layout has a nonzero size.
        let stack: *mut u8 = unsafe { alloc(layout) };
        if stack.is_null() {
            return Err(Error::new(ErrorCode::OutOfMemory, "failed to allocate a thread stack"));
        }
        let mut args: ThreadCreateArgs = ThreadCreateArgs {
            user_fn: ThreadCreateArgs::NULL_USER_FN,
            user_fn_arg0: signaler as *const () as usize,
            user_fn_arg1: usize::try_from(delay.as_millis())
                .map_err(|_| Error::new(ErrorCode::InvalidArgument, "invalid signal delay"))?,
            user_stack_base: VirtualAddress::from_raw_value(stack as usize),
            user_stack_size: USER_THREAD_STACK_SIZE,
            user_tda: None,
        };
        let tid: ThreadIdentifier = match pm::__kcall_create_thread(&mut args) {
            Ok(tid) => tid,
            Err(error) => {
                // SAFETY: no thread was created, so the stack is not in use.
                unsafe { dealloc(stack, layout) };
                return Err(error);
            },
        };
        while !SIGNALER_READY.load(Ordering::SeqCst) {
            sched::__kcall_sched_yield()?;
        }
        Ok(Self {
            tid,
            stack,
            layout,
            previous,
        })
    }

    /// Joins the thread, restores the previous action of `SIGUSR1`, and checks that it was caught.
    fn join(self) -> Result<(), Error> {
        let mut status: usize = 1;
        loop {
            match pm::__kcall_join_thread(self.tid, &mut status) {
                Ok(()) => break,
                Err(error) if error.code == ErrorCode::Interrupted => {},
                Err(error) => return Err(error),
            }
        }
        // SAFETY: the joined thread no longer uses its stack.
        unsafe { dealloc(self.stack, self.layout) };
        // SAFETY: the saved action is valid, and no output buffer is requested.
        unsafe { pm::__kcall_sigaction(SIGUSR1 as i32, &self.previous, ::core::ptr::null_mut())? };
        check(status == 0 && HANDLED.load(Ordering::SeqCst), "the signal must reach the writer")
    }
}

/// Outcome of a write queued behind abandoned requests.
struct Outcome {
    /// Result of the write.
    result: Result<c_size_t, Error>,
    /// Time taken to start the signaler, if any, and to send the abandoned requests.
    setup: Duration,
    /// Time taken by the write.
    waited: Duration,
}

/// Writes [`MARKER`] to a new pipe behind `backlog` abandoned requests, and checks that the pipe
/// then holds the bytes of the write once if it succeeded, and none of them otherwise.
///
/// With `signal`, a [`Signaler`] sends a caught `SIGUSR1`, with the given flags, the given time after
/// the backlog starts.
fn write_behind_backlog(backlog: u32, signal: Option<(Duration, i32)>) -> Result<Outcome, Error> {
    let [read_fd, write_fd]: [c_int; 2] = pipe()?;
    // Start timing before the signaler, so that the setup covers the whole delay of the signal.
    let sent: SystemTime = now()?;
    let signaler: Option<Signaler> = match signal {
        Some((delay, flags)) => Some(Signaler::start(delay, flags)?),
        None => None,
    };
    abandon_write_requests(write_fd, backlog)?;
    let start: SystemTime = now()?;
    let result: Result<c_size_t, Error> = write(write_fd, MARKER);
    let waited: Duration = between(start, now()?)?;
    let setup: Duration = between(sent, start)?;
    if let Some(signaler) = signaler {
        signaler.join()?;
    }
    ::syslog::info!("write behind {backlog}: {result:?} (setup={setup:?}, waited={waited:?})");

    // Once vfsd dropped the backlog and served the probe, no attempt of the write can be accepted.
    fcntl(write_fd, F_GETFL, None)?;
    check(write(write_fd, PROBE)? == PROBE.len() as c_size_t, "the probe must be written")?;
    let expected: Vec<u8> = match result {
        Ok(_) => [MARKER, PROBE].concat(),
        Err(_) => PROBE.to_vec(),
    };
    // Ask for one byte more than expected, which the read returns if the pipe holds more.
    let mut contents: [u8; 32] = [0u8; 32];
    let count: usize = usize::try_from(read(read_fd, &mut contents[..=expected.len()])?)
        .map_err(|_| Error::new(ErrorCode::InvalidArgument, "invalid read count"))?;
    ::syslog::info!("pipe contents: {:?}", &contents[..count]);
    check(contents[..count] == expected[..], "the pipe must hold the bytes of the write once")?;
    close(write_fd)?;
    close(read_fd)?;
    Ok(Outcome {
        result,
        setup,
        waited,
    })
}

//==================================================================================================
// Tests
//==================================================================================================

/// An abandoned write request delays the next request only by the pull timeout of vfsd.
fn test_abandoned_request() -> Result<(), Error> {
    let outcome: Outcome = write_behind_backlog(1, None)?;
    check(
        outcome
            .result
            .is_ok_and(|count| usize::try_from(count) == Ok(MARKER.len()))
            && outcome.waited < WRITE_PUSH_TIMEOUT,
        "vfsd must drop an abandoned request after its pull timeout, then serve the next one",
    )
}

/// A write that vfsd drops is submitted again, and its bytes reach the pipe exactly once.
fn test_dropped_write_is_resubmitted() -> Result<(), Error> {
    let outcome: Outcome = write_behind_backlog(RESUBMIT_BACKLOG, None)?;
    check(
        outcome
            .result
            .is_ok_and(|count| usize::try_from(count) == Ok(MARKER.len())),
        "a write that vfsd dropped must be submitted again and succeed",
    )?;
    let margin: Duration =
        (VFSD_PULL_TIMEOUT * RESUBMIT_BACKLOG).saturating_sub(WRITE_PUSH_TIMEOUT);
    check(
        outcome.setup >= margin || outcome.waited >= WRITE_PUSH_TIMEOUT,
        "the first attempt of the write must have expired",
    )
}

/// A caught signal that interrupts a resubmitted attempt ends the write with `EINTR`.
fn test_resubmitted_write_is_interruptible() -> Result<(), Error> {
    let outcome: Outcome =
        write_behind_backlog(INTERRUPT_BACKLOG, Some((SECOND_ATTEMPT_SIGNAL, 0)))?;
    check(
        outcome.setup >= SECOND_ATTEMPT_SIGNAL
            || outcome
                .result
                .is_err_and(|error| error.code == ErrorCode::Interrupted),
        "a caught signal must end a resubmitted write with EINTR",
    )
}

/// A write that vfsd keeps dropping fails with `ETIMEDOUT` after a bounded number of attempts.
fn test_dropped_write_gives_up() -> Result<(), Error> {
    let outcome: Outcome = write_behind_backlog(EXHAUST_BACKLOG, None)?;
    let margin: Duration = (VFSD_PULL_TIMEOUT * (EXHAUST_BACKLOG + WRITE_ATTEMPTS - 1))
        .saturating_sub(WRITE_PUSH_TIMEOUT * WRITE_ATTEMPTS);
    // Each attempt waits for its push to expire before the write submits the next one.
    check(
        outcome.setup >= margin
            || (outcome.waited >= WRITE_PUSH_TIMEOUT * WRITE_ATTEMPTS
                && outcome
                    .result
                    .is_err_and(|error| error.code == ErrorCode::OperationTimedOut)),
        "a write that vfsd keeps dropping must fail with ETIMEDOUT after its last attempt",
    )
}

/// A caught signal that the kernel restarts the last attempt for still ends the write with `EINTR`.
fn test_last_attempt_is_interruptible() -> Result<(), Error> {
    let outcome: Outcome =
        write_behind_backlog(EXHAUST_BACKLOG, Some((LAST_ATTEMPT_SIGNAL, SA_RESTART)))?;
    check(
        outcome.setup >= LAST_ATTEMPT_SIGNAL
            || outcome
                .result
                .is_err_and(|error| error.code == ErrorCode::Interrupted),
        "a caught signal during the last attempt must end the write with EINTR",
    )
}

/// `fork()` succeeds, so no request of the calling thread is left outstanding.
fn test_fork() -> Result<(), Error> {
    let child: pid_t = bindings::fork::fork();
    if child == 0 {
        // SAFETY: the child holds no resources that require cleanup.
        unsafe { bindings::_exit::_exit(0) };
    }
    check(child > 0, "fork() must succeed after dropped writes")?;
    let mut status: c_int = 0;
    // SAFETY: `status` is a valid `c_int`.
    let reaped: pid_t = unsafe { bindings::waitpid::waitpid(child, &raw mut status, 0) };
    check(reaped == child, "waitpid() must reap the child")?;
    check(wifexited(status) && wexitstatus(status) == 0, "the child must exit with status 0")
}

//==================================================================================================
// Entry Point
//==================================================================================================

/// A test and its name.
type NamedTest = (&'static str, fn() -> Result<(), Error>);

#[unsafe(no_mangle)]
pub fn main() -> Result<(), Error> {
    let tests: [NamedTest; 6] = [
        ("abandoned_request", test_abandoned_request),
        ("dropped_write_is_resubmitted", test_dropped_write_is_resubmitted),
        ("resubmitted_write_is_interruptible", test_resubmitted_write_is_interruptible),
        ("dropped_write_gives_up", test_dropped_write_gives_up),
        ("last_attempt_is_interruptible", test_last_attempt_is_interruptible),
        ("fork", test_fork),
    ];
    // Run every test, so that one failure does not hide the outcome of the others.
    let mut failed: usize = 0;
    for (name, test) in tests {
        match test() {
            Ok(()) => ::syslog::info!("test-rust-pipe-write-drop: PASS - {name}"),
            Err(error) => {
                ::syslog::error!("test-rust-pipe-write-drop: FAIL - {name} (error={error:?})");
                failed += 1;
            },
        }
    }
    check(failed == 0, "some tests failed")?;

    // Magic string consumed by the CI harness to mark a successful run.
    write(STDOUT_FILENO, b"ok")?;
    Ok(())
}
