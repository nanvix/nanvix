// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    event::{
        EventManager,
        PendingDelivery,
    },
    pm::{
        self,
        InterruptReason,
        ProcessManager,
        SleepError,
    },
};
use ::sys::{
    error::Error,
    ipc::{
        Message,
        RecvArgs,
    },
    pm::{
        ProcessIdentifier,
        SigSet,
        ThreadIdentifier,
    },
};

//==================================================================================================
// Enumerations
//==================================================================================================

///
/// # Description
///
/// Outcome of a guarded receive (see [`recv_guarded`]).
///
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuardedReceive {
    /// A message was received.
    Received,
    /// The guard word is nonzero, so the call returned without waiting.
    Guarded,
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Receives an inter-process message by waiting on the event manager and handing the selected
/// message to `copy_to_user`. The selection is committed only if that copy succeeds, so a failed
/// copy leaves the message pending for a later receive.
///
/// # Parameters
///
/// - `tid`: Thread identifier of the calling thread.
/// - `pid`: Process identifier of the calling process.
/// - `copy_to_user`: Operation that copies the selected message out of the kernel.
///
/// # Returns
///
/// Upon successful completion, empty is returned. On failure, a sleep error is returned instead.
///
/// # Safety
///
/// The calling thread must not be the kernel thread and must not hold a reference to the process
/// manager. The `copy_to_user` operation must not commit the selection nor mutate delivery state.
///
pub(crate) unsafe fn recv_with<F>(
    tid: ThreadIdentifier,
    pid: ProcessIdentifier,
    copy_to_user: F,
) -> Result<(), SleepError>
where
    F: FnOnce(&Message) -> Result<(), Error>,
{
    recv_with_signal_mask(tid, pid, None, copy_to_user)
}

/// Receives and commits a copied delivery under the selected signal-mask policy.
///
/// # Safety
///
/// The requirements of [`recv_with`] apply.
unsafe fn recv_with_signal_mask(
    tid: ThreadIdentifier,
    pid: ProcessIdentifier,
    signal_mask: Option<SigSet>,
    copy_to_user: impl FnOnce(&Message) -> Result<(), Error>,
) -> Result<(), SleepError> {
    let delivery: PendingDelivery = EventManager::wait(tid, pid, signal_mask)?;
    copy_to_user(delivery.message()).map_err(SleepError::Generic)?;
    EventManager::commit(delivery);
    Ok(())
}

///
/// # Description
///
/// Receives an inter-process message by waiting on the event manager and copying the result to
/// user space.
///
/// # Parameters
///
/// - `tid`: Thread identifier of the calling thread.
/// - `pid`: Process identifier of the calling process.
/// - `msg`: User-space address where the received message will be stored.
///
/// # Returns
///
/// Upon successful completion, empty is returned. On failure, a sleep error is returned instead.
///
/// # Safety
///
/// The calling thread must not be the kernel thread and must not hold a reference to the process
/// manager. The `msg` pointer must be a valid user-space address within the calling process.
///
pub unsafe fn recv(
    tid: ThreadIdentifier,
    pid: ProcessIdentifier,
    msg: usize,
) -> Result<(), SleepError> {
    trace!("pid={:?}", pid);

    recv_with(tid, pid, |message| {
        pm::copy_to_user(ProcessManager::get_mut(), pid, msg as *mut Message, message)
    })
}

///
/// # Description
///
/// Restores the calling thread's signal mask and receives a message without a user-space gap.
/// A newly unblocked pending signal can interrupt the event wait instead of being consumed before
/// the thread starts waiting. Pending signals are checked again before every sleep if a competing
/// receiver consumes the message that woke this thread.
///
/// # Parameters
///
/// - `tid`: Calling thread.
/// - `pid`: Calling process.
/// - `msg`: User-space destination for the message.
/// - `mask`: Signal mask to restore before waiting.
///
/// # Returns
///
/// Empty on success, or a sleep error.
///
/// # Safety
///
/// The requirements of [`recv`] apply. No process-manager reference may be held across this call.
///
pub unsafe fn recv_restoring_signals(
    tid: ThreadIdentifier,
    pid: ProcessIdentifier,
    msg: usize,
    mask: SigSet,
) -> Result<(), SleepError> {
    match ProcessManager::get_mut().restore_wait_signal_mask(pid, tid, mask) {
        Ok(false) => recv_with_signal_mask(tid, pid, Some(mask), |message| {
            pm::copy_to_user(ProcessManager::get_mut(), pid, msg as *mut Message, message)
        }),
        Ok(true) => Err(SleepError::Interrupted(InterruptReason::Signaled)),
        Err(error) => {
            error!("recv_restoring_signals(): failed to restore mask (error={error:?})");
            Err(SleepError::Generic(error))
        },
    }
}

///
/// # Description
///
/// Copies the descriptor of a guarded receive from user space.
///
/// # Parameters
///
/// - `pid`: Calling process.
/// - `args_ptr`: User-space pointer to the [`RecvArgs`] descriptor.
///
/// # Returns
///
/// The descriptor, or an error if it does not lie in the mapped memory of the caller.
///
/// # Safety
///
/// The calling thread must not be the kernel thread and must not hold a reference to the process
/// manager.
///
pub unsafe fn read_recv_args(pid: ProcessIdentifier, args_ptr: u32) -> Result<RecvArgs, Error> {
    let mut args: RecvArgs = RecvArgs::zeroed();
    pm::copy_from_user(ProcessManager::get_mut(), pid, &mut args, args_ptr as *const RecvArgs)?;
    Ok(args)
}

///
/// # Description
///
/// Receives a message, as [`recv`] does, unless the guard word that the arguments name is nonzero,
/// and restores the signal mask that they name before waiting, if any, as
/// [`recv_restoring_signals`] does. A client thread points the guard at the number of responses that
/// it set aside for the request that it waits for. A signal handler can set a response aside after
/// the thread checked, before the thread waits or while it waits, so the call reads the guard before
/// it waits, and so does the restart of a call that a caught signal interrupted. Only the calling
/// thread changes its guard word, from user space, so the word cannot change while the call waits:
/// a handler that sets it interrupts the wait first.
///
/// # Parameters
///
/// - `tid`: Calling thread.
/// - `pid`: Calling process.
/// - `args`: Descriptor of the receive, which [`read_recv_args`] copied from user space.
///
/// # Returns
///
/// [`GuardedReceive::Received`] once a message was copied to user space, or
/// [`GuardedReceive::Guarded`] if the guard word is nonzero, in which case the call neither waits nor
/// restores the signal mask. On failure, a sleep error is returned instead.
///
/// # Safety
///
/// The requirements of [`recv`] apply. No process-manager reference may be held across this call.
///
pub unsafe fn recv_guarded(
    tid: ThreadIdentifier,
    pid: ProcessIdentifier,
    args: &RecvArgs,
) -> Result<GuardedReceive, SleepError> {
    let mask: Option<SigSet> = args
        .signal_mask_restore
        .mask()
        .map_err(SleepError::Generic)?;

    if args.guard != 0 {
        let mut guard: u32 = 0;
        pm::copy_from_user(ProcessManager::get_mut(), pid, &mut guard, args.guard as *const u32)
            .map_err(SleepError::Generic)?;
        if guard != 0 {
            trace!("guard is set (pid={pid:?}, tid={tid:?}, guard={guard})");
            return Ok(GuardedReceive::Guarded);
        }
    }

    let msg: usize = args.message as usize;
    match mask {
        Some(mask) => recv_restoring_signals(tid, pid, msg, mask),
        None => recv(tid, pid, msg),
    }?;
    Ok(GuardedReceive::Received)
}
