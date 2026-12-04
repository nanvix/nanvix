// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! # `kill()` Regression Tests
//!
//! Exercises the POSIX `kill()` library call end-to-end, verifying that posting a fatal signal
//! whose default action is *terminate* (`SIGTERM`) tears down the target process regardless of the
//! scheduling state it is in when the signal arrives. The three states covered mirror the kernel
//! process-state lists that the in-kernel termination path walks:
//!
//! 1. **Sleeping** — the target is blocked indefinitely in a kernel wait (`recv()` with no pending
//!    alarm). The signal must wake a candidate thread and terminate the process.
//! 2. **Running** — the target is runnable and actively consuming CPU in a tight loop (it never
//!    voluntarily blocks). The signal must terminate it without it ever returning to user space.
//! 3. **Interrupted** — the target is blocked in an *interruptible* timed wait (`nanosleep()` with
//!    a pending alarm). The fatal signal must interrupt the in-progress timed wait and terminate
//!    the process rather than letting it sleep to completion.
//!
//! Each scenario follows the same deterministic protocol:
//!
//! - The parent forks a child, which notifies the parent over IPC the moment before it enters its
//!   wait, then enters that wait. Because the cross-process `kill()` is relayed through the
//!   process-manager daemon (several context switches), the child has reached its target state by
//!   the time the signal is posted. The preemptive scheduler guarantees a CPU-bound child is still
//!   descheduled so the daemon can service the request.
//! - The parent posts `SIGTERM` and then reaps the child with `waitpid()`. A correctly terminated
//!   child is reaped and its status decodes to a normal exit carrying `EINTR` — the status the
//!   kernel assigns to a process killed by a signal's default action. A child that is *not*
//!   terminated would instead block forever (turning the parent's `waitpid()` into a
//!   timeout-detected failure) or wake from its wait and exit with a sentinel status, which the
//!   parent's assertions reject. Either way a missed kill is reported as a failure rather than a
//!   silent pass.
//!
//! The following aspects of the signals design are intentionally out of scope here:
//!
//! - `SIGKILL`'s unconditional short-circuit and signal masking are validated separately. Caught
//!   (handler) dispositions are exercised by a self-directed delivery test at the end of this
//!   suite, which redirects the caller through a handler and back via `sigreturn()`.
//! - The kernel's transient already-interrupted process state is covered by in-kernel unit tests,
//!   as it is not deterministically observable from user space.

//==================================================================================================
// Imports
//==================================================================================================

use ::core::{
    hint::black_box,
    ptr,
    sync::atomic::{
        AtomicBool,
        AtomicUsize,
        Ordering,
    },
};
use ::sys::{
    config::memory_layout::USER_MMAP_END_RAW,
    error::{
        Error,
        ErrorCode,
    },
    ipc::{
        Message,
        MessageReceiver,
        MessageSender,
        MessageType,
    },
    kcall::{
        ipc,
        pm,
    },
    number::KcallNumber,
    pm::{
        ProcessIdentifier,
        SA_RESTART,
        SA_SIGINFO,
        SIG_BLOCK,
        SIG_DFL,
        SIG_MAX,
        SIG_SETMASK,
        SIG_UNBLOCK,
        SIGCHLD,
        SIGCONT,
        SIGKILL,
        SIGQUIT,
        SIGSTOP,
        SIGTERM,
        SIGTSTP,
        SIGUSR1,
        SIGUSR2,
        SigAction,
        SigSet,
        ThreadIdentifier,
    },
};
use ::sysapi::{
    ffi::{
        c_int,
        c_uint,
    },
    sys_types::{
        pid_t,
        time_t,
    },
    sys_wait::{
        WNOHANG,
        wexitstatus,
        wifexited,
    },
    time::timespec,
};
use ::syscall::{
    signal::bindings::kill::kill,
    time::bindings::{
        nanosleep::nanosleep,
        usleep::usleep,
    },
    unistd::bindings,
};
use ::syslog::error;

//==================================================================================================
// Constants
//==================================================================================================

/// Exit status reported by a child whose readiness handshake with the parent failed. A fatal signal
/// never produces this status, so observing it identifies a setup failure rather than a successful
/// kill.
const CHILD_FAIL: c_int = 111;

/// Exit status reported by a child that returned from its blocking point instead of being
/// terminated by the signal. Surfacing a distinct status turns a missed kill into a loud assertion
/// failure rather than a silent pass.
const CHILD_NOT_KILLED: c_int = 112;

/// Exit status proving that a blocked pending signal was observed without terminating the child.
const PENDING_VERIFIED: c_int = 113;

/// Duration, in seconds, of the timed sleeps that park a thread in an interruptible wait. It is
/// comfortably longer than the interrupting signal needs to arrive (so the sleep is always
/// interrupted mid-wait rather than completing on its own), yet bounded so that a regression in
/// signal interruption stalls the suite for only this long instead of an hour.
const INTERRUPTIBLE_SLEEP_SECS: time_t = 10;

/// Number of microseconds in a second.
const MICROSECONDS_PER_SECOND: time_t = 1_000_000;

/// Parent-side watchdog for a child receiving with a pending default-fatal signal.
const RECEIVE_WATCHDOG_SECONDS: u32 = 5;

/// Address that is not null but lies outside user space (in the kernel half of the address space),
/// so that the kernel cannot store anything there on behalf of the caller.
const KERNEL_SPACE_ADDRESS: usize = 0x1000;

/// Value of every byte of [`READ_ONLY_DATA`].
const READ_ONLY_BYTE: u8 = 0xa5;

/// Size of [`READ_ONLY_DATA`] in bytes, which exceeds the size of the unslept time that the sleep
/// kernel call stores.
const READ_ONLY_SIZE: usize = 64;

//==================================================================================================
// Wait Selection
//==================================================================================================

/// Selects the scheduling state a spawned child parks in before it is signalled.
#[derive(Clone, Copy)]
enum ChildWait {
    /// Block indefinitely in `recv()` — a kernel wait with no pending alarm (the *sleeping* state).
    Recv,
    /// Spin in a CPU-bound loop — runnable and never voluntarily blocking (the *running* state).
    Spin,
    /// Block in a long timed `nanosleep()` — an interruptible wait with a pending alarm (the
    /// *interrupted* state, where the signal interrupts the in-progress timed wait).
    TimedSleep,
}

/// Selects how a child makes a blocked pending default signal deliverable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PendingDefault {
    Blocked,
    Unblock,
    ResetDefault,
    Suspend,
    Stop,
}

//==================================================================================================
// Helpers
//==================================================================================================

/// Reads the calling thread's `errno`.
fn read_errno() -> c_int {
    // SAFETY: `__errno_location()` returns a valid pointer to the thread-local `errno`.
    unsafe { *::syscall::errno::__errno_location() }
}

/// Narrows a signal number to the C `int` expected by `kill()`, rejecting values that do not fit.
fn as_signum(signum: usize) -> Result<c_int, Error> {
    c_int::try_from(signum)
        .map_err(|_| Error::new(ErrorCode::InvalidArgument, "signal number out of range"))
}

/// Sends an empty readiness notification from the calling child to `parent` over IPC.
fn notify_ready(parent: ProcessIdentifier) -> Result<(), Error> {
    let from: ProcessIdentifier = pm::getpid_uncached()?;
    let notification: Message = Message::new(
        MessageSender::new(from, ThreadIdentifier::NONE),
        MessageReceiver::new(parent, ThreadIdentifier::NONE),
        MessageType::Ipc,
        None,
        [0u8; Message::PAYLOAD_SIZE],
    );
    ipc::__kcall_send(&notification)
}

/// Blocks until the spawned child's readiness notification arrives. Only the freshly spawned child
/// sends to the parent at this point, so any IPC message received here is that notification.
fn await_ready() -> Result<(), Error> {
    let _notification: Message = ipc::__kcall_recv()?;
    Ok(())
}

/// Posts `signum` to `child` through the POSIX `kill()` C binding, asserting it reports success.
fn post_signal(child: ProcessIdentifier, signum: c_int) {
    let ret: c_int = kill(i32::from(child), signum);
    assert!(
        ret == 0,
        "kill(pid={}, sig={}) must succeed (ret={}, errno={})",
        i32::from(child),
        signum,
        ret,
        read_errno()
    );
}

/// Posts `signum` to raw process identifier `pid`, asserting that `kill()` fails with
/// `expected_errno`.
fn expect_kill_error(pid: pid_t, signum: c_int, expected_errno: ErrorCode) {
    let ret: c_int = kill(pid, signum);
    assert!(
        ret == -1,
        "kill(pid={}, sig={}) must fail (ret={}, errno={})",
        pid,
        signum,
        ret,
        read_errno()
    );
    assert!(
        read_errno() == expected_errno.get(),
        "kill(pid={}, sig={}) failed with errno={} (expected={})",
        pid,
        signum,
        read_errno(),
        expected_errno.get()
    );
}

/// Reaps `child` and asserts it was terminated by the signal's default action, which exits the
/// target with `EINTR`.
fn reap_killed(child: ProcessIdentifier) {
    let mut status: c_int = 0;
    // SAFETY: `status` points to a valid `c_int`.
    let reaped: pid_t = unsafe { bindings::waitpid::waitpid(i32::from(child), &raw mut status, 0) };
    assert!(
        reaped == i32::from(child),
        "waitpid() must reap the killed child (ret={}, child={})",
        reaped,
        i32::from(child)
    );
    assert!(wifexited(status), "killed child must surface as a normal exit (status={:#x})", status);
    assert!(
        wexitstatus(status) == ErrorCode::Interrupted.get(),
        "killed child must exit with EINTR (got={}, expected={})",
        wexitstatus(status),
        ErrorCode::Interrupted.get()
    );
}

/// Child entry point: notify the parent that the wait is about to begin, then enter the requested
/// wait. Only a fatal signal is expected to end the wait; if the wait ever returns on its own, the
/// child exits with a sentinel so the parent's assertions fail loudly. This function never returns
/// to the caller — the child always terminates here.
fn run_child(wait: ChildWait) -> ! {
    let parent: ProcessIdentifier = match pm::__kcall_getppid() {
        Ok(parent) => parent,
        // SAFETY: the freshly forked child holds no resources requiring cleanup.
        Err(_) => unsafe { bindings::_exit::_exit(CHILD_FAIL) },
    };
    if notify_ready(parent).is_err() {
        // SAFETY: as above.
        unsafe { bindings::_exit::_exit(CHILD_FAIL) };
    }

    match wait {
        ChildWait::Recv => {
            // Block on a message that never arrives; only a fatal signal ends this wait.
            let _ = ipc::__kcall_recv();
        },
        ChildWait::Spin => {
            // Consume CPU until the signal terminates us; the preemptive scheduler still lets the
            // process-manager daemon run and service the kill.
            loop {
                ::core::hint::spin_loop();
            }
        },
        ChildWait::TimedSleep => {
            // Comfortably longer than the test needs to deliver the signal, so the child is always
            // terminated mid-wait rather than waking on its own, yet bounded so a regression does
            // not stall the suite for an hour.
            let req: timespec = timespec {
                tv_sec: INTERRUPTIBLE_SLEEP_SECS,
                tv_nsec: 0,
            };
            // SAFETY: `req` is a valid `timespec`; passing a null `rem` is permitted.
            let _ = unsafe { nanosleep(&raw const req, ptr::null_mut()) };
        },
    }

    // Reached only if an interruptible wait returned without the process being terminated.
    // SAFETY: the child holds no resources requiring cleanup.
    unsafe { bindings::_exit::_exit(CHILD_NOT_KILLED) };
}

/// Forks a child that parks in the requested `wait`. Returns the child's PID in the parent; the
/// child never returns from this function.
fn spawn_child(wait: ChildWait) -> Result<ProcessIdentifier, Error> {
    let ret: pid_t = bindings::fork::fork();
    if ret == 0 {
        run_child(wait);
    }
    assert!(ret > 0, "fork() failed in parent (ret={})", ret);
    Ok(ProcessIdentifier::from(ret))
}

/// Spawns a child in the requested `wait`, waits for it to reach that state, posts `signum`, and
/// asserts the child is terminated by the signal's default action.
fn kill_child_in_state(wait: ChildWait, signum: c_int) -> Result<(), Error> {
    let child: ProcessIdentifier = spawn_child(wait)?;
    await_ready()?;
    post_signal(child, signum);
    reap_killed(child);
    Ok(())
}

//==================================================================================================
// Tests
//==================================================================================================

/// Verifies that `SIGTERM` terminates a process blocked indefinitely in a kernel wait.
fn test_kill_sleeping_process() -> Result<(), Error> {
    kill_child_in_state(ChildWait::Recv, as_signum(SIGTERM)?)
}

/// Queues a caught signal while blocked, changes it to default, then unmasks it inside receive.
fn receive_pending_default(signum: usize) -> Result<Message, Error> {
    let mask: SigSet = 1u64 << (signum - 1);
    pm::__kcall_sigcheckpoint(Some(&mask), None)?;
    let caught: SigAction = SigAction {
        sa_handler: sigusr1_handler_addr(),
        ..SigAction::default()
    };
    let default: SigAction = SigAction::default();
    // SAFETY: both action buffers remain valid and no previous-action output is requested.
    unsafe { pm::__kcall_sigaction(as_signum(signum)?, &caught, ptr::null_mut())? };
    pm::__kcall_kill(pm::getpid()?, as_signum(signum)?)?;
    // SAFETY: the default action buffer remains valid and no output is requested.
    unsafe { pm::__kcall_sigaction(as_signum(signum)?, &default, ptr::null_mut())? };
    ipc::__kcall_recv_restoring_signals(0)
}

/// Verifies pending terminate/core defaults prevent an empty-mailbox receive from sleeping.
fn test_receive_pending_default(signum: usize) -> Result<(), Error> {
    // The parent must fail if its child remains parked; the child does not inherit this alarm.
    assert_eq!(pm::__kcall_alarm(RECEIVE_WATCHDOG_SECONDS)?, 0);
    let ret: pid_t = bindings::fork::fork();
    if ret == 0 {
        let result: Result<Message, Error> = receive_pending_default(signum);
        ::syslog::error!("default-fatal receive unexpectedly returned (result={result:?})");
        // SAFETY: this child must terminate here instead of continuing the parent test flow.
        unsafe { bindings::_exit::_exit(CHILD_NOT_KILLED) };
    }
    assert!(ret > 0, "fork() failed in parent (ret={ret})");
    reap_killed(ProcessIdentifier::from(ret));
    pm::__kcall_alarm(0)?;
    Ok(())
}

/// Verifies that `SIGTERM` terminates a process that is runnable and actively consuming CPU.
fn test_kill_running_process() -> Result<(), Error> {
    kill_child_in_state(ChildWait::Spin, as_signum(SIGTERM)?)
}

/// Verifies that `SIGTERM` interrupts an in-progress timed wait and terminates the process.
fn test_kill_interrupted_process() -> Result<(), Error> {
    kill_child_in_state(ChildWait::TimedSleep, as_signum(SIGTERM)?)
}

/// Verifies that `SIGKILL` terminates through the unconditional fatal-signal path.
fn test_sigkill_terminates_sleeping_process() -> Result<(), Error> {
    kill_child_in_state(ChildWait::Recv, as_signum(SIGKILL)?)
}

/// Verifies that signal zero probes for permission and existence without killing the target.
fn test_kill_zero_signal_only_probes() -> Result<(), Error> {
    let child: ProcessIdentifier = spawn_child(ChildWait::Recv)?;
    await_ready()?;
    post_signal(child, 0);
    post_signal(child, as_signum(SIGTERM)?);
    reap_killed(child);
    Ok(())
}

/// Verifies that signalling a process group with no members reports `ESRCH`.
///
/// Process-group selectors (a negative `pid`) are now honored rather than rejected: an empty group
/// simply has no member to receive the signal. The null signal is used so this probes without
/// delivering anything, and a group identifier that matches no live process is chosen so no running
/// process is ever disturbed.
fn test_kill_empty_process_group() -> Result<(), Error> {
    expect_kill_error(-i32::MAX, 0, ErrorCode::NoSuchProcess);
    Ok(())
}

/// Verifies that a positive PID with no live target is rejected.
fn test_kill_rejects_unknown_pid() -> Result<(), Error> {
    expect_kill_error(i32::MAX, 0, ErrorCode::NoSuchProcess);
    Ok(())
}

/// Verifies that signal numbers outside the supported range are rejected.
fn test_kill_rejects_invalid_signal() -> Result<(), Error> {
    let caller: ProcessIdentifier = pm::getpid_uncached()?;
    expect_kill_error(i32::from(caller), as_signum(SIG_MAX + 1)?, ErrorCode::InvalidArgument);
    Ok(())
}

//==================================================================================================
// Caught-Signal Delivery
//==================================================================================================

/// Records whether the `SIGUSR1` handler ran.
static HANDLER_RAN: AtomicBool = AtomicBool::new(false);
/// Records whether the `SA_SIGINFO` handler ran.
static SIGINFO_HANDLER_RAN: AtomicBool = AtomicBool::new(false);
/// Records the signal number observed by the `SA_SIGINFO` handler.
static SIGINFO_SIGNUM: AtomicUsize = AtomicUsize::new(0);
/// Records the `si_signo` value observed through the `SA_SIGINFO` siginfo pointer.
static SIGINFO_SI_SIGNO: AtomicUsize = AtomicUsize::new(0);
/// Records whether the `SA_SIGINFO` pointers were non-null.
static SIGINFO_POINTERS_VALID: AtomicBool = AtomicBool::new(false);

/// Handler installed for `SIGUSR1`; records its invocation so the test can confirm that
/// asynchronous delivery redirected the thread here and then resumed the interrupted code.
extern "C" fn sigusr1_handler(_signum: c_int) {
    HANDLER_RAN.store(true, Ordering::SeqCst);
}

/// Three-argument handler installed with `SA_SIGINFO`.
extern "C" fn sigusr2_siginfo_handler(signum: c_int, info: *const u32, ctx: *const u32) {
    if let Ok(signum) = usize::try_from(signum) {
        SIGINFO_SIGNUM.store(signum, Ordering::SeqCst);
    }
    SIGINFO_POINTERS_VALID.store(!info.is_null() && !ctx.is_null(), Ordering::SeqCst);
    if !info.is_null() {
        // SAFETY: the kernel supplies `info` as a pointer to the frame's embedded siginfo image
        // for the duration of the handler.
        let si_signo: u32 = unsafe { ::core::ptr::read_volatile(info) };
        if let Ok(si_signo) = usize::try_from(si_signo) {
            SIGINFO_SI_SIGNO.store(si_signo, Ordering::SeqCst);
        }
    }
    SIGINFO_HANDLER_RAN.store(true, Ordering::SeqCst);
}

/// Returns the address of [`sigusr1_handler`] for the `sa_handler` slot. Forming a pointer-sized
/// value from a function item is exactly what the `<signal.h>` handler slot expects.
#[allow(clippy::as_conversions)]
fn sigusr1_handler_addr() -> usize {
    sigusr1_handler as *const () as usize
}

/// Returns the address of [`sigusr2_siginfo_handler`] for the `sa_sigaction` slot.
#[allow(clippy::as_conversions)]
fn sigusr2_siginfo_handler_addr() -> usize {
    sigusr2_siginfo_handler as *const () as usize
}

/// Verifies that a caught signal posted to the calling process runs its registered handler at the
/// kernel-call return boundary and then resumes the interrupted code with the handler's effects
/// visible. This exercises the full asynchronous-delivery path end-to-end: signal-frame build,
/// handler invocation, the restorer trampoline, and `sigreturn()` context restoration.
fn test_caught_signal_runs_handler() -> Result<(), Error> {
    HANDLER_RAN.store(false, Ordering::SeqCst);

    // Install a catching disposition for SIGUSR1.
    let act: SigAction = SigAction {
        sa_handler: sigusr1_handler_addr(),
        sa_mask: 0,
        sa_flags: 0,
        sa_sigaction: 0,
    };
    // SAFETY: `act` is a valid, properly aligned `SigAction`; the old-action pointer is null.
    unsafe { pm::__kcall_sigaction(as_signum(SIGUSR1)?, &raw const act, ptr::null_mut()) }?;

    // Post SIGUSR1 to ourselves. The signal is delivered at the boundary where this `kill()`
    // returns, so the handler has run by the time control returns to user space.
    let caller: ProcessIdentifier = pm::getpid_uncached()?;
    post_signal(caller, as_signum(SIGUSR1)?);

    assert!(
        HANDLER_RAN.load(Ordering::SeqCst),
        "SIGUSR1 handler did not run after a self-directed kill()"
    );
    Ok(())
}

/// Verifies that `SA_SIGINFO` dispatch uses the three-argument handler slot and passes the signal
/// number through both the first argument and the embedded siginfo image.
fn test_siginfo_signal_runs_three_arg_handler() -> Result<(), Error> {
    SIGINFO_HANDLER_RAN.store(false, Ordering::SeqCst);
    SIGINFO_SIGNUM.store(0, Ordering::SeqCst);
    SIGINFO_SI_SIGNO.store(0, Ordering::SeqCst);
    SIGINFO_POINTERS_VALID.store(false, Ordering::SeqCst);

    let act: SigAction = SigAction {
        sa_handler: 0,
        sa_mask: 0,
        sa_flags: SA_SIGINFO,
        sa_sigaction: sigusr2_siginfo_handler_addr(),
    };
    // SAFETY: `act` is a valid, properly aligned `SigAction`; the old-action pointer is null.
    unsafe { pm::__kcall_sigaction(as_signum(SIGUSR2)?, &raw const act, ptr::null_mut()) }?;

    let caller: ProcessIdentifier = pm::getpid_uncached()?;
    post_signal(caller, as_signum(SIGUSR2)?);

    assert!(
        SIGINFO_HANDLER_RAN.load(Ordering::SeqCst),
        "SIGUSR2 SA_SIGINFO handler did not run after a self-directed kill()"
    );
    assert!(
        SIGINFO_POINTERS_VALID.load(Ordering::SeqCst),
        "SIGUSR2 SA_SIGINFO handler did not receive non-null info/context pointers"
    );
    assert_eq!(SIGINFO_SIGNUM.load(Ordering::SeqCst), SIGUSR2);
    assert_eq!(SIGINFO_SI_SIGNO.load(Ordering::SeqCst), SIGUSR2);
    Ok(())
}

//==================================================================================================
// Blocking-Call Interruption
//==================================================================================================

/// Exit status reported by a signaller child that completed its job (posted the signal) successfully.
const SIGNALLER_OK: c_int = 0;

/// Sends an empty notification from the calling process to `to` over IPC.
fn send_empty(to: ProcessIdentifier) -> Result<(), Error> {
    let from: ProcessIdentifier = pm::getpid_uncached()?;
    let message: Message = Message::new(
        MessageSender::new(from, ThreadIdentifier::NONE),
        MessageReceiver::new(to, ThreadIdentifier::NONE),
        MessageType::Ipc,
        None,
        [0u8; Message::PAYLOAD_SIZE],
    );
    ipc::__kcall_send(&message)
}

/// Returns whether a blocking IPC receive reported interruption (`EINTR`).
fn is_eintr_err(result: &Result<Message, Error>) -> bool {
    matches!(result, Err(error) if error.code.get() == ErrorCode::Interrupted.get())
}

/// Installs a catching disposition for `SIGUSR1` with the given `sa_flags`.
fn install_sigusr1_handler(sa_flags: c_int) -> Result<(), Error> {
    let act: SigAction = SigAction {
        sa_handler: sigusr1_handler_addr(),
        sa_mask: 0,
        sa_flags,
        sa_sigaction: 0,
    };
    // SAFETY: `act` is a valid, properly aligned `SigAction`; the old-action pointer is null.
    unsafe { pm::__kcall_sigaction(as_signum(SIGUSR1)?, &raw const act, ptr::null_mut()) }
}

/// Signaller child entry point: wait for the parent's go-ahead, then post `SIGUSR1` to the parent so
/// it interrupts the parent's in-progress blocking call. The cross-process `kill()` is relayed
/// through the process-manager daemon, whose several context switches let the parent reach its
/// blocking point first. This function never returns to the caller.
fn run_signaller_child() -> ! {
    let parent: ProcessIdentifier = match pm::__kcall_getppid() {
        Ok(parent) => parent,
        // SAFETY: the freshly forked child holds no resources requiring cleanup.
        Err(_) => unsafe { bindings::_exit::_exit(CHILD_FAIL) },
    };
    if await_ready().is_err() {
        // SAFETY: as above.
        unsafe { bindings::_exit::_exit(CHILD_FAIL) };
    }
    let signum: c_int = match as_signum(SIGUSR1) {
        Ok(signum) => signum,
        // SAFETY: as above.
        Err(_) => unsafe { bindings::_exit::_exit(CHILD_FAIL) },
    };
    if kill(i32::from(parent), signum) != 0 {
        // SAFETY: as above.
        unsafe { bindings::_exit::_exit(CHILD_FAIL) };
    }
    // SAFETY: as above.
    unsafe { bindings::_exit::_exit(SIGNALLER_OK) };
}

/// Forks a signaller child. Returns the child's PID in the parent; the child never returns here.
fn spawn_signaller() -> Result<ProcessIdentifier, Error> {
    let ret: pid_t = bindings::fork::fork();
    if ret == 0 {
        run_signaller_child();
    }
    assert!(ret > 0, "fork() failed in parent (ret={})", ret);
    Ok(ProcessIdentifier::from(ret))
}

/// Reaps a signaller child and asserts it completed successfully.
fn reap_signaller(child: ProcessIdentifier) {
    let mut status: c_int = 0;
    // SAFETY: `status` points to a valid `c_int`.
    let reaped: pid_t = unsafe { bindings::waitpid::waitpid(i32::from(child), &raw mut status, 0) };
    assert!(
        reaped == i32::from(child),
        "waitpid() must reap the signaller child (ret={}, child={})",
        reaped,
        i32::from(child)
    );
    assert!(
        wifexited(status),
        "signaller child must surface as a normal exit (status={:#x})",
        status
    );
    assert!(
        wexitstatus(status) == SIGNALLER_OK,
        "signaller child failed to post the signal (status={})",
        wexitstatus(status)
    );
}

/// Verifies that a deliverable caught signal interrupts a thread blocked in `recv()`, returning
/// `EINTR` and running the handler, when the handler is installed without `SA_RESTART`.
fn test_eintr_interrupts_recv() -> Result<(), Error> {
    HANDLER_RAN.store(false, Ordering::SeqCst);
    install_sigusr1_handler(0)?;

    let signaller: ProcessIdentifier = spawn_signaller()?;
    // Release the signaller, then block. The relayed cross-process signal arrives once we are parked
    // in recv().
    send_empty(signaller)?;
    let result: Result<Message, Error> = ipc::__kcall_recv();

    assert!(
        HANDLER_RAN.load(Ordering::SeqCst),
        "SIGUSR1 handler did not run after interrupting a blocked recv()"
    );
    assert!(is_eintr_err(&result), "recv() must report EINTR when interrupted by a caught signal");
    reap_signaller(signaller);
    Ok(())
}

/// Verifies that a deliverable caught signal interrupts a thread blocked in a timed sleep, returning
/// `EINTR` and running the handler, when the handler is installed without `SA_RESTART`.
fn test_eintr_interrupts_sleep() -> Result<(), Error> {
    HANDLER_RAN.store(false, Ordering::SeqCst);
    install_sigusr1_handler(0)?;

    let signaller: ProcessIdentifier = spawn_signaller()?;
    send_empty(signaller)?;
    // Comfortably longer than the signal needs to arrive, so the sleep is always interrupted
    // mid-wait rather than completing on its own, yet bounded so a regression does not stall the
    // suite for an hour.
    let req: timespec = timespec {
        tv_sec: INTERRUPTIBLE_SLEEP_SECS,
        tv_nsec: 0,
    };
    // SAFETY: `req` is a valid `timespec`; passing a null `rem` is permitted.
    let ret: c_int = unsafe { nanosleep(&raw const req, ptr::null_mut()) };

    assert!(
        HANDLER_RAN.load(Ordering::SeqCst),
        "SIGUSR1 handler did not run after interrupting a blocked sleep"
    );
    assert!(ret == -1, "nanosleep() must report interruption (ret={})", ret);
    assert!(
        read_errno() == ErrorCode::Interrupted.get(),
        "nanosleep() must fail with EINTR (errno={})",
        read_errno()
    );
    reap_signaller(signaller);
    Ok(())
}

/// Verifies that a deliverable caught signal interrupts a thread blocked in `usleep()`, which then
/// fails with `EINTR` after the handler runs, when the handler is installed without `SA_RESTART`.
fn test_eintr_interrupts_usleep() -> Result<(), Error> {
    HANDLER_RAN.store(false, Ordering::SeqCst);
    install_sigusr1_handler(0)?;

    // Sleep for as long as the interruptible `nanosleep()` above, for the same reasons. The interval
    // exceeds one second, which `usleep()` honors rather than rejecting, so the sleep is still in
    // progress when the signal arrives.
    let usec: c_uint = c_uint::try_from(INTERRUPTIBLE_SLEEP_SECS * MICROSECONDS_PER_SECOND)
        .map_err(|_| Error::new(ErrorCode::ValueOutOfRange, "sleep interval out of range"))?;

    let signaller: ProcessIdentifier = spawn_signaller()?;
    send_empty(signaller)?;
    let ret: c_int = usleep(usec);

    assert!(
        HANDLER_RAN.load(Ordering::SeqCst),
        "SIGUSR1 handler did not run after interrupting a blocked usleep()"
    );
    assert!(ret == -1, "usleep() must report interruption (ret={})", ret);
    assert!(
        read_errno() == ErrorCode::Interrupted.get(),
        "usleep() must fail with EINTR (errno={})",
        read_errno()
    );
    reap_signaller(signaller);
    Ok(())
}

/// Verifies that an `SA_RESTART` handler does not restart a blocked sleep: as on Linux, the sleep
/// is interrupted, the handler runs, and the call fails with `EINTR` instead of sleeping again.
fn test_sa_restart_does_not_restart_sleep() -> Result<(), Error> {
    HANDLER_RAN.store(false, Ordering::SeqCst);
    install_sigusr1_handler(SA_RESTART)?;

    let signaller: ProcessIdentifier = spawn_signaller()?;
    send_empty(signaller)?;
    // As long as the interruptible `nanosleep()` above, for the same reasons. A restarted sleep
    // would run for the whole interval again and then complete successfully.
    let req: timespec = timespec {
        tv_sec: INTERRUPTIBLE_SLEEP_SECS,
        tv_nsec: 0,
    };
    // SAFETY: `req` is a valid `timespec`; passing a null `rem` is permitted.
    let ret: c_int = unsafe { nanosleep(&raw const req, ptr::null_mut()) };

    assert!(
        HANDLER_RAN.load(Ordering::SeqCst),
        "SIGUSR1 handler did not run during an SA_RESTART sleep"
    );
    assert!(ret == -1, "SA_RESTART nanosleep() must report interruption (ret={})", ret);
    assert!(
        read_errno() == ErrorCode::Interrupted.get(),
        "SA_RESTART nanosleep() must fail with EINTR (errno={})",
        read_errno()
    );
    reap_signaller(signaller);
    Ok(())
}

/// Data that the program image maps read-only, so that the kernel must not store anything there on
/// behalf of the caller.
static READ_ONLY_DATA: [u8; READ_ONLY_SIZE] = [READ_ONLY_BYTE; READ_ONLY_SIZE];

/// Verifies that a sleep that a caught signal interrupts fails with `EFAULT`, once the handler
/// runs, when the kernel cannot store the unslept time where the caller asked it to: outside user
/// space, in an unmapped page of user space, or in a read-only page of user space, which the kernel
/// must leave untouched.
fn test_interrupted_sleep_reports_bad_remaining_address() -> Result<(), Error> {
    let destinations: [(&str, usize); 3] = [
        ("outside user space", KERNEL_SPACE_ADDRESS),
        ("in an unmapped page", USER_MMAP_END_RAW),
        ("in a read-only page", READ_ONLY_DATA.as_ptr().addr()),
    ];
    for (destination, address) in destinations {
        interrupt_sleep_with_bad_remaining_address(destination, address)?;
    }

    // SAFETY: `READ_ONLY_DATA` is a valid, initialized, and properly aligned static. The volatile read
    // keeps the compiler from assuming its contents.
    let data: [u8; READ_ONLY_SIZE] = unsafe { ptr::read_volatile(&raw const READ_ONLY_DATA) };
    assert!(
        data.iter().all(|byte| *byte == READ_ONLY_BYTE),
        "an interrupted sleep must not store the unslept time in a read-only page"
    );
    Ok(())
}

/// Interrupts a sleep with a caught signal, asking the kernel to store the unslept time at
/// `address`, which lies `destination`, and checks that the handler runs and the sleep then fails
/// with `EFAULT`.
fn interrupt_sleep_with_bad_remaining_address(
    destination: &str,
    address: usize,
) -> Result<(), Error> {
    HANDLER_RAN.store(false, Ordering::SeqCst);
    install_sigusr1_handler(0)?;

    let signaller: ProcessIdentifier = spawn_signaller()?;
    send_empty(signaller)?;
    // As long as the interruptible `nanosleep()` above, for the same reasons. The sleep kernel call
    // is issued directly, because its wrapper only ever passes valid storage for the unslept time.
    let seconds: u32 = u32::try_from(INTERRUPTIBLE_SLEEP_SECS)
        .map_err(|_| Error::new(ErrorCode::ValueOutOfRange, "sleep interval out of range"))?;
    let remaining: u32 = u32::try_from(address)
        .map_err(|_| Error::new(ErrorCode::ValueOutOfRange, "address out of range"))?;
    let result: i64 = ::sys::kcall3!(KcallNumber::Sleep.into(), seconds, 0, remaining);

    assert!(
        HANDLER_RAN.load(Ordering::SeqCst),
        "SIGUSR1 handler did not run after interrupting a blocked sleep"
    );
    assert!(
        matches!(ErrorCode::try_from(result), Ok(ErrorCode::BadAddress)),
        "sleep must fail with EFAULT if the unslept time cannot be stored {} (address={:#x}, \
         result={})",
        destination,
        address,
        result
    );
    reap_signaller(signaller);
    Ok(())
}

/// Verifies that `sigsuspend()` blocks with the supplied mask installed, is interrupted by a caught
/// signal whose handler runs, and then reports `EINTR`.
fn test_sigsuspend_returns_after_handler() -> Result<(), Error> {
    HANDLER_RAN.store(false, Ordering::SeqCst);
    install_sigusr1_handler(0)?;

    let signaller: ProcessIdentifier = spawn_signaller()?;
    send_empty(signaller)?;
    // Suspend with an empty mask so SIGUSR1 remains deliverable.
    let mask: SigSet = 0;
    // SAFETY: `mask` points to a valid `SigSet` for the duration of the call.
    let result: Result<(), Error> = unsafe { pm::__kcall_sigsuspend(&raw const mask) };

    assert!(HANDLER_RAN.load(Ordering::SeqCst), "SIGUSR1 handler did not run during sigsuspend()");
    assert!(
        matches!(&result, Err(error) if error.code.get() == ErrorCode::Interrupted.get()),
        "sigsuspend() must report EINTR after a handler runs"
    );
    reap_signaller(signaller);
    Ok(())
}

/// Verifies that `sigsuspend()` immediately delivers a signal that was already pending and becomes
/// unblocked under the temporary mask, instead of sleeping until a later signal arrives.
fn test_sigsuspend_delivers_pending_unblocked_signal() -> Result<(), Error> {
    HANDLER_RAN.store(false, Ordering::SeqCst);
    install_sigusr1_handler(0)?;

    let bit: SigSet = 1u64 << (SIGUSR1 - 1);
    let block: SigSet = bit;
    let mut old: SigSet = 0;
    // Block SIGUSR1 so the self-directed signal below becomes pending.
    // SAFETY: `block` and `old` point to valid `SigSet` values.
    unsafe { pm::__kcall_sigprocmask(SIG_BLOCK, &raw const block, &raw mut old) }?;

    let caller: ProcessIdentifier = pm::getpid_uncached()?;
    post_signal(caller, as_signum(SIGUSR1)?);
    assert!(!HANDLER_RAN.load(Ordering::SeqCst), "a blocked signal must stay pending");

    let suspend_mask: SigSet = old & !bit;
    // SAFETY: `suspend_mask` points to a valid `SigSet` for the duration of the call.
    let result: Result<(), Error> = unsafe { pm::__kcall_sigsuspend(&raw const suspend_mask) };

    assert!(
        HANDLER_RAN.load(Ordering::SeqCst),
        "sigsuspend() did not deliver the already-pending SIGUSR1"
    );
    assert!(
        matches!(&result, Err(error) if error.code.get() == ErrorCode::Interrupted.get()),
        "sigsuspend() must report EINTR after delivering a pending signal"
    );

    let mut current: SigSet = 0;
    // SAFETY: `current` points to a valid `SigSet`; a null `set` requests only the old mask.
    unsafe { pm::__kcall_sigprocmask(SIG_SETMASK, ptr::null(), &raw mut current) }?;
    assert!(
        current & bit != 0,
        "sigsuspend() must restore the pre-suspend blocked mask (current={:#x})",
        current
    );

    // Restore the mask that was in effect before this test blocked SIGUSR1.
    // SAFETY: `old` points to a valid `SigSet`; the old-mask output is not requested.
    unsafe { pm::__kcall_sigprocmask(SIG_SETMASK, &raw const old, ptr::null_mut()) }?;
    Ok(())
}

/// Verifies that `sigpending()` reports a signal that is posted while blocked, that the blocked
/// signal is not delivered, and that unblocking it delivers it and clears it from the pending set.
fn test_sigpending_reports_blocked_pending() -> Result<(), Error> {
    HANDLER_RAN.store(false, Ordering::SeqCst);
    install_sigusr1_handler(0)?;

    let bit: SigSet = 1u64 << (SIGUSR1 - 1);
    let block: SigSet = bit;
    let mut old: SigSet = 0;
    // Block SIGUSR1 so a self-directed post stays pending instead of being delivered.
    // SAFETY: `block` and `old` point to valid `SigSet` values.
    unsafe { pm::__kcall_sigprocmask(SIG_BLOCK, &raw const block, &raw mut old) }?;

    // Post SIGUSR1 to ourselves; it is blocked, so it must remain pending and undelivered.
    let caller: ProcessIdentifier = pm::getpid_uncached()?;
    post_signal(caller, as_signum(SIGUSR1)?);
    assert!(!HANDLER_RAN.load(Ordering::SeqCst), "a blocked signal must not be delivered");

    // sigpending() must report the pending-but-blocked signal.
    let mut pending: SigSet = 0;
    // SAFETY: `pending` points to a valid `SigSet`.
    unsafe { pm::__kcall_sigpending(&raw mut pending) }?;
    assert!(
        pending & bit != 0,
        "sigpending() must report the pending-but-blocked SIGUSR1 (pending={:#x})",
        pending
    );

    // Unblocking delivers the pending signal at this call's return-to-user boundary.
    // SAFETY: `old` points to a valid `SigSet`.
    unsafe { pm::__kcall_sigprocmask(SIG_SETMASK, &raw const old, ptr::null_mut()) }?;
    assert!(HANDLER_RAN.load(Ordering::SeqCst), "unblocking a pending signal must deliver it");

    // It must no longer be pending.
    let mut pending_after: SigSet = 0;
    // SAFETY: `pending_after` points to a valid `SigSet`.
    unsafe { pm::__kcall_sigpending(&raw mut pending_after) }?;
    assert!(
        pending_after & bit == 0,
        "a delivered signal must clear from the pending set (pending={:#x})",
        pending_after
    );
    Ok(())
}

/// Queues a blocked default signal, proves it is pending, and exercises its selected delivery path.
fn pending_default_child(mode: PendingDefault) -> Result<c_int, Error> {
    let signum: usize = if mode == PendingDefault::Stop {
        SIGTSTP
    } else {
        SIGTERM
    };
    let bit: SigSet = 1u64 << (signum - 1);
    let c_signum: c_int = as_signum(signum)?;
    // SAFETY: `bit` points to a valid mask; the old-mask output is not requested.
    unsafe { pm::__kcall_sigprocmask(SIG_BLOCK, &raw const bit, ptr::null_mut()) }?;
    if mode == PendingDefault::ResetDefault {
        let caught: SigAction = SigAction {
            sa_handler: sigusr1_handler_addr(),
            sa_mask: 0,
            sa_flags: 0,
            sa_sigaction: 0,
        };
        // SAFETY: `caught` points to a valid action; the old-action output is not requested.
        unsafe { pm::__kcall_sigaction(c_signum, &raw const caught, ptr::null_mut()) }?;
    }
    post_signal(pm::getpid_uncached()?, c_signum);
    let mut pending: SigSet = 0;
    // SAFETY: `pending` points to a valid signal set.
    unsafe { pm::__kcall_sigpending(&raw mut pending) }?;
    assert!(pending & bit != 0, "blocked default must remain pending (mode={mode:?})");
    if mode == PendingDefault::Blocked {
        return Ok(PENDING_VERIFIED);
    }
    if mode == PendingDefault::ResetDefault {
        let default: SigAction = SigAction {
            sa_handler: SIG_DFL,
            sa_mask: 0,
            sa_flags: 0,
            sa_sigaction: 0,
        };
        // SAFETY: `default` points to a valid action; the signal remains blocked.
        unsafe { pm::__kcall_sigaction(c_signum, &raw const default, ptr::null_mut()) }?;
        // SAFETY: `pending` points to a valid signal set.
        unsafe { pm::__kcall_sigpending(&raw mut pending) }?;
        assert!(pending & bit != 0, "resetting to default must preserve a blocked pending signal");
    }
    if mode == PendingDefault::Stop {
        notify_ready(pm::__kcall_getppid()?)?;
    }
    if mode == PendingDefault::Suspend {
        let mask: SigSet = 0;
        // SAFETY: `mask` points to a valid temporary mask.
        let _ = unsafe { pm::__kcall_sigsuspend(&raw const mask) };
    } else {
        // SAFETY: `bit` points to a valid mask; the old-mask output is not requested.
        unsafe { pm::__kcall_sigprocmask(SIG_UNBLOCK, &raw const bit, ptr::null_mut()) }?;
    }
    Ok(if mode == PendingDefault::Stop {
        PENDING_VERIFIED
    } else {
        CHILD_NOT_KILLED
    })
}

/// Verifies real pending default termination and stop/resume across mask and disposition changes.
fn test_pending_default_actions() -> Result<(), Error> {
    for mode in [
        PendingDefault::Blocked,
        PendingDefault::Unblock,
        PendingDefault::ResetDefault,
        PendingDefault::Suspend,
        PendingDefault::Stop,
    ] {
        let child: pid_t = bindings::fork::fork();
        if child == 0 {
            let status: c_int = match pending_default_child(mode) {
                Ok(status) => status,
                Err(error) => {
                    error!("pending-default child failed (mode={mode:?}, error={error:?})");
                    CHILD_FAIL
                },
            };
            // SAFETY: the child holds no resources requiring cleanup.
            unsafe { bindings::_exit::_exit(status) };
        }
        assert!(child > 0, "fork() failed for pending default (mode={mode:?})");
        let mut status: c_int = 0;
        if mode == PendingDefault::Stop {
            await_ready()?;
            for _ in 0..STOP_POLL_ATTEMPTS {
                // SAFETY: `status` points to a valid status buffer.
                let polled: pid_t =
                    unsafe { bindings::waitpid::waitpid(child, &raw mut status, WNOHANG) };
                assert!(polled == 0, "unblocked SIGTSTP must stop the child (ret={polled})");
            }
            post_signal(ProcessIdentifier::from(child), as_signum(SIGCONT)?);
        }
        // SAFETY: `status` points to a valid status buffer.
        let reaped: pid_t = unsafe { bindings::waitpid::waitpid(child, &raw mut status, 0) };
        assert!(reaped == child && wifexited(status), "pending-default child was not reaped");
        let expected: c_int = if matches!(mode, PendingDefault::Blocked | PendingDefault::Stop) {
            PENDING_VERIFIED
        } else {
            ErrorCode::Interrupted.get()
        };
        assert!(
            wexitstatus(status) == expected,
            "wrong pending-default exit (mode={mode:?}, status={status:#x}, expected={expected})"
        );
    }
    Ok(())
}

//==================================================================================================
// Preemption Delivery
//==================================================================================================

/// Upper bound on the iterations of the compute-bound child's loop. The handler is expected within a
/// few scheduling quanta of the signal being posted, a small fraction of the seconds this loop takes
/// to run to completion, while the bound keeps a delivery regression from stalling the suite.
const COMPUTE_LOOP_ITERATIONS: u64 = 1 << 32;

/// Seed of the linear congruential generator stepped by the compute-bound child.
const COMPUTE_SEED: u64 = 0x0123_4567_89ab_cdef;
/// Multiplier of the linear congruential generator stepped by the compute-bound child.
const COMPUTE_MULTIPLIER: u64 = 6_364_136_223_846_793_005;
/// Increment of the linear congruential generator stepped by the compute-bound child.
const COMPUTE_INCREMENT: u64 = 1_442_695_040_888_963_407;

/// Exit status reported by the compute-bound child when its handler ran before its loop completed
/// and the computation the handler interrupted resumed intact.
const COMPUTE_HANDLED: c_int = 66;
/// Exit status reported by the compute-bound child when its loop ran to completion without its
/// handler ever running.
const COMPUTE_NOT_HANDLED: c_int = 67;
/// Exit status reported by the compute-bound child when its handler ran but the computation it
/// interrupted did not resume exactly where it was preempted.
const COMPUTE_CORRUPTED: c_int = 68;
/// Exit status reported by the compute-bound child when it could not place its loop just above a
/// page boundary of fresh stack, so the test would not exercise what it claims to.
const COMPUTE_UNPLACED: c_int = 69;

/// Size of a page of the user stack, in bytes.
const PAGE_SIZE: usize = 4096;

/// Depth, in bytes, of the stack that the compute-bound child descends through before it places
/// its loop at a page boundary, and again how much deeper it may go to find one. This is far deeper
/// than the rest of this suite uses the stack, so the pages below the loop were never touched and
/// are therefore not mapped yet.
const COMPUTE_STACK_DESCENT: usize = 128 * 1024;

/// Width, in bytes, of the window above a page boundary in which the compute-bound child places its
/// loop, beyond one frame stride. The stack pointer then lies less than a stride plus this width
/// above the boundary, too close to fit a signal frame below it within the page.
const COMPUTE_STACK_WINDOW: usize = 256;

/// Placement of the compute-bound child's loop on its stack.
#[derive(Clone, Copy)]
enum ComputeStack {
    /// The child's current stack, whose pages below the loop are already mapped.
    Current,
    /// Fresh stack just above a page boundary, so that the signal frame built below the interrupted
    /// loop extends into a stack page that is not mapped yet.
    PageBoundary,
}

/// Advances the compute-bound child's linear congruential generator by one step.
fn compute_step(state: u64) -> u64 {
    state
        .wrapping_mul(COMPUTE_MULTIPLIER)
        .wrapping_add(COMPUTE_INCREMENT)
}

/// Runs the compute-bound child's loop, which makes no kernel calls, until it observes the handler
/// or runs to completion. Returns the final generator state and the number of completed steps. It is
/// always inlined, so the loop runs in the frame of its caller.
#[inline(always)]
fn compute_until_handled() -> (u64, u64) {
    let mut state: u64 = black_box(COMPUTE_SEED);
    let mut iterations: u64 = 0;
    while iterations < COMPUTE_LOOP_ITERATIONS && !HANDLER_RAN.load(Ordering::SeqCst) {
        state = compute_step(state);
        iterations += 1;
    }
    (state, iterations)
}

/// Recurses one frame at a time and runs the compute loop in the first frame that lies below
/// `floor` and just above a page boundary. Frames are only touched on the way down, so the pages
/// below that frame are not mapped yet, and the signal frame built below the interrupted loop must
/// extend into one of them. Exits with [`COMPUTE_UNPLACED`] if no such frame is found above `limit`.
#[inline(never)]
fn compute_at_page_boundary(floor: usize, limit: usize, previous: Option<usize>) -> (u64, u64) {
    let marker: u8 = black_box(0);
    let here: usize = ptr::from_ref(&marker).addr();
    if here < limit {
        // SAFETY: the freshly forked child holds no resources requiring cleanup.
        unsafe { bindings::_exit::_exit(COMPUTE_UNPLACED) };
    }

    // The stack pointer of this frame lies less than one frame stride below `marker`, so an offset
    // of at least one stride keeps it in the same page, at most a stride plus the window above the
    // page boundary.
    let at_boundary: bool = match previous {
        Some(previous) => {
            let stride: usize = previous.saturating_sub(here);
            let offset: usize = here % PAGE_SIZE;
            here < floor && offset >= stride && offset < stride + COMPUTE_STACK_WINDOW
        },
        None => false,
    };
    let result: (u64, u64) = if at_boundary {
        compute_until_handled()
    } else {
        compute_at_page_boundary(floor, limit, Some(here))
    };

    // Keep this frame live across the recursive call, so the recursion is not turned into a loop.
    black_box(&marker);
    result
}

/// Child entry point for the compute-bound delivery tests. Installs and unblocks a `SIGUSR1` handler,
/// notifies the parent, and then runs a bounded loop that makes no kernel calls, placed on its stack
/// as `stack` requests. The handler can only run if the signal is delivered when the child returns
/// from an interrupt, such as the timer interrupt that preempts it. The loop stops as soon as it
/// observes the handler. The child then replays the steps it completed without interruption to
/// confirm that the handler resumed the interrupted computation exactly, and reports the outcome
/// through its exit status. Never returns.
fn run_compute_child(stack: ComputeStack) -> ! {
    HANDLER_RAN.store(false, Ordering::SeqCst);
    let parent: ProcessIdentifier = match pm::__kcall_getppid() {
        Ok(parent) => parent,
        // SAFETY: the freshly forked child holds no resources requiring cleanup.
        Err(_) => unsafe { bindings::_exit::_exit(CHILD_FAIL) },
    };
    if install_sigusr1_handler(0).is_err() {
        // SAFETY: as above.
        unsafe { bindings::_exit::_exit(CHILD_FAIL) };
    }
    let unblock: SigSet = 1u64 << (SIGUSR1 - 1);
    // SAFETY: `unblock` points to a valid `SigSet`; the old-mask output is not requested.
    let unblocked: Result<(), Error> =
        unsafe { pm::__kcall_sigprocmask(SIG_UNBLOCK, &raw const unblock, ptr::null_mut()) };
    if unblocked.is_err() {
        // SAFETY: as above.
        unsafe { bindings::_exit::_exit(CHILD_FAIL) };
    }

    // This is the last kernel call before the loop. The parent posts the signal only after this
    // notification arrives, so the signal cannot be delivered when a kernel call returns.
    if notify_ready(parent).is_err() {
        // SAFETY: as above.
        unsafe { bindings::_exit::_exit(CHILD_FAIL) };
    }

    let (state, iterations): (u64, u64) = match stack {
        ComputeStack::Current => compute_until_handled(),
        ComputeStack::PageBoundary => {
            let marker: u8 = black_box(0);
            let floor: usize = ptr::from_ref(&marker)
                .addr()
                .saturating_sub(COMPUTE_STACK_DESCENT);
            let limit: usize = floor.saturating_sub(COMPUTE_STACK_DESCENT);
            compute_at_page_boundary(floor, limit, None)
        },
    };

    if !HANDLER_RAN.load(Ordering::SeqCst) {
        // SAFETY: as above.
        unsafe { bindings::_exit::_exit(COMPUTE_NOT_HANDLED) };
    }

    // The loop state lives in registers, which the handler clobbers; only an exact restoration of
    // the interrupted context reproduces the uninterrupted result.
    let mut expected: u64 = black_box(COMPUTE_SEED);
    for _ in 0..iterations {
        expected = compute_step(expected);
    }
    if expected != state {
        // SAFETY: as above.
        unsafe { bindings::_exit::_exit(COMPUTE_CORRUPTED) };
    }

    // SAFETY: as above.
    unsafe { bindings::_exit::_exit(COMPUTE_HANDLED) };
}

/// Forks a compute-bound child that places its loop as `stack` requests. Returns the child's PID in
/// the parent; the child never returns here.
fn spawn_compute_child(stack: ComputeStack) -> Result<ProcessIdentifier, Error> {
    let ret: pid_t = bindings::fork::fork();
    if ret == 0 {
        run_compute_child(stack);
    }
    assert!(ret > 0, "fork() failed in parent (ret={})", ret);
    Ok(ProcessIdentifier::from(ret))
}

/// Spawns a compute-bound child that places its loop as `stack` requests, posts `SIGUSR1` to it once
/// it is about to start its loop, and asserts that the handler ran before the loop completed and
/// resumed the interrupted computation intact.
fn signal_compute_child(stack: ComputeStack) -> Result<(), Error> {
    let child: ProcessIdentifier = spawn_compute_child(stack)?;
    await_ready()?;
    post_signal(child, as_signum(SIGUSR1)?);

    let mut status: c_int = 0;
    // SAFETY: `status` points to a valid `c_int`.
    let reaped: pid_t = unsafe { bindings::waitpid::waitpid(i32::from(child), &raw mut status, 0) };
    assert!(
        reaped == i32::from(child),
        "waitpid() must reap the compute-bound child (ret={}, child={})",
        reaped,
        i32::from(child)
    );
    assert!(
        wifexited(status),
        "compute-bound child must surface as a normal exit (status={:#x})",
        status
    );
    let code: c_int = wexitstatus(status);
    assert!(
        code != ErrorCode::Interrupted.get(),
        "compute-bound child was terminated instead of running its SIGUSR1 handler"
    );
    assert!(
        code != COMPUTE_NOT_HANDLED,
        "SIGUSR1 handler did not run before the compute-bound child's loop completed"
    );
    assert!(
        code != COMPUTE_CORRUPTED,
        "SIGUSR1 handler did not resume the interrupted computation intact"
    );
    assert!(
        code != COMPUTE_UNPLACED,
        "compute-bound child could not place its loop just above a page boundary"
    );
    assert!(
        code == COMPUTE_HANDLED,
        "compute-bound child exited with an unexpected status (got={}, expected={})",
        code,
        COMPUTE_HANDLED
    );
    Ok(())
}

/// Verifies that a caught signal preempts a compute-bound thread that makes no kernel calls. The
/// child spins in a bounded pure-compute loop, so its handler can only run when the signal is
/// delivered on an interrupt return path, notably that of the timer interrupt through which the
/// preempted child resumes. The child must observe its handler before the loop completes, and the
/// computation the handler interrupted must resume intact.
fn test_caught_signal_preempts_compute_loop() -> Result<(), Error> {
    signal_compute_child(ComputeStack::Current)
}

/// Verifies that a caught signal preempts a compute-bound thread whose stack pointer sits just above
/// a page boundary of its demand-paged stack. The signal frame then extends into a stack page that
/// was never touched, which the kernel must allocate on demand, exactly as it would for a user
/// write, instead of terminating the process.
fn test_caught_signal_preempts_compute_loop_at_page_boundary() -> Result<(), Error> {
    signal_compute_child(ComputeStack::PageBoundary)
}

//==================================================================================================
// Job Control (Stop/Continue)
//==================================================================================================

/// Exit status reported by a job-control child once it is continued and resumes past its gating
/// receive. Observing it after a stop/continue cycle proves the child was suspended and then
/// resumed rather than running straight through.
const JOBCTL_RESUMED: c_int = 88;

/// Number of non-blocking wait polls used to confirm a stopped child makes no progress. Each poll is
/// a process-manager round-trip that yields the CPU, so a child that was *not* stopped would be
/// scheduled, consume its go-message, and exit within these opportunities — turning a broken stop
/// into a caught regression rather than a silent pass.
const STOP_POLL_ATTEMPTS: usize = 16;

/// Child entry point for the stop/continue test: notify the parent that it is about to block, then
/// block in `recv()` for the parent's go-message. The receive can only complete once the child is
/// scheduled, which a stopped child never is; on receiving the message the child exits with a
/// sentinel that proves it resumed. This function never returns to the caller.
fn run_jobctl_child() -> ! {
    let parent: ProcessIdentifier = match pm::__kcall_getppid() {
        Ok(parent) => parent,
        // SAFETY: the freshly forked child holds no resources requiring cleanup.
        Err(_) => unsafe { bindings::_exit::_exit(CHILD_FAIL) },
    };
    if notify_ready(parent).is_err() {
        // SAFETY: as above.
        unsafe { bindings::_exit::_exit(CHILD_FAIL) };
    }
    // Block until the parent's go-message arrives. While the child is stopped this cannot complete,
    // because the child is never scheduled to receive it.
    if ipc::__kcall_recv().is_err() {
        // SAFETY: as above.
        unsafe { bindings::_exit::_exit(CHILD_FAIL) };
    }
    // SAFETY: as above.
    unsafe { bindings::_exit::_exit(JOBCTL_RESUMED) };
}

/// Forks a job-control child. Returns the child's PID in the parent; the child never returns here.
fn spawn_jobctl_child() -> Result<ProcessIdentifier, Error> {
    let ret: pid_t = bindings::fork::fork();
    if ret == 0 {
        run_jobctl_child();
    }
    assert!(ret > 0, "fork() failed in parent (ret={})", ret);
    Ok(ProcessIdentifier::from(ret))
}

/// Verifies that `SIGSTOP` suspends a process and `SIGCONT` resumes it. The parent stops the child,
/// makes its go-message available, and confirms the child makes no progress (it never terminates
/// despite the message being deliverable). It then continues the child, which consumes the message
/// and exits with [`JOBCTL_RESUMED`], proving the suspension was lifted and the child resumed from
/// exactly where it was stopped.
fn test_sigstop_stops_and_sigcont_resumes() -> Result<(), Error> {
    let child: ProcessIdentifier = spawn_jobctl_child()?;
    // The child has reached (or is about to reach) its gating receive by the time its readiness
    // notification arrives.
    await_ready()?;

    // Stop the child. The cross-process post is relayed through the process-manager daemon, so the
    // stop is in effect by the time `kill()` returns.
    post_signal(child, as_signum(SIGSTOP)?);

    // Make the go-message available. A running child would consume it and exit; a stopped child
    // cannot run, so the message stays buffered and the child stays alive.
    send_empty(child)?;

    // Confirm the stopped child makes no progress: across repeated scheduling opportunities it is
    // never terminated, even though its go-message is already deliverable.
    let mut status: c_int = 0;
    for _ in 0..STOP_POLL_ATTEMPTS {
        // SAFETY: `status` points to a valid `c_int`.
        let polled: pid_t =
            unsafe { bindings::waitpid::waitpid(i32::from(child), &raw mut status, WNOHANG) };
        assert!(
            polled == 0,
            "a stopped child must not terminate (ret={}, errno={})",
            polled,
            read_errno()
        );
    }

    // Continue the child. It is scheduled again, completes its gating receive, and exits.
    post_signal(child, as_signum(SIGCONT)?);

    // SAFETY: `status` points to a valid `c_int`.
    let reaped: pid_t = unsafe { bindings::waitpid::waitpid(i32::from(child), &raw mut status, 0) };
    assert!(
        reaped == i32::from(child),
        "waitpid() must reap the continued child (ret={}, child={})",
        reaped,
        i32::from(child)
    );
    assert!(
        wifexited(status),
        "continued child must surface as a normal exit (status={:#x})",
        status
    );
    assert!(
        wexitstatus(status) == JOBCTL_RESUMED,
        "continued child must exit with the resume sentinel (got={}, expected={})",
        wexitstatus(status),
        JOBCTL_RESUMED
    );
    Ok(())
}

/// Verifies that `SIGSTOP` is uncatchable: its disposition cannot be changed, so installing a
/// handler for it is rejected.
fn test_sigstop_is_uncatchable() -> Result<(), Error> {
    let act: SigAction = SigAction {
        sa_handler: sigusr1_handler_addr(),
        sa_mask: 0,
        sa_flags: 0,
        sa_sigaction: 0,
    };
    // SAFETY: `act` is a valid, properly aligned `SigAction`; the old-action pointer is null.
    let ret: Result<(), Error> =
        unsafe { pm::__kcall_sigaction(as_signum(SIGSTOP)?, &raw const act, ptr::null_mut()) };
    assert!(
        matches!(&ret, Err(error) if error.code.get() == ErrorCode::InvalidArgument.get()),
        "installing a handler for the uncatchable SIGSTOP must be rejected"
    );
    Ok(())
}

/// Records whether the child's `SIGCONT` handler ran.
static CONT_HANDLER_RAN: AtomicBool = AtomicBool::new(false);

/// Exit status reported by the caught-`SIGCONT` child when it resumed *and* its handler ran.
const CONT_RESUMED_WITH_HANDLER: c_int = 99;
/// Exit status reported by the caught-`SIGCONT` child when it resumed but its handler did not run.
const CONT_RESUMED_NO_HANDLER: c_int = 98;

/// Handler installed by the caught-`SIGCONT` child; records that the continue signal was delivered.
extern "C" fn sigcont_handler(_signum: c_int) {
    CONT_HANDLER_RAN.store(true, Ordering::SeqCst);
}

/// Returns the address of [`sigcont_handler`] for the `sa_handler` slot.
#[allow(clippy::as_conversions)]
fn sigcont_handler_addr() -> usize {
    sigcont_handler as *const () as usize
}

/// Child entry point for the caught-`SIGCONT` test. Installs a `SIGCONT` handler, then blocks in a
/// gating receive (retrying across an interruption by the continue signal itself). On resuming it
/// reports, through its exit status, whether the handler ran — proving `SIGCONT` both resumed the
/// stopped process and ran its handler. Never returns.
fn run_jobctl_handler_child() -> ! {
    CONT_HANDLER_RAN.store(false, Ordering::SeqCst);
    let parent: ProcessIdentifier = match pm::__kcall_getppid() {
        Ok(parent) => parent,
        // SAFETY: the freshly forked child holds no resources requiring cleanup.
        Err(_) => unsafe { bindings::_exit::_exit(CHILD_FAIL) },
    };

    // Install a catching disposition for SIGCONT.
    let act: SigAction = SigAction {
        sa_handler: sigcont_handler_addr(),
        sa_mask: 0,
        sa_flags: 0,
        sa_sigaction: 0,
    };
    let signum: c_int = match as_signum(SIGCONT) {
        Ok(signum) => signum,
        // SAFETY: as above.
        Err(_) => unsafe { bindings::_exit::_exit(CHILD_FAIL) },
    };
    // SAFETY: `act` is a valid, properly aligned `SigAction`; the old-action pointer is null.
    if unsafe { pm::__kcall_sigaction(signum, &raw const act, ptr::null_mut()) }.is_err() {
        // SAFETY: as above.
        unsafe { bindings::_exit::_exit(CHILD_FAIL) };
    }

    if notify_ready(parent).is_err() {
        // SAFETY: as above.
        unsafe { bindings::_exit::_exit(CHILD_FAIL) };
    }

    // Block until the parent's go-message arrives. Continuing the stopped child with the caught
    // SIGCONT may interrupt this receive (delivering the handler); retry until it completes.
    loop {
        match ipc::__kcall_recv() {
            Ok(_) => break,
            Err(error) if error.code.get() == ErrorCode::Interrupted.get() => continue,
            // SAFETY: as above.
            Err(_) => unsafe { bindings::_exit::_exit(CHILD_FAIL) },
        }
    }

    if CONT_HANDLER_RAN.load(Ordering::SeqCst) {
        // SAFETY: as above.
        unsafe { bindings::_exit::_exit(CONT_RESUMED_WITH_HANDLER) };
    }
    // SAFETY: as above.
    unsafe { bindings::_exit::_exit(CONT_RESUMED_NO_HANDLER) };
}

/// Forks a caught-`SIGCONT` child. Returns the child's PID in the parent; the child never returns.
fn spawn_jobctl_handler_child() -> Result<ProcessIdentifier, Error> {
    let ret: pid_t = bindings::fork::fork();
    if ret == 0 {
        run_jobctl_handler_child();
    }
    assert!(ret > 0, "fork() failed in parent (ret={})", ret);
    Ok(ProcessIdentifier::from(ret))
}

/// Verifies that `SIGCONT` resumes a stopped process *and* runs an installed handler — i.e. its
/// continue effect is independent of its (catching) disposition. Without this, a stopped process
/// that caught `SIGCONT` would never be continued and would hang forever. The child installs a
/// `SIGCONT` handler, is stopped, and is then continued with `SIGCONT`; it exits with a sentinel
/// only if it both resumed and observed its handler having run.
fn test_caught_sigcont_continues_and_runs_handler() -> Result<(), Error> {
    let child: ProcessIdentifier = spawn_jobctl_handler_child()?;
    await_ready()?;

    post_signal(child, as_signum(SIGSTOP)?);
    send_empty(child)?;

    // Confirm the child is stopped: it makes no progress despite its go-message being deliverable.
    let mut status: c_int = 0;
    for _ in 0..STOP_POLL_ATTEMPTS {
        // SAFETY: `status` points to a valid `c_int`.
        let polled: pid_t =
            unsafe { bindings::waitpid::waitpid(i32::from(child), &raw mut status, WNOHANG) };
        assert!(
            polled == 0,
            "a stopped child with a caught SIGCONT must not terminate (ret={}, errno={})",
            polled,
            read_errno()
        );
    }

    // Continue the child with the caught SIGCONT. It must resume and run its handler.
    post_signal(child, as_signum(SIGCONT)?);

    // SAFETY: `status` points to a valid `c_int`.
    let reaped: pid_t = unsafe { bindings::waitpid::waitpid(i32::from(child), &raw mut status, 0) };
    assert!(
        reaped == i32::from(child),
        "waitpid() must reap the continued child (ret={}, child={})",
        reaped,
        i32::from(child)
    );
    assert!(
        wifexited(status),
        "continued child must surface as a normal exit (status={:#x})",
        status
    );
    assert!(
        wexitstatus(status) == CONT_RESUMED_WITH_HANDLER,
        "caught SIGCONT must both resume the stopped child and run its handler (exit={}, \
         resumed-without-handler={})",
        wexitstatus(status),
        CONT_RESUMED_NO_HANDLER
    );
    Ok(())
}

//==================================================================================================
// Fork Signal-State Inheritance
//==================================================================================================

/// Exit status reported by the fork-inheritance child when every inherited property is correct.
const INHERIT_OK: c_int = 55;
/// Exit status reported when the inherited `SIGUSR1` disposition is not the parent's handler.
const INHERIT_BAD_DISPOSITION: c_int = 56;
/// Exit status reported when the inherited blocked mask does not carry `SIGUSR2`.
const INHERIT_BAD_MASK: c_int = 57;
/// Exit status reported when the child's pending set was not cleared.
const INHERIT_BAD_PENDING: c_int = 58;

/// Child entry point for the fork-inheritance test. Confirms that the parent's signal state was
/// inherited per POSIX: the caught `SIGUSR1` disposition and the blocked `SIGUSR2` mask carry over,
/// while the pending set starts empty. Reports the outcome through its exit status. Never returns.
fn run_fork_inherit_child() -> ! {
    let signum: c_int = match as_signum(SIGUSR1) {
        Ok(signum) => signum,
        // SAFETY: the freshly forked child holds no resources requiring cleanup.
        Err(_) => unsafe { bindings::_exit::_exit(CHILD_FAIL) },
    };

    // The caught SIGUSR1 disposition must be inherited as the parent's handler.
    let mut old: SigAction = SigAction::default();
    // SAFETY: `old` points to a valid `SigAction`; a null `act` requests only the current action.
    if unsafe { pm::__kcall_sigaction(signum, ptr::null(), &raw mut old) }.is_err() {
        // SAFETY: as above.
        unsafe { bindings::_exit::_exit(CHILD_FAIL) };
    }
    if old.sa_handler != sigusr1_handler_addr() {
        // SAFETY: as above.
        unsafe { bindings::_exit::_exit(INHERIT_BAD_DISPOSITION) };
    }

    // The blocked mask must be inherited with SIGUSR2 still blocked.
    let mut mask: SigSet = 0;
    // SAFETY: `mask` points to a valid `SigSet`; a null `set` requests only the current mask.
    if unsafe { pm::__kcall_sigprocmask(SIG_SETMASK, ptr::null(), &raw mut mask) }.is_err() {
        // SAFETY: as above.
        unsafe { bindings::_exit::_exit(CHILD_FAIL) };
    }
    if mask & (1u64 << (SIGUSR2 - 1)) == 0 {
        // SAFETY: as above.
        unsafe { bindings::_exit::_exit(INHERIT_BAD_MASK) };
    }

    // The pending set must start empty: pending signals are not inherited across fork.
    let mut pending: SigSet = 0;
    // SAFETY: `pending` points to a valid `SigSet`.
    if unsafe { pm::__kcall_sigpending(&raw mut pending) }.is_err() {
        // SAFETY: as above.
        unsafe { bindings::_exit::_exit(CHILD_FAIL) };
    }
    if pending != 0 {
        // SAFETY: as above.
        unsafe { bindings::_exit::_exit(INHERIT_BAD_PENDING) };
    }

    // SAFETY: as above.
    unsafe { bindings::_exit::_exit(INHERIT_OK) };
}

/// Verifies that `fork()` honors POSIX signal-state inheritance: the child inherits the parent's
/// signal dispositions and the calling thread's blocked mask, while its pending set starts empty.
/// The parent installs a `SIGUSR1` handler, blocks `SIGUSR2`, forks, and confirms the child observes
/// all three properties through its exit status.
fn test_fork_inherits_signal_state() -> Result<(), Error> {
    install_sigusr1_handler(0)?;

    // Block SIGUSR2 in the parent so the child must inherit it as blocked.
    let usr2_bit: SigSet = 1u64 << (SIGUSR2 - 1);
    let mut saved_mask: SigSet = 0;
    // SAFETY: `usr2_bit` and `saved_mask` point to valid `SigSet` values.
    unsafe { pm::__kcall_sigprocmask(SIG_BLOCK, &raw const usr2_bit, &raw mut saved_mask) }?;

    let ret: pid_t = bindings::fork::fork();
    if ret == 0 {
        run_fork_inherit_child();
    }
    assert!(ret > 0, "fork() failed in parent (ret={})", ret);
    let child: ProcessIdentifier = ProcessIdentifier::from(ret);

    let mut status: c_int = 0;
    // SAFETY: `status` points to a valid `c_int`.
    let reaped: pid_t = unsafe { bindings::waitpid::waitpid(i32::from(child), &raw mut status, 0) };
    assert!(
        reaped == i32::from(child),
        "waitpid() must reap the fork-inheritance child (ret={}, child={})",
        reaped,
        i32::from(child)
    );
    assert!(wifexited(status), "child must surface as a normal exit (status={:#x})", status);
    assert!(
        wexitstatus(status) == INHERIT_OK,
        "forked child must inherit the parent's signal state (exit={}, expected={})",
        wexitstatus(status),
        INHERIT_OK
    );

    // Restore the parent's signal state so later tests are unaffected.
    // SAFETY: `saved_mask` points to a valid `SigSet`; the old-mask output is not requested.
    unsafe { pm::__kcall_sigprocmask(SIG_SETMASK, &raw const saved_mask, ptr::null_mut()) }?;
    let restore: SigAction = SigAction {
        sa_handler: ::sys::pm::SIG_DFL,
        sa_mask: 0,
        sa_flags: 0,
        sa_sigaction: 0,
    };
    // SAFETY: `restore` is a valid, properly aligned `SigAction`; the old-action pointer is null.
    unsafe { pm::__kcall_sigaction(as_signum(SIGUSR1)?, &raw const restore, ptr::null_mut()) }?;

    Ok(())
}

//==================================================================================================
// Child-Status Signals (SIGCHLD)
//==================================================================================================

/// Counts how many times the `SIGCHLD` handler ran, so the test can confirm that the
/// process-manager daemon posted `SIGCHLD` to the parent on a child's termination.
static SIGCHLD_COUNT: AtomicUsize = AtomicUsize::new(0);

/// Handler installed for `SIGCHLD`; records each delivery so the test can confirm the parent was
/// notified of its child's termination.
extern "C" fn sigchld_handler(_signum: c_int) {
    SIGCHLD_COUNT.fetch_add(1, Ordering::SeqCst);
}

/// Returns the address of [`sigchld_handler`] for the `sa_handler` slot.
#[allow(clippy::as_conversions)]
fn sigchld_handler_addr() -> usize {
    sigchld_handler as *const () as usize
}

/// Forks a child that exits immediately with status zero. Returns the child's PID in the parent;
/// the child never returns from this function.
fn spawn_exiting_child() -> Result<ProcessIdentifier, Error> {
    let ret: pid_t = bindings::fork::fork();
    if ret == 0 {
        // SAFETY: the freshly forked child holds no resources requiring cleanup.
        unsafe { bindings::_exit::_exit(0) };
    }
    assert!(ret > 0, "fork() failed in parent (ret={})", ret);
    Ok(ProcessIdentifier::from(ret))
}

/// Verifies that the process-manager daemon posts `SIGCHLD` to the parent when a child terminates,
/// and that this notification integrates cleanly with `waitpid()`: the parent installs a `SIGCHLD`
/// handler, forks a child that exits, reaps the child, and observes the handler having run.
///
/// `SIGCHLD` is blocked across the reap so the notification remains pending and can be observed
/// deterministically after the synchronous `waitpid()` completes. This mirrors the POSIX-idiomatic
/// pattern for combining a `SIGCHLD` handler with a direct wait: collect the child status first,
/// then unblock the pending notification and run the handler.
fn test_sigchld_delivered_on_child_exit() -> Result<(), Error> {
    SIGCHLD_COUNT.store(0, Ordering::SeqCst);

    // Install a catching disposition for SIGCHLD. Its default action is to ignore, so a handler is
    // required to observe the notification at all.
    let act: SigAction = SigAction {
        sa_handler: sigchld_handler_addr(),
        sa_mask: 0,
        sa_flags: 0,
        sa_sigaction: 0,
    };
    // SAFETY: `act` is a valid, properly aligned `SigAction`; the old-action pointer is null.
    unsafe { pm::__kcall_sigaction(as_signum(SIGCHLD)?, &raw const act, ptr::null_mut()) }?;

    // Block SIGCHLD across the reap so the daemon-relayed wait is not interrupted by the very
    // notification it triggers; the signal stays pending and is observed deterministically below.
    let bit: SigSet = 1u64 << (SIGCHLD - 1);
    let mut old: SigSet = 0;
    // SAFETY: `bit` and `old` point to valid `SigSet` values.
    unsafe { pm::__kcall_sigprocmask(SIG_BLOCK, &raw const bit, &raw mut old) }?;

    let child: ProcessIdentifier = spawn_exiting_child()?;

    // Reap the child with a blocking wait. SIGCHLD is blocked, so the wait completes cleanly with
    // the child collected rather than being interrupted by the notification its exit generates.
    let mut status: c_int = 0;
    // SAFETY: `status` points to a valid `c_int`.
    let reaped: pid_t = unsafe { bindings::waitpid::waitpid(i32::from(child), &raw mut status, 0) };
    assert!(
        reaped == i32::from(child),
        "waitpid() must reap the exiting child (ret={}, errno={})",
        reaped,
        read_errno()
    );
    assert!(wifexited(status), "exited child must surface as a normal exit (status={:#x})", status);
    assert!(
        wexitstatus(status) == 0,
        "exited child must report exit status zero (got={})",
        wexitstatus(status)
    );

    // The daemon must have posted SIGCHLD to the parent on the child's termination; with the signal
    // blocked, the notification is pending rather than delivered.
    let mut pending: SigSet = 0;
    // SAFETY: `pending` points to a valid `SigSet`.
    unsafe { pm::__kcall_sigpending(&raw mut pending) }?;
    assert!(
        pending & bit != 0,
        "SIGCHLD must be pending on the parent after its child's termination (pending={:#x})",
        pending
    );

    // Unblocking delivers the pending notification at this call's return-to-user boundary, running
    // the handler.
    // SAFETY: `old` points to a valid `SigSet`; the old-mask output is not requested.
    unsafe { pm::__kcall_sigprocmask(SIG_SETMASK, &raw const old, ptr::null_mut()) }?;
    assert!(
        SIGCHLD_COUNT.load(Ordering::SeqCst) >= 1,
        "unblocking a pending SIGCHLD must deliver it to the parent"
    );

    // Restore the default disposition so later code in this process is unaffected.
    let restore: SigAction = SigAction {
        sa_handler: ::sys::pm::SIG_DFL,
        sa_mask: 0,
        sa_flags: 0,
        sa_sigaction: 0,
    };
    // SAFETY: `restore` is a valid, properly aligned `SigAction`; the old-action pointer is null.
    unsafe { pm::__kcall_sigaction(as_signum(SIGCHLD)?, &raw const restore, ptr::null_mut()) }?;

    Ok(())
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Runs every `kill()` test.
pub fn run() -> Result<(), Error> {
    test_kill_sleeping_process()?;
    test_receive_pending_default(SIGUSR1)?;
    test_receive_pending_default(SIGQUIT)?;
    test_kill_running_process()?;
    test_kill_interrupted_process()?;
    test_sigkill_terminates_sleeping_process()?;
    test_kill_zero_signal_only_probes()?;
    test_kill_empty_process_group()?;
    test_kill_rejects_unknown_pid()?;
    test_kill_rejects_invalid_signal()?;
    test_caught_signal_runs_handler()?;
    test_siginfo_signal_runs_three_arg_handler()?;
    test_eintr_interrupts_recv()?;
    test_eintr_interrupts_sleep()?;
    test_eintr_interrupts_usleep()?;
    test_sa_restart_does_not_restart_sleep()?;
    test_interrupted_sleep_reports_bad_remaining_address()?;
    test_sigsuspend_returns_after_handler()?;
    test_sigsuspend_delivers_pending_unblocked_signal()?;
    test_sigpending_reports_blocked_pending()?;
    test_pending_default_actions()?;
    test_caught_signal_preempts_compute_loop()?;
    test_caught_signal_preempts_compute_loop_at_page_boundary()?;
    test_sigstop_stops_and_sigcont_resumes()?;
    test_sigstop_is_uncatchable()?;
    test_caught_sigcont_continues_and_runs_handler()?;
    test_fork_inherits_signal_state()?;
    test_sigchld_delivered_on_child_exit()?;
    Ok(())
}
