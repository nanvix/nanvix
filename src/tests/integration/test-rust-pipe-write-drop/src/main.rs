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
//! vfsd drops a write request without a response when the caller does not push its payload within
//! [`VFSD_PULL_TIMEOUT`]. A helper thread queues such abandoned requests ahead of a write to a
//! pipe, which vfsd handles in order, taking that timeout or more to drop each of them. The helper
//! sees the write start as a request of the writer in progress, and times its signals from there.
//! The tests count the attempts of a write by the request identifiers that it allocates, and run
//! again, a bounded number of times, when the count shows that scheduling broke a run's premise.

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

use ::alloc::vec::Vec;
use ::config::memory_layout::USER_THREAD_STACK_SIZE;
use ::core::{
    sync::atomic::{
        AtomicBool,
        AtomicI32,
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
        has_active_requests,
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

/// Time that each attempt of a write waits for vfsd to pull its payload (`BULK_PUSH_TIMEOUT`).
const WRITE_PUSH_TIMEOUT: Duration = Duration::from_secs(1);

/// Attempts of a write that vfsd keeps dropping (`MAX_DROPPED_WRITE_RETRIES` plus one).
const WRITE_ATTEMPTS: u32 = 4;

/// Abandoned requests that the helper keeps queued until a write starts, so that vfsd, if it drops
/// one per pull timeout, reaches the first attempt once it expired, and the second one in time.
const RESUBMIT_DEPTH: u32 = 15;

/// Abandoned requests that the helper keeps queued until a write returns, so that vfsd reaches each
/// attempt 2.3 s or more after it is sent, once it expired even if `SA_RESTART` restarted it.
const FEED_DEPTH: u32 = 25;

/// Interval at which the helper checks the write, and queues more requests.
const FEED_TICK: Duration = Duration::from_millis(50);

/// Time after which the helper stops queueing, so that a write that never gives up fails its test.
const FEED_LIMIT: Duration = Duration::from_secs(20);

/// Time from the start of a write to a signal in the middle of its second attempt.
const SECOND_ATTEMPT_SIGNAL: Duration = Duration::from_millis(1500);

/// Time from the start of a write to a signal in the middle of its last attempt.
const LAST_ATTEMPT_SIGNAL: Duration = Duration::from_millis(3500);

/// Most runs of a test, while scheduling breaks the premise of its runs.
const RUNS: u32 = 3;

// The helper keeps `depth - 2` to `depth` requests queued ahead of each attempt it feeds, and one
// more at most behind the last one. The signals come in the middle of the intended attempts.
const _: () = {
    let (pull, push): (u128, u128) =
        (VFSD_PULL_TIMEOUT.as_millis(), WRITE_PUSH_TIMEOUT.as_millis());
    let (second, last): (u128, u128) =
        (SECOND_ATTEMPT_SIGNAL.as_millis(), LAST_ATTEMPT_SIGNAL.as_millis());
    let resubmit: u128 = RESUBMIT_DEPTH as u128;
    assert!(pull * (resubmit - 2) > push && pull * (resubmit + 2) < 2 * push);
    assert!(pull * (FEED_DEPTH as u128 - 2) > 2 * push && FEED_TICK.as_millis() < pull);
    assert!(push < second && second < 2 * push && 3 * push < last && last < 4 * push);
};

/// Bytes written by the tests.
const MARKER: &[u8] = b"PIPE-WRITE-DROP";

//==================================================================================================
// Global Variables
//==================================================================================================

/// Write end of the pipe of the running test.
static WRITE_FD: AtomicI32 = AtomicI32::new(-1);

/// Thread identifier of the writer.
static WRITER_TID: AtomicU32 = AtomicU32::new(0);

/// Whether the helper queued its initial requests, or failed.
static READY: AtomicBool = AtomicBool::new(false);

/// Whether the write returned.
static WRITE_DONE: AtomicBool = AtomicBool::new(false);

/// Whether the helper signaled the writer.
static SIGNALED: AtomicBool = AtomicBool::new(false);

//==================================================================================================
// Structures
//==================================================================================================

/// How the helper thread delays a write.
enum Backlog {
    /// It queues this many abandoned requests ahead of the write.
    Fixed(u32),
    /// It keeps [`RESUBMIT_DEPTH`] of them queued until the write starts.
    Started,
    /// It keeps [`FEED_DEPTH`] of them queued until the write returns, and signals the writer the
    /// given time after the write started.
    Fed(Option<Duration>),
}

/// Result of a write that the helper thread delayed, number of request identifiers it allocated,
/// and time for which vfsd was still busy with earlier requests once the write returned.
type Written = (Result<c_size_t, Error>, u32, Duration);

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

/// Returns whether `result` is that of a write of [`MARKER`] that succeeded.
fn wrote(result: &Result<c_size_t, Error>) -> bool {
    matches!(result, Ok(count) if *count as usize == MARKER.len())
}

/// Returns whether `result` is a failure with `code`.
fn failed_with<T>(result: &Result<T, Error>, code: ErrorCode) -> bool {
    result.as_ref().is_err_and(|error| error.code == code)
}

/// Returns whether a write with `result` that allocated `requests` gave up after its last attempt.
fn gave_up(result: &Result<c_size_t, Error>, requests: u32) -> bool {
    failed_with(result, ErrorCode::OperationTimedOut) && requests == WRITE_ATTEMPTS
}

/// Returns whether vfsd served an attempt of a fed write, which only a stalled helper lets it do.
/// The count may include a cancellation; a write that never gives up succeeds after many more.
fn served(result: &Result<c_size_t, Error>, requests: u32) -> bool {
    result.is_ok() && requests <= WRITE_ATTEMPTS + 1
}

/// Allocates a request identifier for the calling thread and releases it. A thread allocates its
/// identifiers in increasing order, and a write one per attempt, so two calls bracket its attempts.
fn take_request_id() -> Result<u32, Error> {
    let tid: ThreadIdentifier = pm::__kcall_gettid()?;
    let token: RequestToken = RequestToken::allocate(tid, ProcessIdentifier::VFSD)?;
    Ok(token.identifier().raw())
}

/// Sends `count` write requests for `fd` to vfsd without ever pushing their payload. Each request
/// has an identifier of its own, released at once, so that a response to it would be stale.
fn abandon(fd: c_int, count: u32) -> Result<(), Error> {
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

/// Catches `SIGUSR1` with `flags`.
fn catch(flags: i32) -> Result<(), Error> {
    let action: SigAction = SigAction {
        sa_handler: handle_signal as *const () as usize,
        sa_flags: flags,
        ..SigAction::default()
    };
    // SAFETY: the action is valid for the duration of the kernel call, which outputs nothing.
    unsafe { pm::__kcall_sigaction(SIGUSR1 as i32, &action, ::core::ptr::null_mut()) }
}

/// Handles the signal that interrupts the writer, which has no effect but being caught.
extern "C" fn handle_signal(_signum: i32) {}

/// Entry point of the helper thread, which delays a write with the [`Backlog`] at `backlog`.
extern "C" fn helper(backlog: usize) -> usize {
    // SAFETY: `backlog` points to the backlog of the write, which outlives this thread.
    let result: Result<(), Error> = delay_write(unsafe { &*(backlog as *const Backlog) });
    READY.store(true, Ordering::SeqCst);
    if let Err(error) = &result {
        ::syslog::error!("test-rust-pipe-write-drop: helper failed (error={error:?})");
    }
    usize::from(result.is_err())
}

/// Queues `backlog` ahead of the write, then feeds it and signals the writer as it says, until the
/// write returns.
fn delay_write(backlog: &Backlog) -> Result<(), Error> {
    let fd: c_int = WRITE_FD.load(Ordering::SeqCst);
    let writer: ThreadIdentifier = ThreadIdentifier::try_from(WRITER_TID.load(Ordering::SeqCst))?;
    let begin: SystemTime = now()?;
    let (depth, mut signal): (u32, Option<Duration>) = match backlog {
        Backlog::Fixed(count) => (*count, None),
        Backlog::Started => (RESUBMIT_DEPTH, None),
        Backlog::Fed(signal) => (FEED_DEPTH, *signal),
    };
    let (mut sent, mut started): (u32, Option<SystemTime>) = (depth, None);
    abandon(fd, sent)?;
    READY.store(true, Ordering::SeqCst);
    while !WRITE_DONE.load(Ordering::SeqCst) {
        let time: SystemTime = now()?;
        // The writer has no request in progress until the write sends its first attempt.
        if started.is_none() && has_active_requests(writer) {
            started = Some(time);
        }
        if let (Some(start), Some(delay)) = (started, signal)
            && between(start, time)? >= delay
        {
            pm::__kcall_kill_thread(writer, SIGUSR1 as i32)?;
            SIGNALED.store(true, Ordering::SeqCst);
            signal = None;
        }
        let elapsed: Duration = between(begin, time)?;
        // vfsd starts at most one request per pull timeout, so topping them up every tick keeps
        // `depth - 2` or more of them queued ahead of anything that the writer sends.
        let feed: bool = match backlog {
            Backlog::Fixed(_) => false,
            Backlog::Started => started.is_none(),
            Backlog::Fed(_) => elapsed < FEED_LIMIT,
        };
        if feed {
            let due: u32 = depth + (elapsed.as_millis() / VFSD_PULL_TIMEOUT.as_millis()) as u32;
            abandon(fd, due.saturating_sub(sent))?;
            sent = sent.max(due);
        }
        pm::__kcall_sleep(FEED_TICK, None)?;
    }
    Ok(())
}

/// Runs `write` once the helper thread queued `backlog`, and joins the helper when `write` returns.
fn with_helper<T>(backlog: &Backlog, write: impl FnOnce() -> Result<T, Error>) -> Result<T, Error> {
    READY.store(false, Ordering::SeqCst);
    WRITE_DONE.store(false, Ordering::SeqCst);
    SIGNALED.store(false, Ordering::SeqCst);
    // Words, so that the stack is aligned for the thread.
    let mut stack: Vec<usize> = ::alloc::vec![0; USER_THREAD_STACK_SIZE / size_of::<usize>()];
    let mut args: ThreadCreateArgs = ThreadCreateArgs {
        user_fn: ThreadCreateArgs::NULL_USER_FN,
        user_fn_arg0: helper as *const () as usize,
        user_fn_arg1: backlog as *const Backlog as usize,
        user_stack_base: VirtualAddress::from_raw_value(stack.as_mut_ptr() as usize),
        user_stack_size: USER_THREAD_STACK_SIZE,
        user_tda: None,
    };
    let tid: ThreadIdentifier = pm::__kcall_create_thread(&mut args)?;
    let mut ready: Result<(), Error> = Ok(());
    while ready.is_ok() && !READY.load(Ordering::SeqCst) {
        ready = sched::__kcall_sched_yield();
    }
    let outcome: Result<T, Error> = ready.and_then(|()| write());
    WRITE_DONE.store(true, Ordering::SeqCst);
    let mut status: usize = 1;
    let mut joined: Result<(), Error> = pm::__kcall_join_thread(tid, &mut status);
    while failed_with(&joined, ErrorCode::Interrupted) {
        joined = pm::__kcall_join_thread(tid, &mut status);
    }
    if joined.is_err() {
        // The helper may still use its stack, which must then never be freed.
        ::core::mem::forget(stack);
    }
    joined?;
    check(status == 0, "the helper thread must succeed")?;
    outcome
}

/// Writes [`MARKER`] to a new pipe while the helper thread delays the write with `backlog`, and
/// checks that the pipe then holds the bytes of the write once if it succeeded, and none otherwise.
fn write_behind(backlog: Backlog) -> Result<Written, Error> {
    let [read_fd, write_fd]: [c_int; 2] = pipe()?;
    WRITE_FD.store(write_fd, Ordering::SeqCst);
    WRITER_TID.store(u32::try_from(pm::__kcall_gettid()?)?, Ordering::SeqCst);
    // Before the helper starts, so that the first request of the writer that it sees is the write.
    let first: u32 = take_request_id()?;
    let (result, requests, waited, busy): (Result<c_size_t, Error>, u32, Duration, Duration) =
        with_helper(&backlog, || {
            let start: SystemTime = now()?;
            let result: Result<c_size_t, Error> = write(write_fd, MARKER);
            let end: SystemTime = now()?;
            WRITE_DONE.store(true, Ordering::SeqCst);
            let requests: u32 = take_request_id()?.wrapping_sub(first).saturating_sub(1);
            // vfsd answers once it handled every attempt, so it can accept none of them later.
            fcntl(write_fd, F_GETFL, None)?;
            Ok((result, requests, between(start, end)?, between(end, now()?)?))
        })?;
    ::syslog::info!("write: {result:?} (requests={requests}, waited={waited:?}, busy={busy:?})");
    // Close the write end first, so that the read ends at end-of-file once it took every byte:
    // `read()` splits its buffer at page boundaries, and goes on after a chunk that it filled.
    close(write_fd)?;
    let expected: &[u8] = if result.is_ok() { MARKER } else { &[] };
    // Ask for one byte more than expected, which the read returns if the pipe holds more.
    let mut contents: [u8; 32] = [0u8; 32];
    let count: usize = usize::try_from(read(read_fd, &mut contents[..=expected.len()])?)
        .map_err(|_| Error::new(ErrorCode::InvalidArgument, "invalid read count"))?;
    ::syslog::info!("pipe contents: {:?}", &contents[..count]);
    check(contents[..count] == expected[..], "the pipe must hold the bytes of the write once")?;
    close(read_fd)?;
    Ok((result, requests, busy))
}

/// Runs a test until one of its runs meets its premise, at most [`RUNS`] times, and fails it with
/// `reason` unless that run passed. A run returns `None` when scheduling broke its premise.
fn rerun(reason: &'static str, run: impl Fn() -> Result<Option<bool>, Error>) -> Result<(), Error> {
    for _ in 0..RUNS {
        match run()? {
            Some(passed) => return check(passed, reason),
            None => ::syslog::info!("the run broke the premise of the test, running it again"),
        }
    }
    check(false, "no run of the test met its premise")
}

/// Signals fed writes `delay` after they started. The signal must end the write with `EINTR` once
/// it allocated `requests` request identifiers; another count means that it hit another step.
fn interrupt(delay: Duration, requests: u32, reason: &'static str) -> Result<(), Error> {
    rerun(reason, || {
        let (result, count, _): Written = write_behind(Backlog::Fed(Some(delay)))?;
        if failed_with(&result, ErrorCode::Interrupted) {
            return Ok((count == requests).then_some(true));
        }
        // The helper does not signal a write that returned.
        Ok((SIGNALED.load(Ordering::SeqCst) && !served(&result, count)).then_some(false))
    })
}

//==================================================================================================
// Tests
//==================================================================================================

/// An abandoned write request delays the next request only by the pull timeout of vfsd, so the next
/// write succeeds on its first attempt.
fn test_abandoned_request() -> Result<(), Error> {
    let (result, requests, _): Written = write_behind(Backlog::Fixed(1))?;
    check(wrote(&result) && requests == 1, "vfsd must serve a write behind an abandoned request")
}

/// A write that vfsd dropped is submitted again, and its bytes reach the pipe exactly once.
fn test_dropped_write_is_resubmitted() -> Result<(), Error> {
    rerun("a write that vfsd dropped must be submitted again and succeed", || {
        let (result, requests, busy): Written = write_behind(Backlog::Started)?;
        // vfsd reached the first attempt in time, which only a stalled helper lets it do, or it was
        // still busy with older requests when the last attempt expired.
        let broken: bool = (wrote(&result) && requests == 1)
            || (gave_up(&result, requests) && busy >= VFSD_PULL_TIMEOUT / 2);
        Ok((!broken).then(|| wrote(&result) && (2..=WRITE_ATTEMPTS).contains(&requests)))
    })
}

/// A caught signal that interrupts a resubmitted attempt ends the write with `EINTR`.
fn test_resubmitted_write_is_interruptible() -> Result<(), Error> {
    catch(0)?;
    // The write cancels its interrupted second attempt with a third request.
    interrupt(SECOND_ATTEMPT_SIGNAL, 3, "a caught signal must end a resubmitted write with EINTR")
}

/// A write that vfsd keeps dropping fails with `ETIMEDOUT` after a bounded number of attempts.
fn test_dropped_write_gives_up() -> Result<(), Error> {
    rerun("a write that vfsd keeps dropping must fail with ETIMEDOUT", || {
        let (result, requests, _): Written = write_behind(Backlog::Fed(None))?;
        Ok((!served(&result, requests)).then(|| gave_up(&result, requests)))
    })
}

/// A caught signal that the kernel restarts the last attempt for still ends the write with `EINTR`.
fn test_last_attempt_is_interruptible() -> Result<(), Error> {
    catch(SA_RESTART)?;
    interrupt(LAST_ATTEMPT_SIGNAL, WRITE_ATTEMPTS, "a signal must end the last attempt with EINTR")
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
