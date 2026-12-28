// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    kcall::KcallResult,
    pm::{
        self,
        process::state::signal::{
            TimerClock,
            WaitStep,
        },
        AnyBitPattern,
        InterruptReason,
        ProcessManager,
        SleepError,
    },
};
use ::core::mem::size_of;
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    mm::VirtualAddress,
    pm::{
        ProcessIdentifier,
        RawTimerSpec,
        ThreadIdentifier,
        TimerEvent,
        TimerSpec,
        TimerWaitOutcome,
        TimerWaitRequest,
        CLOCK_MONOTONIC,
        CLOCK_PROCESS_CPUTIME_ID,
        CLOCK_REALTIME,
        TIMER_ABSTIME,
    },
};

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Kernel call handler for `timer_create()`, which creates a timer for the calling process.
///
/// # Parameters
///
/// - `pid`: Identifier of the calling process.
/// - `arg0`: Clock that the timer measures: `CLOCK_REALTIME`, `CLOCK_MONOTONIC`, or
///   `CLOCK_PROCESS_CPUTIME_ID`, the CPU-time clock of the calling process.
/// - `arg1`: User-space address of the [`TimerEvent`] that describes the notification of the
///   expirations of the timer, or zero to post `SIGALRM` with the identifier of the timer as its
///   value.
///
/// # Returns
///
/// The identifier of the timer, or the error code.
///
pub fn timer_create(pid: ProcessIdentifier, arg0: u32, arg1: u32) -> KcallResult {
    // SAFETY: the process manager is initialized and access is synchronized.
    let pm: &mut ProcessManager = unsafe { ProcessManager::get_mut() };
    kcall_result("timer_create", pid, do_timer_create(pm, pid, arg0, arg1))
}

///
/// # Description
///
/// Kernel call handler for `timer_settime()`, which arms or disarms a timer of the calling
/// process.
///
/// # Parameters
///
/// - `pid`: Identifier of the calling process.
/// - `arg0`: Identifier of the timer.
/// - `arg1`: Flags. With `TIMER_ABSTIME`, the value of the new setting is a time of the clock of
///   the timer rather than an interval relative to the current time. Any other flag fails with
///   `EINVAL`.
/// - `arg2`: User-space address of the new [`RawTimerSpec`].
/// - `arg3`: User-space address that receives the previous [`RawTimerSpec`], or zero.
///
/// # Returns
///
/// A [`KcallResult`] indicating success or the error code.
///
pub fn timer_settime(
    pid: ProcessIdentifier,
    arg0: u32,
    arg1: u32,
    arg2: u32,
    arg3: u32,
) -> KcallResult {
    // SAFETY: the process manager is initialized and access is synchronized.
    let pm: &mut ProcessManager = unsafe { ProcessManager::get_mut() };
    let result: Result<(), Error> = do_timer_settime(pm, pid, arg0, arg1, arg2, arg3);
    kcall_result("timer_settime", pid, result.map(|()| 0))
}

///
/// # Description
///
/// Kernel call handler for `timer_gettime()`, which gets the time until the next expiration of a
/// timer of the calling process and its period.
///
/// # Parameters
///
/// - `pid`: Identifier of the calling process.
/// - `arg0`: Identifier of the timer.
/// - `arg1`: User-space address that receives the [`RawTimerSpec`] of the timer.
///
/// # Returns
///
/// A [`KcallResult`] indicating success or the error code.
///
pub fn timer_gettime(pid: ProcessIdentifier, arg0: u32, arg1: u32) -> KcallResult {
    // SAFETY: the process manager is initialized and access is synchronized.
    let pm: &mut ProcessManager = unsafe { ProcessManager::get_mut() };
    let result: Result<(), Error> = pm
        .with_timers(pid, |signals, now| signals.timers().get(arg0, now))
        .and_then(|setting| write_setting(pm, pid, arg1, &setting));
    kcall_result("timer_gettime", pid, result.map(|()| 0))
}

///
/// # Description
///
/// Kernel call handler for `timer_delete()`, which deletes a timer of the calling process.
///
/// # Parameters
///
/// - `pid`: Identifier of the calling process.
/// - `arg0`: Identifier of the timer.
///
/// # Returns
///
/// A [`KcallResult`] indicating success or the error code.
///
pub fn timer_delete(pid: ProcessIdentifier, arg0: u32) -> KcallResult {
    // SAFETY: the process manager is initialized and access is synchronized.
    let pm: &mut ProcessManager = unsafe { ProcessManager::get_mut() };
    let result: Result<(), Error> =
        pm.with_timers(pid, |signals, _| signals.timers_mut().delete(arg0));
    kcall_result("timer_delete", pid, result.map(|()| 0))
}

///
/// # Description
///
/// Kernel call handler for `timer_getoverrun()`, which gets the overrun count of a timer of the
/// calling process.
///
/// # Parameters
///
/// - `pid`: Identifier of the calling process.
/// - `arg0`: Identifier of the timer.
///
/// # Returns
///
/// The overrun count, or the error code.
///
pub fn timer_getoverrun(pid: ProcessIdentifier, arg0: u32) -> KcallResult {
    // SAFETY: the process manager is initialized and access is synchronized.
    let pm: &mut ProcessManager = unsafe { ProcessManager::get_mut() };
    let result: Result<u32, Error> =
        pm.with_timers(pid, |signals, _| signals.timers().overrun(arg0));
    kcall_result("timer_getoverrun", pid, result)
}

///
/// # Description
///
/// Kernel call handler for `timer_wait()`, through which the C library waits for the notifications
/// of the timers of the calling process that notify a thread (`SIGEV_THREAD`).
///
/// # Parameters
///
/// - `pid`: Identifier of the calling process.
/// - `tid`: Identifier of the calling thread.
/// - `arg0`: Request ([`TimerWaitRequest`]). [`TimerWaitRequest::Take`] takes the oldest
///   notification of these timers, and sleeps until one of them queues a notification if there is
///   none, unless the wait of the process was ended or woken up. Only one thread of a process may
///   wait. [`TimerWaitRequest::End`] ends the current wait of the process, or else its next one.
///   [`TimerWaitRequest::Wake`] wakes up the current wait, or else the next one, which reports it
///   in its turn with the notifications of these timers, oldest first.
/// - `arg1`: For [`TimerWaitRequest::Take`], the user-space address that receives the value of the
///   timer whose notification is taken.
///
/// # Returns
///
/// For [`TimerWaitRequest::Take`], the outcome of the wait ([`TimerWaitOutcome`]): the identifier
/// of the timer whose notification was taken, or a value that names no timer if the wait was ended
/// or woken up. For the other requests, zero. On failure, a sleep error is returned instead:
/// [`ErrorCode::ResourceBusy`] if another thread of the process waits.
///
/// # Safety
///
/// This function is unsafe because it may block the calling thread. It is safe to call it if and
/// only if the calling thread is not the kernel thread, holds no resources, and holds no reference
/// to the process manager.
///
pub unsafe fn timer_wait(
    pid: ProcessIdentifier,
    tid: ThreadIdentifier,
    arg0: u32,
    arg1: u32,
) -> Result<u32, SleepError> {
    let request: TimerWaitRequest = TimerWaitRequest::try_from(arg0).map_err(|error| {
        error!("timer_wait(): invalid request (pid={pid:?}, request={arg0})");
        SleepError::Generic(error)
    })?;
    match request {
        // SAFETY: the caller guarantees the preconditions.
        TimerWaitRequest::Take => unsafe { take_notification(pid, tid, arg1) },
        TimerWaitRequest::End => {
            // SAFETY: the process manager is initialized and access is synchronized.
            let pm: &mut ProcessManager = unsafe { ProcessManager::get_mut() };
            pm.end_timer_wait(pid)
                .map(|()| 0)
                .map_err(SleepError::Generic)
        },
        TimerWaitRequest::Wake => {
            // SAFETY: the process manager is initialized and access is synchronized.
            let pm: &mut ProcessManager = unsafe { ProcessManager::get_mut() };
            pm.wake_timer_wait(pid)
                .map(|()| 0)
                .map_err(SleepError::Generic)
        },
    }
}

// Takes the oldest notification of the timers of the calling process that notify a thread, and
// copies the value of its timer to user space, sleeping until one is queued or the wait is ended or
// woken up.
//
// SAFETY: the calling thread must not be the kernel thread, and must hold no resources and no
// reference to the process manager.
unsafe fn take_notification(
    pid: ProcessIdentifier,
    tid: ThreadIdentifier,
    value_address: u32,
) -> Result<u32, SleepError> {
    let destination: VirtualAddress = VirtualAddress::new(value_address as usize);
    loop {
        {
            // SAFETY: the process manager is initialized and access is synchronized.
            let pm: &mut ProcessManager = unsafe { ProcessManager::get_mut() };
            // Prepare the destination before a notification is taken, so that an invalid address
            // cannot lose it, and so that the copy writes neither a read-only page nor a
            // copy-on-write page that the process shares with another one.
            pm.prepare_user_region_for_write(pid, destination, size_of::<usize>())
                .map_err(SleepError::Generic)?;
            let step: WaitStep = pm
                .with_timers(pid, |signals, _| signals.timers_mut().wait_for_notification(tid))
                .map_err(SleepError::Generic)?;
            match step {
                WaitStep::Notified { id, value } => {
                    pm::copy_to_user(pm, pid, value_address as usize as *mut usize, &value)
                        .map_err(SleepError::Generic)?;
                    return Ok(TimerWaitOutcome::Notified(id).into());
                },
                WaitStep::Ended => return Ok(TimerWaitOutcome::Ended.into()),
                WaitStep::Woken => return Ok(TimerWaitOutcome::Woken.into()),
                WaitStep::Sleep => {},
            }

            // A caught signal that became pending while the thread was not sleeping, for instance
            // after a wakeup whose notification another thread then discarded, interrupts the wait
            // before the thread sleeps, as no wakeup would come for it.
            match pm.has_pending_caught_signal(pid, tid) {
                Ok(false) => {},
                caught => {
                    stop_waiting(pm, pid, tid);
                    return Err(match caught {
                        Err(error) => SleepError::Generic(error),
                        Ok(_) => SleepError::Interrupted(InterruptReason::Signaled),
                    });
                },
            }
        }

        // A timer that queues a notification, or the end or the wake-up of the wait, wakes the
        // thread up to run the next step. A caught signal interrupts the wait instead, which then
        // takes nothing.
        // SAFETY: no borrow of the process manager is held, the calling thread is not the kernel,
        // access to the process manager is synchronized, and the processor runs with interrupts
        // disabled in privileged mode.
        let result: Result<(), SleepError> = unsafe { ProcessManager::sleep(None) };
        // SAFETY: the process manager is initialized and access is synchronized.
        stop_waiting(unsafe { ProcessManager::get_mut() }, pid, tid);
        result?;
    }
}

// Clears the record of the calling thread as the waiter for the notifications of the timers of its
// process that notify a thread.
fn stop_waiting(pm: &mut ProcessManager, pid: ProcessIdentifier, tid: ThreadIdentifier) {
    if let Err(error) = pm.with_timers(pid, |signals, _| {
        signals.timers_mut().stop_waiting(tid);
        Ok(())
    }) {
        error!("timer_wait(): failed to stop waiting (pid={pid:?}, error={error:?})");
    }
}

// Resolves the clock and the notification of a new timer, and creates it.
fn do_timer_create(
    pm: &mut ProcessManager,
    pid: ProcessIdentifier,
    clock_id: u32,
    event_address: u32,
) -> Result<u32, Error> {
    let clock: TimerClock = match i32::try_from(clock_id) {
        Ok(CLOCK_REALTIME) => TimerClock::Realtime,
        Ok(CLOCK_MONOTONIC) => TimerClock::Monotonic,
        Ok(CLOCK_PROCESS_CPUTIME_ID) => TimerClock::ProcessCpuTime,
        _ => return Err(Error::new(ErrorCode::InvalidArgument, "unsupported timer clock")),
    };
    let event: Option<TimerEvent> = match event_address {
        0 => None,
        address => Some(read_argument(pm, pid, address)?),
    };
    pm.with_timers(pid, |signals, _| signals.timers_mut().create(clock, event.as_ref()))
}

// Changes the setting of a timer, reporting the previous one if requested.
fn do_timer_settime(
    pm: &mut ProcessManager,
    pid: ProcessIdentifier,
    timer_id: u32,
    flags: u32,
    setting_address: u32,
    old_setting_address: u32,
) -> Result<(), Error> {
    // Reject unknown flags before anything changes, so that an invalid request cannot arm or
    // disarm the timer.
    let absolute: bool = match flags {
        0 => false,
        flags if flags == TIMER_ABSTIME.unsigned_abs() => true,
        _ => return Err(Error::new(ErrorCode::InvalidArgument, "unsupported timer flags")),
    };
    let raw_setting: RawTimerSpec = read_argument(pm, pid, setting_address)?;
    let setting: TimerSpec = TimerSpec::try_from(raw_setting)?;

    // Prepare the output buffer before changing the timer, so that an invalid buffer cannot turn
    // the call into a partial success, and so that the copy below writes neither a read-only page
    // nor a copy-on-write page that the process shares with another one.
    if old_setting_address != 0 {
        pm.prepare_user_region_for_write(
            pid,
            VirtualAddress::new(old_setting_address as usize),
            size_of::<RawTimerSpec>(),
        )?;
    }

    let old_setting: TimerSpec = pm.with_timers(pid, |signals, now| {
        signals.timers_mut().set(timer_id, absolute, &setting, now)
    })?;
    if old_setting_address != 0 {
        write_setting(pm, pid, old_setting_address, &old_setting)?;
    }
    Ok(())
}

// Copies a timer setting to user space in its raw form, which has no padding, so that the copy
// exposes no uninitialized kernel memory.
fn write_setting(
    pm: &mut ProcessManager,
    pid: ProcessIdentifier,
    address: u32,
    setting: &TimerSpec,
) -> Result<(), Error> {
    let setting: RawTimerSpec = RawTimerSpec::from(setting);
    pm::copy_to_user(pm, pid, address as usize as *mut RawTimerSpec, &setting)
}

// Copies a kernel-call argument from the user space of the calling process.
fn read_argument<T: AnyBitPattern + Default>(
    pm: &mut ProcessManager,
    pid: ProcessIdentifier,
    address: u32,
) -> Result<T, Error> {
    let mut argument: T = T::default();
    pm::copy_from_user(pm, pid, &mut argument, address as usize as *const T)?;
    Ok(argument)
}

// Converts the result of a timer operation into the result of its kernel call, logging failures.
fn kcall_result(
    operation: &str,
    pid: ProcessIdentifier,
    result: Result<u32, Error>,
) -> KcallResult {
    match result {
        Ok(value) => KcallResult::Success(value.into()),
        Err(error) => {
            error!("{operation}(): failed (pid={pid:?}, error={error:?})");
            KcallResult::Error(error.code.into())
        },
    }
}
