// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Tests the guarded receive: it neither waits nor restores the signal mask while its guard word is
//! nonzero, and the kernel reads the word again when it restarts a receive that a handler installed
//! with `SA_RESTART` interrupted, so that a handler that sets the word ends the wait.

//==================================================================================================
// Imports
//==================================================================================================

use crate::signal_epoch::with_worker;
use ::core::{
    sync::atomic::{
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
        MessageReceiver,
        MessageSender,
        MessageType,
        RecvArgs,
        SignalMaskRestore,
    },
    kcall::{
        ipc,
        pm,
    },
    number::KcallNumber,
    pm::{
        ProcessIdentifier,
        SigAction,
        SigSet,
        ThreadIdentifier,
        SA_RESTART,
        SIGALRM,
        SIGUSR1,
    },
};

//==================================================================================================
// Constants
//==================================================================================================

/// Time after which the watchdog ends a test whose receive waits although its guard is set.
const WATCHDOG_SECONDS: u32 = 5;

/// Time after which the interrupter signals the receive of the main thread.
const INTERRUPT_DELAY: Duration = Duration::from_millis(100);

/// Payload of the messages that the tests send.
const MARKER: u8 = 0x5a;

//==================================================================================================
// Global Variables
//==================================================================================================

/// Guard word of the guarded receives of the tests.
static GUARD: AtomicU32 = AtomicU32::new(0);

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Sets the guard word, as a signal handler that sets a response aside does.
extern "C" fn set_guard(_signum: i32) {
    GUARD.store(1, Ordering::Relaxed);
}

/// Converts `address` to the 32-bit address of a kernel-call argument.
fn address(address: usize) -> Result<u32, Error> {
    u32::try_from(address)
        .map_err(|_| Error::new(ErrorCode::BadAddress, "address exceeds the kernel-call ABI"))
}

/// Receives a message with [`GUARD`] as guard word, restoring `mask` before waiting, if given.
fn recv_guarded(mask: Option<SigSet>) -> Result<Message, Error> {
    let mut message: Message = Message::default();
    let args: RecvArgs = RecvArgs {
        message: address(&mut message as *mut Message as usize)?,
        guard: address(GUARD.as_ptr() as usize)?,
        signal_mask_restore: mask.map_or(SignalMaskRestore::none(), SignalMaskRestore::new),
    };
    let args_raw: u32 = address(&args as *const RecvArgs as usize)?;
    let result: i64 = ::sys::kcall1!(KcallNumber::RecvGuarded.into(), args_raw);
    if result == 0 {
        Ok(message)
    } else {
        Err(Error::new(ErrorCode::try_from(result)?, "failed to receive with a guard"))
    }
}

/// Sends a message with [`MARKER`] to the thread `tid` of the calling process.
fn send_marker(tid: ThreadIdentifier) -> Result<(), Error> {
    let pid: ProcessIdentifier = pm::getpid()?;
    let mut payload: [u8; Message::PAYLOAD_SIZE] = [0; Message::PAYLOAD_SIZE];
    payload[0] = MARKER;
    let message: Message = Message::new(
        MessageSender::new(pid, ThreadIdentifier::NONE),
        MessageReceiver::new(pid, tid),
        MessageType::Ipc,
        None,
        payload,
    );
    ipc::__kcall_send(&message)
}

/// Signals the main thread `main`, which waits in a guarded receive. The watchdog ends the test if
/// the receive does not return.
fn interrupt(main: ThreadIdentifier) -> Result<(), Error> {
    pm::__kcall_sleep(INTERRUPT_DELAY, None)?;
    pm::__kcall_kill_thread(main, SIGUSR1 as i32)
}

/// Entry point of the interrupter, which gets the identifier of the main thread.
extern "C" fn interrupter(main: usize) -> usize {
    match ThreadIdentifier::try_from(main).and_then(interrupt) {
        Ok(()) => 0,
        Err(error) => {
            ::syslog::error!("interrupter failed (error={error:?})");
            1
        },
    }
}

/// A set guard ends the receive at once, without restoring the signal mask.
fn test_set_guard_ends_receive() -> Result<(), Error> {
    // Leave the watchdog deliverable, in case the receive waits.
    let watchdog: SigSet = 1 << (SIGALRM - 1);
    let mut previous: SigSet = 0;
    pm::__kcall_sigcheckpoint(Some(&!watchdog), Some(&mut previous))?;
    let mut blocked: SigSet = 0;
    pm::__kcall_sigcheckpoint(None, Some(&mut blocked))?;

    GUARD.store(1, Ordering::Relaxed);
    let result: Result<Message, Error> = recv_guarded(Some(previous));
    GUARD.store(0, Ordering::Relaxed);
    let mut current: SigSet = 0;
    pm::__kcall_sigcheckpoint(Some(&previous), Some(&mut current))?;

    let error: Error = result.expect_err("a receive whose guard is set must not wait");
    assert_eq!(error.code, ErrorCode::TryAgain);
    assert_eq!(current, blocked, "a receive whose guard is set restored the signal mask");
    Ok(())
}

/// A clear guard lets the receive take a message.
fn test_clear_guard_receives() -> Result<(), Error> {
    send_marker(pm::__kcall_gettid()?)?;
    let message: Message = recv_guarded(None)?;
    assert_eq!(message.payload[0], MARKER);
    Ok(())
}

/// A handler installed with `SA_RESTART` that sets the guard of the receive that it interrupted ends
/// the receive, which the kernel restarts.
fn test_restart_checks_guard() -> Result<(), Error> {
    let action: SigAction = SigAction {
        sa_handler: set_guard as *const () as usize,
        sa_flags: SA_RESTART,
        ..SigAction::default()
    };
    let mut previous: SigAction = SigAction::default();
    // SAFETY: both action buffers are valid for the duration of the kernel call.
    unsafe { pm::__kcall_sigaction(SIGUSR1 as i32, &action, &mut previous)? };

    GUARD.store(0, Ordering::Relaxed);
    let main: usize = usize::try_from(pm::__kcall_gettid()?)?;
    let mut result: Option<Result<Message, Error>> = None;
    let status: usize = with_worker(interrupter, main, |_| {
        result = Some(recv_guarded(None));
        Ok(())
    })?;

    // SAFETY: the saved action remains valid and no output buffer is requested.
    unsafe { pm::__kcall_sigaction(SIGUSR1 as i32, &previous, ::core::ptr::null_mut())? };
    GUARD.store(0, Ordering::Relaxed);
    assert_eq!(status, 0, "the interrupter failed");
    let error: Error = result
        .ok_or_else(|| Error::new(ErrorCode::InvalidArgument, "the receive did not run"))?
        .expect_err("a restarted receive whose guard a handler set must not wait");
    assert_eq!(error.code, ErrorCode::TryAgain);
    Ok(())
}

/// Tests the guarded receive.
pub fn run() -> Result<(), Error> {
    pm::__kcall_alarm(WATCHDOG_SECONDS)?;
    test_set_guard_ends_receive()?;
    test_clear_guard_receives()?;
    test_restart_checks_guard()?;
    pm::__kcall_alarm(0)?;
    Ok(())
}
