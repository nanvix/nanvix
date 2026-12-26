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
//!   to it, reassembles `EXEC` requests, reports `BUSY`, and hands the rest to the main thread.
//! - The main thread forks a child that runs the program in a process group of its own, reports
//!   `STARTED`, waits for the child, and signals it on `CANCEL`. Once the child exits, it kills
//!   what is left of the group, whose orphans procd gives to the supervisor, reaps every child that
//!   exited, and reports `EXITED`, or `FAILED` if the child could not replace its image.
//!
//! The main thread blocks the signals that wake it, `SIGCHLD` and [`WAKE_SIGNAL`], and waits for
//! them with `sigsuspend()`, so that none is lost while it looks for work.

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
    signal::{
        SIG_MAX,
        SIGCHLD,
        SIGKILL,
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

/// Status that `EXITED` reports for a program that a signal terminated, without the signal number.
const SIGNAL_EXIT_STATUS_BASE: i32 = 128;

/// Interval at which the main thread checks that a process group that it killed is gone.
const RECLAIM_INTERVAL: ::core::time::Duration = ::core::time::Duration::from_millis(1);

/// Number of times that the main thread kills a process group before it gives up on it.
const RECLAIM_ATTEMPTS: usize = 1000;

/// Number of signals of `CANCEL`s that may wait for the main thread.
const MAX_QUEUED_SIGNALS: usize = 64;

/// State of the session, which the receiver thread and the main thread share.
struct Session {
    /// Request whose program runs, from its `EXEC` to its `EXITED` or `FAILED`.
    running: Option<SessionOperationId>,
    /// Request that the main thread did not start yet.
    pending: Option<SessionExecRequest>,
    /// Signals that `CANCEL`s ask the main thread to send to the program that runs, in order.
    cancel: Vec<c_int>,
    /// Whether the host asked the supervisor to shut down.
    shutdown: bool,
}

/// State of the session.
static SESSION: OwnerLock<Session> = OwnerLock::new(Session {
    running: None,
    pending: None,
    cancel: Vec::new(),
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
            None => reap_children(None).map(|_| wait_for_signal(unblocked)),
        };
        result.inspect_err(|error| ::syslog::error!("main(): stopping (error={error:?})"))?;
    }
}

/// Runs the program of `request`, reports its outcome, and gets ready for the next request.
fn run(request: SessionExecRequest, unblocked: SigSet) -> Result<(), Error> {
    let op: SessionOperationId = request.op();
    let outcome: SessionEvent = match start(&request, unblocked) {
        Ok((child, [read_end, write_end])) => {
            let pid: i32 = i32::from(child);
            report(SessionEvent::Started { op, pid });
            close(write_end)?;
            let status: i32 = supervise(child, unblocked)?;
            reclaim(child)?;
            match start_failure(read_end)? {
                Some(errno) => SessionEvent::Failed { op, errno },
                None => SessionEvent::Exited { op, status },
            }
        },
        Err(error) => {
            let errno: i32 = error.code.get();
            SessionEvent::Failed { op, errno }
        },
    };
    // Take requests again before the outcome is reported, so that the next request is never BUSY.
    {
        let mut session = SESSION.lock(stack_token());
        (session.running, session.cancel) = (None, Vec::new());
    }
    report(outcome);
    Ok(())
}

/// Forks a child that runs the program of `request` in a process group of its own, and returns it
/// with the ends of a pipe, to which the child writes the error that stops it before it replaces
/// its image, if one does. The pipe closes once the child replaces its image.
fn start(
    request: &SessionExecRequest,
    unblocked: SigSet,
) -> Result<(ProcessIdentifier, [c_int; 2]), Error> {
    let argv: Vec<&str> = request.argv().iter().map(String::as_str).collect();
    let envp: Vec<&str> = request.envp().iter().map(String::as_str).collect();
    let flags: c_int = ::sysapi::fcntl::file_creation_flags::O_CLOEXEC
        | ::sysapi::fcntl::file_status_flags::O_NONBLOCK;
    let [read_end, write_end]: [c_int; 2] = ::syscall::unistd::pipe2(flags)?;
    let forked: Result<i32, ErrorCode> = ::syscall::unistd::fork::do_fork();
    if forked == Ok(0) {
        let error: Error = match prepare_child(unblocked) {
            Ok(()) => ::syscall::unistd::do_execv(request.path(), &argv, &envp),
            Err(error) => error,
        };
        let _ = write(write_end, &error.code.get().to_ne_bytes());
        // SAFETY: the child holds no resource that needs cleanup.
        unsafe { bindings::_exit::_exit(START_FAILED_STATUS) };
    }
    match forked {
        Ok(pid) => Ok((ProcessIdentifier::from(pid), [read_end, write_end])),
        Err(code) => {
            let _ = close(read_end);
            let _ = close(write_end);
            Err(Error::new(code, "failed to fork"))
        },
    }
}

/// Moves the calling child to a process group of its own, gives the signals that wake the main
/// thread their default actions, and restores the signal mask that the supervisor had before it
/// blocked them, so that the signals of the host act on the child as on its program.
fn prepare_child(unblocked: SigSet) -> Result<(), Error> {
    ::proc::setpgid(ProcessIdentifier::from(0), ProcessIdentifier::from(0))?;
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

/// Waits for `child` to exit, sending it the signals that the host asks for, but none after a
/// `SIGKILL` that reached it, so that it exits, and returns the status that `EXITED` reports.
fn supervise(child: ProcessIdentifier, unblocked: SigSet) -> Result<i32, Error> {
    let mut delivered: Option<c_int> = None;
    loop {
        let signals: Vec<c_int> = {
            let mut session = SESSION.lock(stack_token());
            let shutdown: bool = session.shutdown && delivered != Some(SIGKILL);
            let mut signals: Vec<c_int> = ::core::mem::take(&mut session.cancel);
            signals.extend(shutdown.then_some(SIGKILL));
            signals
        };
        for signum in signals {
            if delivered == Some(SIGKILL) {
                break;
            } else if let Err(error) = signal_program(child, signum) {
                ::syslog::warn!("supervise(): failed to signal (signum={signum}, error={error:?})");
            } else {
                delivered = Some(signum);
            }
        }
        // Orphans that the program leaves behind may exit before it.
        if let Some(status) = reap_children(Some(child))? {
            return Ok(exit_status(status, delivered));
        }
        wait_for_signal(unblocked);
    }
}

/// Sends `signum` to the process group of `child`, and to `child` itself if the group is gone, as
/// the child may not have created it yet, or may have left it. `SIGKILL` goes to `child` first,
/// which it stops wherever it is, and then to the group, and succeeds only if it reached `child`.
fn signal_program(child: ProcessIdentifier, signum: c_int) -> Result<(), Error> {
    let group: ProcessIdentifier = ProcessIdentifier::from(-i32::from(child));
    if signum == SIGKILL {
        let sent: Result<(), Error> = ::proc::kill(child, signum);
        let _ = ::proc::kill(group, signum);
        return sent;
    }
    match ::proc::kill(group, signum) {
        Err(error) if error.code == ErrorCode::NoSuchProcess => ::proc::kill(child, signum),
        sent => sent,
    }
}

/// Returns the status that `EXITED` reports for a program that exited with `status`, once the
/// supervisor sent it `signal`: 128 + its number if it exited with `EINTR`, which `waitpid()`
/// reports for a program that a signal terminated, as shells report a signal.
fn exit_status(status: i32, signal: Option<c_int>) -> i32 {
    match signal {
        Some(signal) if status == ErrorCode::Interrupted.get() => SIGNAL_EXIT_STATUS_BASE + signal,
        _ => status & 0xff,
    }
}

/// Kills what is left of the process group of `child`, whose orphans procd gave to the supervisor,
/// and reaps every child that exited. Fails if the group does not exit, as it could then overlap
/// the next program.
fn reclaim(child: ProcessIdentifier) -> Result<(), Error> {
    let group: ProcessIdentifier = ProcessIdentifier::from(-i32::from(child));
    for _ in 0..RECLAIM_ATTEMPTS {
        reap_children(None)?;
        match ::proc::kill(group, SIGKILL) {
            Err(error) if error.code == ErrorCode::NoSuchProcess => {
                return reap_children(None).map(drop);
            },
            // procd cannot signal the members that the kernel terminated until it sees them exit.
            Err(error) if error.code != ErrorCode::OperationNotPermitted => return Err(error),
            _ => {
                let _ = pm::__kcall_sleep(RECLAIM_INTERVAL, None);
            },
        }
    }
    Err(Error::new(ErrorCode::OperationTimedOut, "process group does not exit"))
}

/// Reaps every child of the supervisor that exited, and returns the status of `child`, if reaped.
fn reap_children(child: Option<ProcessIdentifier>) -> Result<Option<i32>, Error> {
    let mut status: Option<i32> = None;
    loop {
        match ::proc::wait(WaitTarget::Any, WNOHANG) {
            Ok(WaitOutcome::Reaped {
                child: reaped,
                status: code,
            }) if Some(reaped) == child => {
                status = Some(code);
            },
            Ok(WaitOutcome::Reaped { .. }) => {},
            Ok(WaitOutcome::NoneReady) => return Ok(status),
            Err(error) if error.code == ErrorCode::NoChildProcess => return Ok(status),
            Err(error) => return Err(error),
        }
    }
}

/// Waits until a signal that wakes the main thread arrives, unless one is pending.
fn wait_for_signal(unblocked: SigSet) {
    // SAFETY: `unblocked` is a valid signal set. The call returns once a handler ran.
    let _ = unsafe { pm::__kcall_sigsuspend(&raw const unblocked) };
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

/// Hands an `EXEC` request to the main thread, or reports `BUSY` if a program runs.
fn submit(request: SessionExecRequest, main_thread: ThreadIdentifier) {
    let op: SessionOperationId = request.op();
    {
        let mut session = SESSION.lock(stack_token());
        if session.running.is_some() || session.shutdown {
            drop(session);
            report(SessionEvent::Busy { op });
            return;
        }
        (session.running, session.pending) = (Some(op), Some(request));
    }
    wake(main_thread);
}

/// Reports an `EXEC` request that breaks the protocol, if its parts named it.
fn reject(error: SessionExecError) {
    ::syslog::warn!("reject(): invalid exec request (op={:?}, error={:?})", error.op, error.code);
    if let Some(op) = error.op {
        let errno: i32 = error.code.get();
        report(SessionEvent::Failed { op, errno });
    }
}

/// Hands a command to the main thread, unless it cancels a request whose program does not run,
/// names an invalid signal, or finds the queue of signals full, which always takes one `SIGKILL`.
fn hand_over(command: SessionCommand, main_thread: ThreadIdentifier) {
    {
        let mut session = SESSION.lock(stack_token());
        match command {
            SessionCommand::Cancel { op, signal } => {
                let signum: Option<c_int> = c_int::try_from(signal).ok().filter(|signum| {
                    session.running == Some(op)
                        && (1..=SIG_MAX).contains(signum)
                        && (session.cancel.len() < MAX_QUEUED_SIGNALS
                            || (*signum == SIGKILL && !session.cancel.contains(&SIGKILL)))
                });
                let Some(signum) = signum else {
                    drop(session);
                    ::syslog::warn!("hand_over(): ignoring a CANCEL (op={op}, signal={signal})");
                    return;
                };
                session.cancel.push(signum);
            },
            SessionCommand::Shutdown => session.shutdown = true,
        }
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
