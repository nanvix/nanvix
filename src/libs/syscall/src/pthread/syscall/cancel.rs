// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//!
//! # Thread Cancellation
//!
//! `pthread_cancel()` sets the flag of the pending cancellation request in the thread data area of
//! its target, and sends the target the signal that the library reserves for cancellation
//! ([`SIGCANCEL`]) if the target has cancellation enabled. The target acts upon the request at the
//! next cancellation point that it reaches with cancellation enabled: on entry, or when the signal
//! ends its wait there with `EINTR`. A target with the asynchronous cancellation type acts upon the
//! request at once, in the handler of the signal, which keeps the signal blocked meanwhile: the
//! threads that it creates then do not inherit it blocked. Acting upon the request runs the cleanup
//! handlers and the destructors of the thread-specific data of the target, which then exits with
//! `PTHREAD_CANCELED`.
//!
//! The handler is installed without `SA_RESTART`, so that the signal ends the wait of a cancellation
//! point. The functions that POSIX forbids to fail with `EINTR`, such as `pthread_mutex_lock()`, wait
//! again once the signal is handled.
//!
//! A cancellation point checks for a request on entry, and again when a signal ended its wait with
//! `EINTR`, or when its timeout expired (see [`testcancel_if_interrupted()`]): the signal of a
//! request that comes once a timed wait expired, while the wait reacquires its lock, is handled as
//! the call finishes, which then reports the timeout. The signal of a request that comes between
//! the check on entry and the start of the wait is handled before the wait starts, so it does not
//! end the wait: the thread acts upon that request only once the wait ended for another reason, at
//! its next cancellation point.
//!

//==================================================================================================
// Imports
//==================================================================================================

use ::core::sync::atomic::{
    AtomicBool,
    AtomicU32,
    Ordering,
};
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    kcall::{
        arch,
        pm::{
            __kcall_kill_thread,
            __kcall_sigaction,
            __kcall_sigprocmask,
        },
    },
    pm::{
        SigAction,
        SigSet,
        SIG_UNBLOCK,
    },
};
use ::sysalloc::tda::{
    TDA_CANCEL_NOT_PENDING,
    TDA_CANCEL_PENDING_OFFSET,
    TDA_CANCEL_STATE_OFFSET,
    TDA_CANCEL_TYPE_OFFSET,
};
use ::sysapi::{
    ffi::c_int,
    pthread::{
        PTHREAD_CANCELED,
        PTHREAD_CANCEL_ASYNCHRONOUS,
        PTHREAD_CANCEL_DEFERRED,
        PTHREAD_CANCEL_DISABLE,
        PTHREAD_CANCEL_ENABLE,
    },
    signal::SIGCANCEL,
    sys_types::{
        pthread_cond_t,
        pthread_t,
    },
};

//==================================================================================================
// Constants
//==================================================================================================

/// Value of the flag of the pending cancellation request when a request is pending.
const PENDING: u32 = 1;

/// Value of the cancellation state of a thread that has cancellation enabled.
const ENABLED: u32 = PTHREAD_CANCEL_ENABLE as u32;

/// Value of the cancellation state of a thread that has cancellation disabled.
const DISABLED: u32 = PTHREAD_CANCEL_DISABLE as u32;

/// Value of the cancellation type of a thread that has the asynchronous cancellation type.
const ASYNCHRONOUS: u32 = PTHREAD_CANCEL_ASYNCHRONOUS as u32;

/// Value of the cancellation type of a thread that has the deferred cancellation type.
const DEFERRED: u32 = PTHREAD_CANCEL_DEFERRED as u32;

/// Signal set that holds [`SIGCANCEL`] alone.
pub(super) const SIGCANCEL_SET: SigSet = 1 << (SIGCANCEL - 1);

//==================================================================================================
// Global Variables
//==================================================================================================

/// Whether the calling process made a cancellation request. Until it does, cancellation points
/// make no kernel call to check the request of the calling thread.
static REQUESTED: AtomicBool = AtomicBool::new(false);

/// Whether the handler of [`SIGCANCEL`] is installed in the calling process.
static HANDLER_INSTALLED: AtomicBool = AtomicBool::new(false);

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Requests the cancellation of a thread (see the documentation of this module).
///
/// # Parameters
///
/// - `thread`: Identifier of the thread.
///
/// # Return Value
///
/// On success, empty is returned. On failure, an error is returned instead. A thread that has the
/// asynchronous type and cancellation enabled acts upon a request for itself at once.
///
/// # Errors
///
/// - [`ErrorCode::NoSuchProcess`]: No thread with the identifier `thread` exists.
/// - [`ErrorCode::InvalidSysCall`]: The calling thread, which `thread` identifies, has no thread
///   data area.
/// - Any error of the kernel calls that install the handler of [`SIGCANCEL`] and send it.
///
pub fn pthread_cancel(thread: pthread_t) -> Result<(), Error> {
    REQUESTED.store(true, Ordering::SeqCst);

    // The calling thread needs no signal: it acts upon the request at its next cancellation point,
    // or at once.
    if super::try_pthread_self()? == thread {
        if !super::has_thread_data_area() {
            let reason: &str = "thread data area is not configured";
            ::syslog::warn!("pthread_cancel(): {reason} (thread={thread:?})");
            return Err(Error::new(ErrorCode::InvalidSysCall, reason));
        }
        // SAFETY: the calling thread has a thread data area.
        unsafe { arch::write_tda_u32(TDA_CANCEL_PENDING_OFFSET as u32, PENDING) };
        act_if_asynchronous();
        return Ok(());
    }

    // The handler is installed before the first signal is sent, which would otherwise terminate the
    // process.
    install_handler()?;
    if let Some(tid) = super::threads::request_cancel(thread)? {
        match __kcall_kill_thread(tid, SIGCANCEL) {
            // The thread terminated meanwhile, which settled its outcome.
            Err(error) if error.code == ErrorCode::NoSuchProcess => {},
            result => result?,
        }
    }
    Ok(())
}

///
/// # Description
///
/// Records a cancellation request in the thread data area of another thread.
///
/// # Parameters
///
/// - `tda`: Thread data area of the thread.
///
/// # Return Value
///
/// `true` if the thread has cancellation enabled, in which case [`SIGCANCEL`] must interrupt it, or
/// `false` otherwise.
///
/// # Safety
///
/// `tda` must point to the thread data area of a thread that does not release it meanwhile.
///
pub(super) unsafe fn request(tda: *mut u8) -> bool {
    // SAFETY: the caller guarantees that `tda` points to a valid thread data area, whose slots are
    // aligned on four bytes.
    let (pending, state): (&AtomicU32, &AtomicU32) = unsafe {
        (
            AtomicU32::from_ptr(tda.add(TDA_CANCEL_PENDING_OFFSET).cast::<u32>()),
            AtomicU32::from_ptr(tda.add(TDA_CANCEL_STATE_OFFSET).cast::<u32>()),
        )
    };
    pending.store(PENDING, Ordering::SeqCst);
    state.load(Ordering::SeqCst) == ENABLED
}

///
/// # Description
///
/// Acts upon the cancellation request that is pending for the calling thread, if the thread has
/// cancellation enabled. This is the check of a cancellation point.
///
pub fn testcancel() {
    if must_act() {
        act();
    }
}

///
/// # Description
///
/// Tells whether a cancellation request is pending for the calling thread, which has cancellation
/// enabled, so that a cancellation point acts upon it.
///
/// # Return Value
///
/// `true` if a cancellation point acts upon a request, or `false` otherwise.
///
pub(crate) fn must_act() -> bool {
    if !REQUESTED.load(Ordering::SeqCst) || !super::has_thread_data_area() {
        return false;
    }
    // SAFETY: the calling thread has a thread data area.
    let (pending, state): (u32, u32) = unsafe {
        (
            arch::read_tda_u32(TDA_CANCEL_PENDING_OFFSET as u32),
            arch::read_tda_u32(TDA_CANCEL_STATE_OFFSET as u32),
        )
    };
    pending == PENDING && state == ENABLED
}

///
/// # Description
///
/// Checks the result of a cancellation point. If a signal interrupted the call, the signal may be
/// the one that carries a cancellation request, which the calling thread then acts upon. So may a
/// signal that came once the timeout of the call expired, which the call then reports.
///
/// # Parameters
///
/// - `result`: Result of the call.
///
/// # Return Value
///
/// `result`, unless the calling thread acts upon a cancellation request.
///
pub fn testcancel_if_interrupted<T>(result: Result<T, Error>) -> Result<T, Error> {
    if result.as_ref().is_err_and(ended_by_signal) {
        testcancel();
    }
    result
}

///
/// # Description
///
/// Tells whether a signal may have ended a wait that failed with `error`: one that interrupted it,
/// or one that came once its timeout expired.
///
fn ended_by_signal(error: &Error) -> bool {
    matches!(error.code, ErrorCode::Interrupted | ErrorCode::OperationTimedOut)
}

///
/// # Description
///
/// Checks the result of a wait on the condition variable `cond`, as [`testcancel_if_interrupted()`]
/// does, but signals `cond` before the calling thread acts upon a cancellation request: a signal of
/// `cond` may have ended the wait before the signal of the request interrupted the reacquisition of
/// the mutex, and a canceled waiter must not consume a signal that another waiter could get. If the
/// wait consumed none, another waiter at worst wakes up spuriously.
///
/// # Parameters
///
/// - `result`: Result of the wait.
/// - `cond`: Condition variable of the wait.
///
/// # Return Value
///
/// `result`, unless the calling thread acts upon a cancellation request.
///
pub fn testcancel_after_cond_wait(
    result: Result<(), Error>,
    cond: &pthread_cond_t,
) -> Result<(), Error> {
    if result.as_ref().is_err_and(ended_by_signal) && must_act() {
        if let Err(_error) = super::pthread_cond_signal(cond) {
            ::syslog::warn!("testcancel_after_cond_wait(): failed to signal ({_error:?})");
        }
        act();
    }
    result
}

///
/// # Description
///
/// Acts upon the cancellation request that is pending for the calling thread, if the thread has
/// cancellation enabled with the asynchronous type, which allows it to act at any time.
///
pub fn act_if_asynchronous() {
    if !REQUESTED.load(Ordering::SeqCst) || !super::has_thread_data_area() {
        return;
    }
    // SAFETY: the calling thread has a thread data area.
    let (pending, state, type_): (u32, u32, u32) = unsafe {
        (
            arch::read_tda_u32(TDA_CANCEL_PENDING_OFFSET as u32),
            arch::read_tda_u32(TDA_CANCEL_STATE_OFFSET as u32),
            arch::read_tda_u32(TDA_CANCEL_TYPE_OFFSET as u32),
        )
    };
    if pending == PENDING && state == ENABLED && type_ == ASYNCHRONOUS {
        act();
    }
}

///
/// # Description
///
/// Acts upon the cancellation request of the calling thread, which has a thread data area: the
/// thread runs its cleanup handlers and the destructors of its thread-specific data, and exits with
/// `PTHREAD_CANCELED`, which `pthread_join()` reports.
///
fn act() -> ! {
    // SAFETY: the calling thread has a thread data area.
    unsafe { arch::write_tda_u32(TDA_CANCEL_PENDING_OFFSET as u32, TDA_CANCEL_NOT_PENDING) };
    match super::pthread_exit(PTHREAD_CANCELED) {
        Ok(never) => never,
        Err(error) => panic!("act(): failed to exit the calling thread ({error:?})"),
    }
}

///
/// # Description
///
/// Disables cancellation for the calling thread. A thread that exits does so, so that the cleanup
/// handlers and the destructors that it runs on the way out do not act upon a cancellation request,
/// as in glibc, and so does the helper thread of timers outside of the functions that it calls.
///
pub(crate) fn disable() {
    if super::has_thread_data_area() {
        // SAFETY: the calling thread has a thread data area.
        unsafe { arch::write_tda_u32(TDA_CANCEL_STATE_OFFSET as u32, DISABLED) };
    }
}

///
/// # Description
///
/// Gives the calling thread the cancellation state of a new thread: cancellation enabled, the
/// deferred type, no pending request, and [`SIGCANCEL`] unblocked. The helper thread of timers
/// calls this function before each function that it calls, which runs as if it were the start
/// routine of a new thread, so that it does not inherit the state of the previous one.
///
pub(crate) fn reset() {
    if super::has_thread_data_area() {
        // The thread enables cancellation last, so that it acts upon no request made before.
        // SAFETY: the calling thread has a thread data area.
        unsafe {
            arch::write_tda_u32(TDA_CANCEL_PENDING_OFFSET as u32, TDA_CANCEL_NOT_PENDING);
            arch::write_tda_u32(TDA_CANCEL_TYPE_OFFSET as u32, DEFERRED);
            arch::write_tda_u32(TDA_CANCEL_STATE_OFFSET as u32, ENABLED);
        }
    }
    // SAFETY: `SIGCANCEL_SET` is a valid signal set, and no previous mask is requested.
    if let Err(_error) =
        unsafe { __kcall_sigprocmask(SIG_UNBLOCK, &SIGCANCEL_SET, ::core::ptr::null_mut()) }
    {
        ::syslog::warn!("reset(): failed to unblock the cancellation signal ({_error:?})");
    }
}

///
/// # Description
///
/// Drops, in a child that `fork()` created, the cancellation request that is pending for its
/// thread: the request targeted the thread of the parent that forked.
///
pub(super) fn forget_request() {
    if super::has_thread_data_area() {
        // SAFETY: the calling thread has a thread data area.
        unsafe { arch::write_tda_u32(TDA_CANCEL_PENDING_OFFSET as u32, TDA_CANCEL_NOT_PENDING) };
    }
}

///
/// # Description
///
/// Installs the handler of [`SIGCANCEL`] in the calling process, unless it is installed already.
///
/// # Return Value
///
/// On success, empty is returned. On failure, an error is returned instead.
///
fn install_handler() -> Result<(), Error> {
    if HANDLER_INSTALLED.load(Ordering::Acquire) {
        return Ok(());
    }
    let action: SigAction = SigAction {
        sa_handler: handle_signal as *const () as usize,
        ..SigAction::default()
    };
    // SAFETY: `action` is a valid action, and the previous action is not requested.
    if let Err(error) = unsafe { __kcall_sigaction(SIGCANCEL, &action, ::core::ptr::null_mut()) } {
        ::syslog::warn!("install_handler(): failed to install handler ({error:?})");
        return Err(error);
    }
    HANDLER_INSTALLED.store(true, Ordering::Release);
    Ok(())
}

///
/// # Description
///
/// Handles [`SIGCANCEL`]. A thread with the asynchronous cancellation type acts upon its request at
/// once. The handler of another thread returns, and the cancellation point that the signal
/// interrupted, if any, acts upon the request. A signal that no request sent is ignored.
///
/// # Parameters
///
/// - `_signum`: Number of the signal.
///
extern "C" fn handle_signal(_signum: c_int) {
    act_if_asynchronous();
}
