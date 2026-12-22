// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    kcall::KcallResult,
    pm::{
        self,
        process::state::signal::TimerClock,
        AnyBitPattern,
        ProcessManager,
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
        TimerEvent,
        TimerSpec,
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
