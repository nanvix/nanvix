// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    error::{
        Error,
        ErrorCode,
    },
    kcall::address_argument,
    kcall1,
    kcall2,
    kcall4,
    number::KcallNumber,
    pm::{
        RawTimerSpec,
        TimerEvent,
        TimerSpec,
        TimerWaitOutcome,
        TimerWaitRequest,
    },
};
use ::sysapi::signal::sigval;

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Converts the address of a kernel-call argument into the 32-bit register that carries it,
/// rejecting an address that does not fit rather than silently truncating it (see
/// [`address_argument()`]).
///
/// # Parameters
///
/// - `argument`: Address of the argument.
///
/// # Returns
///
/// Upon success, the address is returned. Upon failure, an error is returned instead.
///
fn argument_address<T>(argument: *const T) -> Result<u32, Error> {
    address_argument(argument as usize)
}

///
/// # Description
///
/// Converts the result of a timer kernel call.
///
/// # Parameters
///
/// - `result`: Result of the kernel call.
/// - `reason`: Error message for a failed kernel call.
///
/// # Returns
///
/// Upon success, the non-negative result is returned. Upon failure, an error is returned instead.
///
fn timer_result(result: i64, reason: &'static str) -> Result<u32, Error> {
    if result < 0 {
        Err(Error::new(ErrorCode::try_from(result)?, reason))
    } else {
        u32::try_from(result)
            .map_err(|_| Error::new(ErrorCode::ValueOutOfRange, "timer result exceeds u32::MAX"))
    }
}

///
/// # Description
///
/// Creates a per-process timer. The timer starts disarmed.
///
/// # Parameters
///
/// - `clock_id`: Clock that the timer measures: `CLOCK_REALTIME`, `CLOCK_MONOTONIC`, or
///   `CLOCK_PROCESS_CPUTIME_ID`, the CPU-time clock of the calling process.
/// - `event`: Notification of the expirations of the timer, or `None` to post `SIGALRM` with the
///   identifier of the timer as its value. Its value is the C `union sigval`, which is copied
///   without being read, because the caller may have set only one of its members.
///
/// # Returns
///
/// Upon success, the identifier of the timer is returned. Upon failure, an error is returned
/// instead.
///
/// # Errors
///
/// - [`ErrorCode::InvalidArgument`] if `clock_id` names another clock, or if `event` requests
///   another notification method or an invalid signal.
/// - [`ErrorCode::TryAgain`] if the calling process already has the maximum number of timers.
///
#[unsafe(no_mangle)]
pub fn __kcall_timer_create(
    clock_id: i32,
    event: Option<&TimerEvent<sigval>>,
) -> Result<u32, Error> {
    let event_address: u32 = match event {
        Some(event) => argument_address(event)?,
        None => 0,
    };
    let result: i64 = kcall2!(KcallNumber::TimerCreate.into(), clock_id as u32, event_address);
    timer_result(result, "failed to timer_create()")
}

///
/// # Description
///
/// Arms or disarms a per-process timer.
///
/// # Parameters
///
/// - `timer_id`: Identifier of the timer.
/// - `flags`: `TIMER_ABSTIME` if the value of `setting` is a time of the clock of the timer, or
///   zero if it is relative to the current time.
/// - `setting`: New setting. A zero value disarms the timer.
/// - `old_setting`: Storage for the previous setting, or `None`.
///
/// # Returns
///
/// Upon success, empty is returned. Upon failure, an error is returned instead.
///
/// # Errors
///
/// - [`ErrorCode::InvalidArgument`] if `timer_id` names no timer of the calling process, or if
///   `setting` has a number of nanoseconds outside `[0, 1_000_000_000)`.
///
#[unsafe(no_mangle)]
pub fn __kcall_timer_settime(
    timer_id: u32,
    flags: i32,
    setting: &TimerSpec,
    old_setting: Option<&mut TimerSpec>,
) -> Result<(), Error> {
    // The kernel copies settings in their raw form, which has no padding.
    let raw_setting: RawTimerSpec = RawTimerSpec::from(setting);
    let mut raw_old_setting: RawTimerSpec = RawTimerSpec::default();
    let setting_address: u32 = argument_address(&raw_setting)?;
    let old_setting_address: u32 = match old_setting {
        Some(_) => argument_address(&raw mut raw_old_setting)?,
        None => 0,
    };
    let result: i64 = kcall4!(
        KcallNumber::TimerSettime.into(),
        timer_id,
        flags as u32,
        setting_address,
        old_setting_address
    );
    timer_result(result, "failed to timer_settime()")?;
    if let Some(old_setting) = old_setting {
        *old_setting = TimerSpec::try_from(raw_old_setting)?;
    }
    Ok(())
}

///
/// # Description
///
/// Gets the time until the next expiration of a per-process timer and its period.
///
/// # Parameters
///
/// - `timer_id`: Identifier of the timer.
/// - `setting`: Storage for the setting of the timer.
///
/// # Returns
///
/// Upon success, empty is returned. Upon failure, an error is returned instead.
///
/// # Errors
///
/// - [`ErrorCode::InvalidArgument`] if `timer_id` names no timer of the calling process.
///
#[unsafe(no_mangle)]
pub fn __kcall_timer_gettime(timer_id: u32, setting: &mut TimerSpec) -> Result<(), Error> {
    let mut raw_setting: RawTimerSpec = RawTimerSpec::default();
    let setting_address: u32 = argument_address(&raw mut raw_setting)?;
    let result: i64 = kcall2!(KcallNumber::TimerGettime.into(), timer_id, setting_address);
    timer_result(result, "failed to timer_gettime()")?;
    *setting = TimerSpec::try_from(raw_setting)?;
    Ok(())
}

///
/// # Description
///
/// Deletes a per-process timer.
///
/// # Parameters
///
/// - `timer_id`: Identifier of the timer.
///
/// # Returns
///
/// Upon success, empty is returned. Upon failure, an error is returned instead.
///
/// # Errors
///
/// - [`ErrorCode::InvalidArgument`] if `timer_id` names no timer of the calling process.
///
#[unsafe(no_mangle)]
pub fn __kcall_timer_delete(timer_id: u32) -> Result<(), Error> {
    let result: i64 = kcall1!(KcallNumber::TimerDelete.into(), timer_id);
    timer_result(result, "failed to timer_delete()").map(|_| ())
}

///
/// # Description
///
/// Gets the overrun count of a per-process timer: the number of extra expirations between the
/// generation and the delivery of the last signal of the timer that was delivered.
///
/// # Parameters
///
/// - `timer_id`: Identifier of the timer.
///
/// # Returns
///
/// Upon success, the overrun count is returned. Upon failure, an error is returned instead.
///
/// # Errors
///
/// - [`ErrorCode::InvalidArgument`] if `timer_id` names no timer of the calling process.
///
#[unsafe(no_mangle)]
pub fn __kcall_timer_getoverrun(timer_id: u32) -> Result<u32, Error> {
    let result: i64 = kcall1!(KcallNumber::TimerGetoverrun.into(), timer_id);
    timer_result(result, "failed to timer_getoverrun()")
}

///
/// # Description
///
/// Takes the oldest notification of the per-process timers that notify a thread (`SIGEV_THREAD`),
/// and sleeps until one of them queues a notification if there is none, unless the wait was ended
/// (see [`__kcall_timer_end_wait()`]) or woken up (see [`__kcall_timer_wake()`]). A timer queues one
/// notification at most: the expirations that occur while its notification awaits being taken
/// count as overruns, which taking it records for `timer_getoverrun()`. A single thread of a
/// process may wait for these notifications.
///
/// # Parameters
///
/// - `value`: Storage for the value of the timer whose notification is taken, as given to
///   [`__kcall_timer_create()`].
///
/// # Returns
///
/// Upon success, the outcome of the wait is returned: the identifier of the timer whose
/// notification was taken, or whether the wait was ended or woken up. Upon failure, an error is
/// returned instead.
///
/// # Errors
///
/// - [`ErrorCode::ResourceBusy`] if another thread of the calling process waits for these
///   notifications.
/// - [`ErrorCode::Interrupted`] if a caught signal interrupted the wait.
///
#[unsafe(no_mangle)]
pub fn __kcall_timer_wait(value: &mut sigval) -> Result<TimerWaitOutcome, Error> {
    let value_address: u32 = argument_address(&raw mut *value)?;
    let result: i64 =
        kcall2!(KcallNumber::TimerWait.into(), TimerWaitRequest::Take.into(), value_address);
    timer_result(result, "failed to timer_wait()").map(TimerWaitOutcome::from)
}

///
/// # Description
///
/// Ends the wait of the calling process for the notifications of its timers that notify a thread:
/// the thread that waits for them returns at once, or else the next one that waits does.
///
/// # Returns
///
/// Upon success, empty is returned. Upon failure, an error is returned instead.
///
#[unsafe(no_mangle)]
pub fn __kcall_timer_end_wait() -> Result<(), Error> {
    let result: i64 = kcall2!(KcallNumber::TimerWait.into(), TimerWaitRequest::End.into(), 0);
    timer_result(result, "failed to end timer_wait()").map(|_| ())
}

///
/// # Description
///
/// Wakes up the wait of the calling process for the notifications of its timers that notify a
/// thread: the thread that waits for them, or else the next one that waits, reports the wake-up in
/// its turn, after the notifications that the timers queued before it, and before those that they
/// queue later (see [`__kcall_timer_wait()`]). Wake-ups that no wait reported yet count as one.
///
/// # Returns
///
/// Upon success, empty is returned. Upon failure, an error is returned instead.
///
#[unsafe(no_mangle)]
pub fn __kcall_timer_wake() -> Result<(), Error> {
    let result: i64 = kcall2!(KcallNumber::TimerWait.into(), TimerWaitRequest::Wake.into(), 0);
    timer_result(result, "failed to wake timer_wait()").map(|_| ())
}
