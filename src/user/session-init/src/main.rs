// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! # Session Init
//!
//! Resident exec supervisor of a session image. It runs as the init process of the guest, and runs
//! one program at a time on behalf of the host, over the session-control protocol (see
//! `::syscall::session`). It exits on `SHUTDOWN`, which powers the guest off through procd, or if
//! it cannot reclaim what a program left behind. Its programs run with its privileges, and could
//! signal it, so a session runs trusted programs only.
//!
//! It runs two threads, as a thread that waits for the response to a request drops the other
//! messages that it receives:
//!
//! - The receiver thread only receives messages. It reports `READY`, so the host sends its commands
//!   to it, reassembles `EXEC` requests, reports `BUSY`, and hands the rest to the main thread. It
//!   takes an `EXEC` only if it names a greater operation identifier than the last one it took. A
//!   request that it refuses, with `BUSY` or as one that breaks the protocol, takes none: the host
//!   retries it under the same identifier, as the same request, and the host sends its messages in
//!   order, so a `CANCEL` that the host sent before the retry never reaches the program of the
//!   retry.
//! - The main thread forks a child that runs the program in a process group of its own, reports
//!   `STARTED`, waits for the child, and signals it on `CANCEL`. Once the child exits, it kills
//!   what is left of the group, whose orphans procd gives to the supervisor, reaps every child that
//!   exited, and reports `EXITED`, or `FAILED` if the child could not replace its image.
//!
//! The main thread blocks the signals that wake it, `SIGCHLD` and [`WAKE_SIGNAL`], and waits for
//! them with `sigsuspend()`, so that none is lost while it looks for work. Both threads report the
//! events that end a request, or refuse one, while they hold the state of the session, so that the
//! host gets them in the order in which the state changed.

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
    string::String,
    vec::Vec,
};
use ::core::ptr;
use ::proc::{
    WaitOutcome,
    WaitTarget,
};
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    ipc::Message,
    kcall::{
        ipc,
        pm,
    },
    pm::{
        ProcessIdentifier,
        SIG_BLOCK,
        SIG_SETMASK,
        SigAction,
        SigSet,
        ThreadCreateArgs,
        ThreadIdentifier,
    },
    sync::{
        OwnerLock,
        stack_token,
    },
};
use ::sysapi::{
    ffi::c_int,
    limits::SIGQUEUE_MAX,
    signal::{
        SIG_MAX,
        SIGCANCEL,
        SIGCHLD,
        SIGCONT,
        SIGKILL,
        SIGRTMIN,
        SIGUSR1,
    },
    sys_wait::WNOHANG,
};
use ::syscall::{
    SystemCallMessage,
    SystemCallMessageKind,
    session::{
        SessionCommand,
        SessionEvent,
        SessionExecAssembler,
        SessionExecError,
        SessionExecRequest,
        SessionOperationId,
    },
    unistd::{
        bindings,
        close,
        read,
        write,
    },
};

/// Signal with which the receiver thread wakes the main thread once it hands it work.
const WAKE_SIGNAL: c_int = SIGUSR1;

/// Exit status of a child that could not start its program.
const START_FAILED_STATUS: c_int = 127;

/// Exit status of a child that could not start its program, nor write the error that stopped it to
/// its startup pipe, which no program is expected to exit with.
const START_UNREPORTED_STATUS: c_int = c_int::MAX;

/// Status that `EXITED` reports for a program that a signal terminated, without the signal number.
const SIGNAL_EXIT_STATUS_BASE: i32 = 128;

/// Interval at which the main thread checks that a process group that it killed is gone.
const RECLAIM_INTERVAL: ::core::time::Duration = ::core::time::Duration::from_millis(1);

/// Number of times that the main thread kills a process group before it gives up on it.
const RECLAIM_ATTEMPTS: usize = 1000;

/// Number of children that the main thread reaps in a pass at most, so that orphans that keep
/// exiting do not hold back the commands of the host.
const MAX_REAPS: usize = 64;

/// Number of signals of `CANCEL`s that may wait for the main thread, which they never fill: a
/// standard signal waits once at most, and past [`SIGQUEUE_MAX`] requests of realtime signals, a
/// request of one waits only if no request of its signal does (see [`hand_over()`]).
const MAX_QUEUED_SIGNALS: usize = SIGQUEUE_MAX + ::sys::pm::SIG_MAX;

/// Arguments and environment of a program that `execv()` takes, and the ends of its startup pipe.
type Prepared<'a> = (Vec<&'a str>, Vec<&'a str>, [c_int; 2]);

/// State of the session, which the receiver thread and the main thread share.
struct Session {
    /// Request whose program runs, from its `EXEC` to its `EXITED` or `FAILED`.
    running: Option<SessionOperationId>,
    /// Last request that the supervisor took: a request must name a greater operation identifier,
    /// so that a late `CANCEL` of an earlier request never reaches the program of a later one.
    last: Option<SessionOperationId>,
    /// Request that the main thread did not start yet.
    pending: Option<SessionExecRequest>,
    /// Signals that `CANCEL`s ask the main thread to send to the program that runs, in the order in
    /// which they wait (see [`hand_over()`]), and their number, with no allocation.
    cancel: ([c_int; MAX_QUEUED_SIGNALS], usize),
    /// Whether the host asked the supervisor to shut down.
    shutdown: bool,
}

/// State of the session.
static SESSION: OwnerLock<Session> = OwnerLock::new(Session {
    running: None,
    last: None,
    pending: None,
    cancel: ([0; MAX_QUEUED_SIGNALS], 0),
    shutdown: false,
});

//==================================================================================================
// Main Thread
//==================================================================================================

#[unsafe(no_mangle)]
pub fn main() -> Result<(), Error> {
    let (handler, entry): (extern "C" fn(c_int), extern "C" fn(usize) -> usize) =
        (on_wake, receive_commands);
    #[allow(clippy::as_conversions)]
    let (handler, entry): (usize, usize) = (handler as usize, entry as usize);
    // Block the signals that wake the main thread before the receiver thread inherits the mask, so
    // that only the main thread takes them, once it waits for them.
    for signum in [SIGCHLD, WAKE_SIGNAL] {
        let action: SigAction = SigAction {
            sa_handler: handler,
            ..SigAction::default()
        };
        // SAFETY: `action` is a valid signal action, and the old-action pointer is null.
        unsafe { pm::__kcall_sigaction(signum, &raw const action, ptr::null_mut()) }?;
    }
    let wake: SigSet = (1 << (SIGCHLD - 1)) | (1 << (WAKE_SIGNAL - 1));
    let mut unblocked: SigSet = 0;
    // SAFETY: both pointers point to valid signal sets.
    unsafe { pm::__kcall_sigprocmask(SIG_BLOCK, &raw const wake, &raw mut unblocked) }?;

    // The receiver thread runs as long as the process, so its stack is never released.
    let stack: ::core::mem::ManuallyDrop<::syscall::safe::mem::stack::Stack> =
        ::core::mem::ManuallyDrop::new(::syscall::safe::mem::stack::Stack::new(
            ::config::memory_layout::USER_THREAD_STACK_SIZE,
        )?);
    let main_thread: usize = usize::try_from(i32::from(pm::__kcall_gettid()?))
        .map_err(|_| Error::new(ErrorCode::InvalidArgument, "invalid thread identifier"))?;
    pm::__kcall_create_thread(&mut ThreadCreateArgs {
        user_fn: ThreadCreateArgs::NULL_USER_FN,
        user_fn_arg0: entry,
        user_fn_arg1: main_thread,
        user_stack_base: stack.base(),
        user_stack_size: stack.size(),
        user_tda: None,
    })?;

    loop {
        let (request, shutdown): (Option<SessionExecRequest>, bool) = {
            let mut session = SESSION.lock(stack_token());
            (session.pending.take(), session.shutdown)
        };
        let result: Result<(), Error> = match request {
            Some(request) => run(request, unblocked),
            None if shutdown => return Ok(()),
            // Orphans that left the group of their program may exit at any time.
            None => match reap_children(None) {
                Ok((_, true)) => Ok(()),
                result => result.and_then(|_| wait_for_signal(unblocked)),
            },
        };
        result.inspect_err(|error| ::syslog::error!("main(): stopping (error={error:?})"))?;
    }
}

/// Runs the program of `request`, reports its outcome, and gets ready for the next request. The
/// request goes once the child is forked, as the child has a copy of its own.
fn run(request: SessionExecRequest, unblocked: SigSet) -> Result<(), Error> {
    let op: SessionOperationId = request.op();
    let started: Result<(ProcessIdentifier, [c_int; 2]), Error> = start(&request, unblocked)?;
    drop(request);
    let outcome: SessionEvent = match started {
        Ok((child, [read_end, write_end])) => {
            // Group the child before `STARTED`; `supervise()` releases it unless killed first.
            ::proc::setpgid(child, child)?;
            let pid: i32 = i32::from(child);
            report(SessionEvent::Started { op, pid });
            close(write_end)?;
            let (status, signal): (i32, Option<c_int>) = supervise(child, unblocked)?;
            reclaim(child)?;
            match start_failure(read_end)? {
                Some(errno) => SessionEvent::Failed { op, errno },
                None if status == START_UNREPORTED_STATUS => {
                    let errno: i32 = ErrorCode::IoErr.get();
                    SessionEvent::Failed { op, errno }
                },
                None => {
                    let status: i32 = exit_status(status, signal);
                    SessionEvent::Exited { op, status }
                },
            }
        },
        Err(error) => {
            let errno: i32 = error.code.get();
            SessionEvent::Failed { op, errno }
        },
    };
    // Take requests again as the outcome is reported, so that the next request is never BUSY, and a
    // repeated request is refused only after the outcome of the one that it repeats.
    let mut session = SESSION.lock(stack_token());
    (session.running, session.cancel.1) = (None, 0);
    report(outcome);
    Ok(())
}

/// Forks a child that runs the program of `request` in a process group of its own once `SIGCHLD`
/// releases it (a `CANCEL` cannot be lost to it), and returns it with the ends of a pipe, to which
/// the child writes the error that stops it before it replaces its image, if one does, or the error
/// that kept it from forking the child. Fails only if it cannot close the pipe after a failed fork,
/// as the pipe would then leak with each start that fails.
fn start(
    request: &SessionExecRequest,
    unblocked: SigSet,
) -> Result<Result<(ProcessIdentifier, [c_int; 2]), Error>, Error> {
    let flags: c_int = ::sysapi::fcntl::file_creation_flags::O_CLOEXEC
        | ::sysapi::fcntl::file_status_flags::O_NONBLOCK;
    let prepared: Result<Prepared<'_>, Error> = slices(request.argv())
        .and_then(|argv| Ok((argv, slices(request.envp())?, ::syscall::unistd::pipe2(flags)?)));
    let (argv, envp, [read_end, write_end]): Prepared<'_> = match prepared {
        Ok(prepared) => prepared,
        Err(error) => return Ok(Err(error)),
    };
    let forked: Result<i32, ErrorCode> = ::syscall::unistd::fork::do_fork();
    if forked == Ok(0) {
        let released: Result<(), Error> = wait_for_signal(!(1 << (SIGCHLD - 1)));
        let error: Error = match released.and_then(|()| prepare_child(unblocked)) {
            Ok(()) => ::syscall::unistd::do_execv(request.path(), &argv, &envp),
            Err(error) => error,
        };
        let errno: [u8; 4] = error.code.get().to_ne_bytes();
        let status: c_int = match write(write_end, &errno).map(usize::try_from) {
            Ok(Ok(count)) if count == errno.len() => START_FAILED_STATUS,
            _ => START_UNREPORTED_STATUS,
        };
        // SAFETY: the child holds no resource that needs cleanup.
        unsafe { bindings::_exit::_exit(status) };
    }
    match forked {
        Ok(pid) => Ok(Ok((ProcessIdentifier::from(pid), [read_end, write_end]))),
        Err(code) => close(read_end)
            .and(close(write_end))
            .map(|()| Err(Error::new(code, "failed to fork"))),
    }
}

/// Returns the slices of `strings` in an array that it allocates fallibly, so that a request that
/// leaves no room for it fails to start with `ENOMEM`, instead of stopping the supervisor.
fn slices(strings: &[String]) -> Result<Vec<&str>, Error> {
    let mut slices: Vec<&str> = Vec::new();
    slices
        .try_reserve_exact(strings.len())
        .map_err(|_| Error::new(ErrorCode::OutOfMemory, "cannot allocate the arguments"))?;
    slices.extend(strings.iter().map(String::as_str));
    Ok(slices)
}

/// Gives the signals that wake the main thread their default actions in the calling child, and
/// restores the signal mask that the supervisor had before it blocked them, so that the signals of
/// the host act on the child as on its program.
fn prepare_child(unblocked: SigSet) -> Result<(), Error> {
    let action: SigAction = SigAction::default();
    for signum in [SIGCHLD, WAKE_SIGNAL] {
        // SAFETY: `action` is a valid signal action, and the old-action pointer is null.
        unsafe { pm::__kcall_sigaction(signum, &raw const action, ptr::null_mut()) }?;
    }
    // SAFETY: `unblocked` is a valid signal set, and the old-set pointer is null.
    unsafe { pm::__kcall_sigprocmask(SIG_SETMASK, &raw const unblocked, ptr::null_mut()) }
}

/// Returns the error that a reaped child wrote to the pipe of `read_end`, if it could not replace
/// its image, and closes the pipe. procd tells vfsd that a process exited before it reports it
/// reaped, and vfsd serves requests in order, so the read finds the end of the pipe or the error,
/// once vfsd released what every reaped process held. Fails otherwise: a writer outlived the reap.
fn start_failure(read_end: c_int) -> Result<Option<i32>, Error> {
    let mut errno: [u8; 4] = [0; 4];
    let count: Result<::sysapi::sys_types::c_size_t, Error> = read(read_end, &mut errno);
    close(read_end)?;
    match usize::try_from(count?) {
        Ok(0) => Ok(None),
        Ok(count) if count == errno.len() => Ok(Some(i32::from_ne_bytes(errno))),
        _ => Err(Error::new(ErrorCode::IoErr, "short read of the startup pipe")),
    }
}

/// Lets `child` run its program, before any signal, unless a `SIGKILL` came first, the only signal
/// that it then gets, and waits for it to exit, sending it the signals that the host asks for, but
/// only `SIGKILL` once a `SIGKILL` reached it, which each later `CANCEL(SIGKILL)` repeats, as does
/// each pass after `SHUTDOWN`: a stop that another process sends a killed process before it ran
/// again keeps it from finishing its exit, until a `SIGKILL` or a `SIGCONT` reaches it. Returns the
/// status of `child` with the last signal that may have ended it.
fn supervise(child: ProcessIdentifier, unblocked: SigSet) -> Result<(i32, Option<c_int>), Error> {
    let (mut delivered, mut held): (Option<c_int>, bool) = (None, true);
    loop {
        // Orphans that the program leaves behind may exit before it, and no signal follows its end.
        let (status, more): (Option<i32>, bool) = reap_children(Some(child))?;
        if let Some(status) = status {
            return Ok((status, delivered));
        }
        let ((signals, count), kill): (([c_int; MAX_QUEUED_SIGNALS], usize), Option<c_int>) = {
            let mut session = SESSION.lock(stack_token());
            let queue: ([c_int; MAX_QUEUED_SIGNALS], usize) = session.cancel;
            session.cancel.1 = 0;
            (queue, session.shutdown.then_some(SIGKILL))
        };
        // A `CANCEL` that the receiver takes after this check reaches the program once it started.
        if held && delivered.is_none() && kill.is_none() && !signals[..count].contains(&SIGKILL) {
            match ::proc::kill(child, SIGCHLD) {
                // The child exited before its release, and the next pass reaps it.
                Err(error) if error.code == ErrorCode::NoSuchProcess => {},
                result => result?,
            }
            held = false;
        }
        for signum in signals[..count].iter().copied().chain(kill) {
            if signum != SIGKILL && (held || delivered == Some(SIGKILL)) {
                continue;
            } else if let Err(error) = signal_program(child, signum) {
                ::syslog::warn!("supervise(): failed to signal (signum={signum}, error={error:?})");
                // A child that a `SIGKILL` cannot reach, unless it is gone, could run forever.
                if signum == SIGKILL
                    && delivered != Some(SIGKILL)
                    && error.code != ErrorCode::NoSuchProcess
                {
                    return Err(error);
                }
            } else if terminates(signum) {
                delivered = Some(signum);
            }
        }
        // Children that exited beyond the reaps of this pass need no signal to be reaped.
        if !more {
            wait_for_signal(unblocked)?;
        }
    }
}

/// Sends `signum` to the process group of `child`, and to `child` itself if it left the group, as
/// the group then misses it, but only while `child` lives: once it ended, what is left of its group
/// belongs to `reclaim()`, and a signal to it would change the status of the program. `SIGKILL`
/// goes to `child` first, which it stops wherever it is, and then to the group, and succeeds only
/// if it reached `child`. The check and the signals are requests to procd, which has no signal of a
/// group that reports whether it reached its leader: `child` may exit, or change its group, between
/// them, and the signal then reaches only what is left of its group, which `reclaim()` kills right
/// after an exit, while the status that `EXITED` reports may name it.
fn signal_program(child: ProcessIdentifier, signum: c_int) -> Result<(), Error> {
    ::proc::kill(child, 0)?;
    let group: ProcessIdentifier = ProcessIdentifier::from(-i32::from(child));
    if signum == SIGKILL {
        let sent: Result<(), Error> = ::proc::kill(child, signum);
        let _ = ::proc::kill(group, signum);
        return sent;
    }
    let left: bool = ::proc::getpgid(child).is_ok_and(|pgid| pgid != child);
    match ::proc::kill(group, signum) {
        Err(error) if error.code == ErrorCode::NoSuchProcess => ::proc::kill(child, signum),
        _ if left => ::proc::kill(child, signum),
        sent => sent,
    }
}

/// Returns the status that `EXITED` reports for a program that exited with `status` after `signal`:
/// 128 + its number if it exited with `EINTR`, which `waitpid()` reports for a signal death, and the
/// low 8 bits of `status` otherwise, which are all that `waitpid()` of the C library reports to the
/// parent of a program, and all that the host reports for the program of a VM.
fn exit_status(status: i32, signal: Option<c_int>) -> i32 {
    match signal {
        Some(signal) if status == ErrorCode::Interrupted.get() => SIGNAL_EXIT_STATUS_BASE + signal,
        _ => status & 0xff,
    }
}

/// Returns whether the default action of `signum` terminates a process, so it may explain `EINTR`.
fn terminates(signum: c_int) -> bool {
    use ::sysapi::signal::*;
    !matches!(signum, SIGCHLD | SIGURG | SIGWINCH | SIGCONT | SIGSTOP | SIGTSTP | SIGTTIN | SIGTTOU)
}

/// Returns whether `signum` stops a process by default, which a later `SIGCONT` cancels.
fn stops(signum: c_int) -> bool {
    use ::sysapi::signal::*;
    matches!(signum, SIGSTOP | SIGTSTP | SIGTTIN | SIGTTOU)
}

/// Kills what is left of the process group of `child`, and once no member of it lives (procd counts
/// no zombie as a member), reaps the children of the supervisor that exited, which hold the members
/// that procd gave it as orphans, until none is ready; the main loop reaps those that exit later. A
/// member whose parent left the group, which the supervisor leaves alone, is that parent's to reap.
/// Fails if the group does not exit, as it could then overlap the next program, or if children
/// keep exiting past [`RECLAIM_ATTEMPTS`] passes of reaps.
fn reclaim(child: ProcessIdentifier) -> Result<(), Error> {
    let group: ProcessIdentifier = ProcessIdentifier::from(-i32::from(child));
    for attempt in 0..=RECLAIM_ATTEMPTS {
        // Each attempt after the first reaps what the previous one killed before it looks again.
        if attempt > 0 {
            let _ = pm::__kcall_sleep(RECLAIM_INTERVAL, None);
            reap_children(None)?;
        }
        // The last attempt only checks whether the reaps emptied the group.
        let signum: c_int = if attempt < RECLAIM_ATTEMPTS {
            SIGKILL
        } else {
            0
        };
        match ::proc::kill(group, signum) {
            Err(e) if e.code == ErrorCode::NoSuchProcess => {
                for _ in 0..RECLAIM_ATTEMPTS {
                    if !reap_children(None)?.1 {
                        return Ok(());
                    }
                }
                return Err(Error::new(ErrorCode::OperationTimedOut, "children keep exiting"));
            },
            // procd cannot signal the members that the kernel terminated until it sees them exit.
            Err(e) if e.code != ErrorCode::OperationNotPermitted => return Err(e),
            _ => {},
        }
    }
    Err(Error::new(ErrorCode::OperationTimedOut, "process group does not exit"))
}

/// Reaps the children of the supervisor that exited, [`MAX_REAPS`] at most, and returns the status
/// of `child`, as soon as it reaps it, and whether more children may have exited.
fn reap_children(child: Option<ProcessIdentifier>) -> Result<(Option<i32>, bool), Error> {
    for _ in 0..MAX_REAPS {
        match ::proc::wait(WaitTarget::Any, WNOHANG) {
            Ok(WaitOutcome::Reaped {
                child: reaped,
                status,
            }) if Some(reaped) == child => return Ok((Some(status), true)),
            Ok(WaitOutcome::Reaped { .. }) => {},
            Ok(WaitOutcome::NoneReady) => return Ok((None, false)),
            Err(error) if error.code == ErrorCode::NoChildProcess => return Ok((None, false)),
            Err(error) => return Err(error),
        }
    }
    Ok((None, true))
}

/// Waits until a signal that wakes the main thread arrives, unless one is pending.
fn wait_for_signal(unblocked: SigSet) -> Result<(), Error> {
    // SAFETY: `unblocked` is a valid signal set. The call fails with `EINTR` once a handler ran.
    match unsafe { pm::__kcall_sigsuspend(&raw const unblocked) } {
        Err(error) if error.code != ErrorCode::Interrupted => Err(error),
        _ => Ok(()),
    }
}

/// Handler of the signals that wake the main thread, which only end its wait.
extern "C" fn on_wake(_signum: c_int) {}

//==================================================================================================
// Receiver Thread
//==================================================================================================

/// Entry point of the receiver thread, which takes the commands of the host for the main thread.
extern "C" fn receive_commands(main_thread: usize) -> usize {
    let main_thread: ThreadIdentifier =
        ThreadIdentifier::from(i32::try_from(main_thread).unwrap_or_default());
    report(SessionEvent::Ready);
    let mut assembler: SessionExecAssembler = SessionExecAssembler::default();
    loop {
        // The kernel stamps the sender of each message, and only the host sends messages as it.
        let message: Result<SystemCallMessage, Error> = ipc::__kcall_recv().and_then(|message| {
            let source: ProcessIdentifier = { message.source }.pid;
            match (source, message.message_type) {
                (ProcessIdentifier::KERNEL, ::sys::ipc::MessageType::Ikc) => {
                    SystemCallMessage::try_from_bytes(message.payload)
                },
                _ => Err(Error::new(ErrorCode::PermissionDenied, "message is not of the host")),
            }
        });
        match message {
            Ok(message) if message.kind() == SystemCallMessageKind::SessionExecRequestPart => {
                match assembler.push(&message) {
                    Ok(Some(request)) => submit(request, main_thread),
                    Ok(None) => {},
                    Err(error) => reject(error),
                }
            },
            Ok(message) => match SessionCommand::decode(&message) {
                Ok(Some(command)) => hand_over(command, main_thread),
                result => ::syslog::warn!("receive_commands(): dropping a message ({result:?})"),
            },
            Err(error) => ::syslog::warn!("receive_commands(): dropping a message ({error:?})"),
        }
    }
}

/// Hands an `EXEC` request to the main thread, unless [`refusal()`] refuses it.
fn submit(request: SessionExecRequest, main_thread: ThreadIdentifier) {
    let op: SessionOperationId = request.op();
    {
        let mut session = SESSION.lock(stack_token());
        if let Some(event) = refusal(&session, op) {
            report(event);
            return;
        }
        (session.running, session.pending, session.last) = (Some(op), Some(request), Some(op));
    }
    wake(main_thread);
}

/// Returns the event that refuses `EXEC` request `op`, if any: `BUSY` if a program runs or the
/// supervisor shuts down, or `FAILED(EINVAL)` if `op` is not greater than the last request taken.
fn refusal(session: &Session, op: SessionOperationId) -> Option<SessionEvent> {
    if session.running.is_some() || session.shutdown {
        Some(SessionEvent::Busy { op })
    } else if session.last.is_some_and(|last| op <= last) {
        let errno: i32 = ErrorCode::InvalidArgument.get();
        Some(SessionEvent::Failed { op, errno })
    } else {
        None
    }
}

/// Reports an `EXEC` request that breaks the protocol, if its parts named it, as [`refusal()`]
/// refuses it, so that no `FAILED` names a program that runs, or with the error that it broke the
/// protocol with.
fn reject(error: SessionExecError) {
    ::syslog::warn!("reject(): invalid exec request (op={:?}, error={:?})", error.op, error.code);
    if let Some(op) = error.op {
        let session = SESSION.lock(stack_token());
        let errno: i32 = error.code.get();
        report(refusal(&session, op).unwrap_or(SessionEvent::Failed { op, errno }));
    }
}

/// Hands a command to the main thread, unless it cancels a request that does not run, comes after
/// `SHUTDOWN`, or names an invalid signal or `SIGCANCEL`, which the C library of the program
/// reserves. A `CANCEL` sends any other signal, even one that stops or continues the program. The
/// queue holds the signals as the kernel holds those pending in a process (`post_info()` and
/// `apply_job_control()`): a standard signal that waits merges with a new request of it, while each
/// request of a realtime signal waits, until [`SIGQUEUE_MAX`] requests of realtime signals wait,
/// the most that the kernel queues for a process: it then posts the signal of a relayed `kill()`
/// without information, which merges with a pending instance of it. A `SIGCONT` discards the stops
/// that wait, while a stop keeps the `SIGCONT` that waits, whose effect the kernel applies before
/// the stop. The signals reach the program in the order in which they wait, and the queue, which
/// holds each standard signal once, and one more request of each realtime signal at most past
/// [`SIGQUEUE_MAX`] of them, never fills: the receiver never stops taking the messages of the host,
/// which would stall the input of the whole guest.
fn hand_over(command: SessionCommand, main_thread: ThreadIdentifier) {
    let merged: Option<c_int> = {
        let mut session = SESSION.lock(stack_token());
        match command {
            SessionCommand::Cancel { op, signal } => {
                let signum: Option<c_int> = c_int::try_from(signal).ok().filter(|signum| {
                    session.running == Some(op)
                        && !session.shutdown
                        && (1..=SIG_MAX).contains(signum)
                        && *signum != SIGCANCEL
                });
                let Some(signum) = signum else {
                    drop(session);
                    ::syslog::warn!("hand_over(): ignoring a CANCEL (op={op}, signal={signal})");
                    return;
                };
                let (queue, count): &mut ([c_int; MAX_QUEUED_SIGNALS], usize) = &mut session.cancel;
                let cancels = |queued: c_int| signum == SIGCONT && stops(queued);
                let mut kept: usize = 0;
                for index in 0..*count {
                    if !cancels(queue[index]) {
                        (queue[kept], kept) = (queue[index], kept + 1);
                    }
                }
                *count = kept;
                let realtime: usize = queue[..*count]
                    .iter()
                    .filter(|queued| **queued >= SIGRTMIN)
                    .count();
                let merges: bool = queue[..*count].contains(&signum)
                    && (signum < SIGRTMIN || realtime >= SIGQUEUE_MAX);
                if !merges && let Some(slot) = queue.get_mut(*count) {
                    (*slot, *count) = (signum, *count + 1);
                }
                (merges && signum >= SIGRTMIN).then_some(signum)
            },
            SessionCommand::Shutdown => {
                session.shutdown = true;
                None
            },
        }
    };
    if let Some(signum) = merged {
        ::syslog::warn!("hand_over(): merging a CANCEL past SIGQUEUE_MAX (signal={signum})");
    }
    wake(main_thread);
}

/// Wakes the main thread, which then takes the work that the receiver thread handed it.
fn wake(main_thread: ThreadIdentifier) {
    if let Err(error) = pm::__kcall_kill_thread(main_thread, WAKE_SIGNAL) {
        ::syslog::error!("wake(): failed to wake the main thread (error={error:?})");
    }
}

/// Reports an event to the host.
fn report(event: SessionEvent) {
    let message: Message = event.into_message();
    if let Err(error) = ipc::__kcall_send(&message) {
        ::syslog::error!("report(): failed to report an event (event={event:?}, error={error:?})");
    }
}
