// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::pm::{
    self,
    clock,
    process::state::signal::{
        DefaultAction,
        UNBLOCKABLE,
    },
    InterruptReason,
    ProcessManager,
    SleepError,
};
use ::core::{
    mem::size_of,
    time::Duration,
};
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    mm::VirtualAddress,
    pm::{
        ProcessIdentifier,
        SigInfo,
        SigSet,
        ThreadIdentifier,
    },
    time::{
        SystemTime,
        NANOSECONDS_PER_SECOND,
    },
};

//==================================================================================================
// Constants
//==================================================================================================

/// Seconds and nanoseconds of the timeout of the kernel call that, together, stand for no timeout.
const NO_TIMEOUT: u32 = u32::MAX;

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Kernel call handler for `sigtimedwait()`, which takes a pending signal of a set for the calling
/// thread, or waits until one is generated or a timeout expires (see
/// [`ProcessManager::take_awaited_signal`]).
///
/// A caught signal that the thread does not block ends the wait for good, even with `SA_RESTART`,
/// as on Linux, and even if the thread only runs again once the timeout expired. Another signal
/// that becomes deliverable, such as one that a timer generates, takes its default action first, as
/// in `sigsuspend()`: a fatal one ends the process, and a stop one stops it until it is continued.
///
/// # Parameters
///
/// - `pid`: Identifier of the calling process.
/// - `tid`: Identifier of the calling thread.
/// - `arg0`: User-space address of the [`SigSet`] of the signals to take. `SIGKILL` and `SIGSTOP`
///   are left out of it.
/// - `arg1`: User-space address that receives the [`SigInfo`] of the signal taken, or zero.
/// - `arg2`: Seconds of the longest time to wait, relative to the call.
/// - `arg3`: Nanoseconds of the longest time to wait. Along with all-ones seconds, all-ones
///   nanoseconds stand for no timeout. A zero timeout takes a pending signal without waiting.
///
/// # Returns
///
/// The number of the signal taken. On failure, a sleep error is returned instead:
/// [`InterruptReason::TimedOut`] if no signal of the set was generated before the timeout expired,
/// [`InterruptReason::Signaled`] if a caught signal interrupted the wait,
/// [`InterruptReason::Killed`] if a signal ends the process, which the caller must then terminate,
/// or a generic error, such as [`ErrorCode::InvalidArgument`] for a null set or invalid timeout.
///
/// # Safety
///
/// This function is unsafe because it may block the calling thread. It is safe to call it if and
/// only if the calling thread is not the kernel thread, holds no resources, and holds no reference
/// to the process manager.
///
pub unsafe fn sigtimedwait(
    pid: ProcessIdentifier,
    tid: ThreadIdentifier,
    arg0: u32,
    arg1: u32,
    arg2: u32,
    arg3: u32,
) -> Result<u32, SleepError> {
    let set: SigSet = {
        // SAFETY: the process manager is initialized and access is synchronized.
        let pm: &mut ProcessManager = unsafe { ProcessManager::get_mut() };
        read_set(pm, pid, arg0).map_err(SleepError::Generic)?
    };
    let deadline: Option<SystemTime> = deadline(arg2, arg3).map_err(SleepError::Generic)?;
    let destination: usize = arg1 as usize;
    // Whether a signal ended the last sleep of the thread.
    let mut signaled: bool = false;
    loop {
        let default: Option<DefaultAction> = {
            // SAFETY: the process manager is initialized and access is synchronized.
            let pm: &mut ProcessManager = unsafe { ProcessManager::get_mut() };
            // Prepare the destination before a signal is taken, so that an invalid address cannot
            // lose it, and the copy writes neither a read-only page nor a shared copy-on-write one.
            if destination != 0 {
                pm.prepare_user_region_for_write(
                    pid,
                    VirtualAddress::new(destination),
                    size_of::<SigInfo>(),
                )
                .map_err(SleepError::Generic)?;
            }
            if let Some(info) = pm
                .take_awaited_signal(pid, tid, set)
                .map_err(SleepError::Generic)?
            {
                if destination != 0 {
                    pm::copy_to_user(pm, pid, destination as *mut SigInfo, &info)
                        .map_err(SleepError::Generic)?;
                }
                return Ok(info.signo);
            }
            if pm
                .awaited_signal_timed_out(pid, tid, deadline, clock::now(), signaled)
                .map_err(SleepError::Generic)?
            {
                return Err(SleepError::Interrupted(InterruptReason::TimedOut));
            }
            // Nothing else would take the default action of a signal outside the set that became
            // deliverable, such as one that a timer generated while the thread slept.
            pm.deliver_pending_default_signal()
        };
        match default {
            // A fatal default action ends the process, as `SIGKILL` does.
            Some(DefaultAction::Terminate | DefaultAction::Core) => {
                return Err(SleepError::Interrupted(InterruptReason::Killed));
            },
            // The process stopped: the wait goes on once it is continued.
            Some(DefaultAction::Stop) => {
                // SAFETY: no borrow of the process manager is held, and the processor runs with
                // interrupts disabled in privileged mode.
                unsafe { ProcessManager::giveup() }.map_err(SleepError::Generic)?;
                continue;
            },
            Some(DefaultAction::Ignore | DefaultAction::Continue) | None => {},
        }
        {
            // SAFETY: the process manager is initialized and access is synchronized.
            let pm: &mut ProcessManager = unsafe { ProcessManager::get_mut() };
            // A caught signal that became deliverable while the thread was not sleeping interrupts
            // the wait before the thread sleeps, as no wakeup would come for it.
            match pm.has_pending_caught_signal(pid, tid) {
                Ok(false) => {},
                Ok(true) => return Err(SleepError::Interrupted(InterruptReason::Signaled)),
                Err(error) => return Err(SleepError::Generic(error)),
            }
            pm.set_awaited_signals(tid, set)
                .map_err(SleepError::Generic)?;
        }
        // Generating a signal of the set wakes the thread up to take it. A caught signal, another
        // signal that a timer generates, or the timeout interrupts the sleep instead.
        // SAFETY: no borrow of the process manager is held, the calling thread is not the kernel,
        // access to the process manager is synchronized, and the processor runs with interrupts
        // disabled in privileged mode.
        let result: Result<(), SleepError> = unsafe { ProcessManager::sleep(deadline) };
        // SAFETY: the process manager is initialized and access is synchronized.
        if let Err(error) = unsafe { ProcessManager::get_mut() }.set_awaited_signals(tid, 0) {
            error!("sigtimedwait(): failed to stop waiting (tid={tid:?}, error={error:?})");
        }
        signaled = matches!(result, Err(SleepError::Interrupted(InterruptReason::Signaled)));
        match result {
            Ok(())
            | Err(SleepError::Interrupted(InterruptReason::Signaled))
            | Err(SleepError::Interrupted(InterruptReason::TimedOut)) => {},
            Err(error) => return Err(error),
        }
    }
}

// Copies the set of the signals to take from the user space of the calling process, leaving out
// the signals that cannot be taken.
fn read_set(
    pm: &mut ProcessManager,
    pid: ProcessIdentifier,
    address: u32,
) -> Result<SigSet, Error> {
    if address == 0 {
        let reason: &str = "null signal set";
        error!("sigtimedwait(): {reason} (pid={pid:?})");
        return Err(Error::new(ErrorCode::InvalidArgument, reason));
    }
    let mut set: SigSet = 0;
    pm::copy_from_user(pm, pid, &mut set, address as usize as *const SigSet)?;
    Ok(set & !UNBLOCKABLE)
}

// Converts the timeout of the kernel call into the deadline of the wait, if any.
fn deadline(seconds: u32, nanoseconds: u32) -> Result<Option<SystemTime>, Error> {
    if seconds == NO_TIMEOUT && nanoseconds == NO_TIMEOUT {
        return Ok(None);
    }
    if nanoseconds >= NANOSECONDS_PER_SECOND {
        let reason: &str = "invalid timeout";
        error!("sigtimedwait(): {reason} (seconds={seconds}, nanoseconds={nanoseconds})");
        return Err(Error::new(ErrorCode::InvalidArgument, reason));
    }
    let timeout: Duration = Duration::new(u64::from(seconds), nanoseconds);
    match clock::now().checked_add_duration(&timeout) {
        Some(deadline) => Ok(Some(deadline)),
        None => {
            let reason: &str = "timeout is out of range";
            error!("sigtimedwait(): {reason} (seconds={seconds}, nanoseconds={nanoseconds})");
            Err(Error::new(ErrorCode::InvalidArgument, reason))
        },
    }
}
