// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Tests that a tagged push that a pending caught signal interrupts is withdrawn.
//!
//! A `write()` to vfsd blocks catchable signals from sending its request until the kernel registers
//! the tagged push of its payload, and the kernel restores the previous mask only then. A caught
//! signal that is already pending at that point must fail the push with `Interrupted`, and the
//! kernel must withdraw it: vfsd's later pull of the payload, with the same tag, must then time out
//! without transferring anything, rather than consume data from a writer that gave up.

//==================================================================================================
// Imports
//==================================================================================================

use ::core::{
    sync::atomic::{
        AtomicBool,
        Ordering,
    },
    time::Duration,
};
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    ipc::RequestIdentifier,
    kcall::{
        ipc,
        pm,
        sched,
    },
    pm::{
        ProcessIdentifier,
        SigAction,
        SigSet,
        ThreadIdentifier,
        SIGUSR1,
    },
};

//==================================================================================================
// Constants
//==================================================================================================

/// Ordering used for all atomic operations.
const ORDER: Ordering = Ordering::SeqCst;

/// Correlation tag shared by the interrupted push and the pull that follows it.
const TAG: RequestIdentifier = RequestIdentifier::from_raw(41);

/// Payload of the interrupted push.
const PAYLOAD: [u8; 8] = [0x5A; 8];

/// Byte that fills the buffer of the puller, which no transfer may overwrite.
const SENTINEL: u8 = 0xC3;

/// Time that the puller waits for the push, as vfsd does for the payload of a pipe write.
const PULL_TIMEOUT: Duration = Duration::from_millis(100);

/// Bound on the push. A push that the pending signal does not interrupt waits until it expires,
/// which fails the test instead of hanging it.
const PUSH_TIMEOUT: Duration = Duration::from_secs(5);

/// Number of times the puller yields after the go-ahead, so that the pusher is asleep in `join`
/// when the puller pulls: a push left registered would then match, because its owner sleeps.
const SETTLE_YIELDS: usize = 8;

/// Exit status of a puller whose pull timed out without writing its buffer.
const PULL_TIMED_OUT: usize = 0;

/// Exit status of a puller whose pull transferred data, wrote its buffer, or failed otherwise.
const PULL_FAILED: usize = 1;

//==================================================================================================
// Global Variables
//==================================================================================================

/// Whether the handler of the pending signal ran.
static HANDLED: AtomicBool = AtomicBool::new(false);

/// Set by the pusher once its push returned, to let the puller pull.
static PULL_GO: AtomicBool = AtomicBool::new(false);

//==================================================================================================
// Functions
//==================================================================================================

/// Records the delivery of the pending signal.
extern "C" fn handler(_signum: i32) {
    HANDLED.store(true, ORDER);
}

/// Pulls, with the tag of the interrupted push, from the pusher whose thread identifier is `arg`.
extern "C" fn puller(arg: usize) -> usize {
    while !PULL_GO.load(ORDER) {
        if sched::__kcall_sched_yield().is_err() {
            return PULL_FAILED;
        }
    }
    for _ in 0..SETTLE_YIELDS {
        if sched::__kcall_sched_yield().is_err() {
            return PULL_FAILED;
        }
    }

    let pusher: Result<ThreadIdentifier, Error> = u32::try_from(arg)
        .map_err(|_| Error::new(ErrorCode::InvalidArgument, "invalid pusher tid"))
        .and_then(ThreadIdentifier::try_from);
    let (Ok(pid), Ok(tid)): (Result<ProcessIdentifier, Error>, Result<ThreadIdentifier, Error>) =
        (pm::getpid(), pusher)
    else {
        ::syslog::error!("push_interrupt: failed to identify the pusher");
        return PULL_FAILED;
    };

    let mut buffer: [u8; PAYLOAD.len()] = [SENTINEL; PAYLOAD.len()];
    match ipc::__kcall_pull_tagged_timed(pid, tid, &mut buffer, TAG, Some(PULL_TIMEOUT)) {
        Err(error)
            if error.code == ErrorCode::OperationTimedOut
                && buffer == [SENTINEL; PAYLOAD.len()] =>
        {
            PULL_TIMED_OUT
        },
        outcome => {
            ::syslog::error!(
                "push_interrupt: the pull must time out empty (outcome={outcome:?}, \
                 buffer={buffer:?})"
            );
            PULL_FAILED
        },
    }
}

/// Pushes with a caught signal pending, then lets a puller thread pull with the same tag while
/// the pusher sleeps in `join`.
///
/// Returns the outcome of the push and the exit status of the puller.
fn interrupt_push(unblocked: SigSet) -> Result<(Result<(), Error>, usize), Error> {
    let pid: ProcessIdentifier = pm::getpid()?;
    let tid: ThreadIdentifier = pm::__kcall_gettid()?;
    let mut push: Result<(), Error> = Ok(());
    let status: usize =
        crate::signal_epoch::with_worker(puller, u32::try_from(tid)? as usize, |puller_tid| {
            // The puller waits for the go-ahead, so it registers no pull that the push could match.
            push = pm::__kcall_kill_thread(tid, SIGUSR1 as i32).and_then(|()| {
                ipc::__kcall_push_tagged_restoring_signals_timed(
                    pid,
                    puller_tid,
                    &PAYLOAD,
                    TAG,
                    unblocked,
                    PUSH_TIMEOUT,
                )
            });
            PULL_GO.store(true, ORDER);
            Ok(())
        })?;
    Ok((push, status))
}

/// Runs the interrupted tagged push test.
pub fn run() -> Result<(), Error> {
    ::syslog::info!("push_interrupt: starting");
    HANDLED.store(false, ORDER);
    PULL_GO.store(false, ORDER);

    let action: SigAction = SigAction {
        sa_handler: handler as *const () as usize,
        ..SigAction::default()
    };
    let mut previous_action: SigAction = SigAction::default();
    // SAFETY: both action buffers are valid for the duration of the kernel call.
    unsafe { pm::__kcall_sigaction(SIGUSR1 as i32, &action, &mut previous_action)? };
    let blocked: SigSet = !0;
    let mut previous_mask: SigSet = 0;
    pm::__kcall_sigcheckpoint(Some(&blocked), Some(&mut previous_mask))?;

    // The puller inherits the blocked mask, and the signal targets the pusher alone.
    let unblocked: SigSet = previous_mask & !(1u64 << (SIGUSR1 - 1));
    let outcome: Result<(Result<(), Error>, usize), Error> = interrupt_push(unblocked);

    pm::__kcall_sigcheckpoint(Some(&previous_mask), None)?;
    // SAFETY: the saved action remains valid and no output buffer is requested.
    unsafe { pm::__kcall_sigaction(SIGUSR1 as i32, &previous_action, core::ptr::null_mut())? };

    let (push, status): (Result<(), Error>, usize) = outcome?;
    match push {
        Err(error) if error.code == ErrorCode::Interrupted => {},
        other => {
            ::syslog::error!("push_interrupt: the push must fail with EINTR (got {other:?})");
            return Err(Error::new(ErrorCode::OperationNotPermitted, "push was not interrupted"));
        },
    }
    if !HANDLED.load(ORDER) {
        ::syslog::error!("push_interrupt: the pending signal was not delivered");
        return Err(Error::new(ErrorCode::OperationNotPermitted, "signal was not delivered"));
    }
    if status != PULL_TIMED_OUT {
        return Err(Error::new(ErrorCode::OperationNotPermitted, "interrupted push was pulled"));
    }

    ::syslog::info!("push_interrupt: passed");
    Ok(())
}
