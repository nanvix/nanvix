// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::pm::{
    self,
    clock,
    InterruptReason,
    ProcessManager,
    SleepError,
};
use ::core::{
    mem,
    time::Duration,
};
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    mm::VirtualAddress,
    pm::ProcessIdentifier,
    time::SystemTime,
};

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Puts the calling thread to sleep.
///
/// A caught signal ends the sleep for good. If `remaining` is not zero, the time that was left
/// unslept at that instant is then stored there, before the signal handler runs, as a
/// [`SystemTime`] relative to the epoch.
///
/// # Parameters
///
/// - `pid`: Identifier of the calling process.
/// - `seconds`: Sleep time (whole seconds).
/// - `nanoseconds`: Sleep time (fractional nanoseconds).
/// - `remaining`: User-space address where to store the time left unslept if a caught signal
///   interrupts the sleep, or zero.
///
/// # Return
///
/// Upon successful completion, empty is returned. Otherwise, an error is returned instead.
///
/// # Errors
///
/// - [`SleepError::Interrupted`] with [`InterruptReason::Signaled`] if a caught signal interrupted
///   the sleep and the time left unslept was stored as requested.
/// - [`SleepError::Generic`] with [`ErrorCode::BadAddress`] if a caught signal interrupted the
///   sleep, but the time left unslept could not be stored at `remaining`.
/// - [`SleepError::Generic`] with [`ErrorCode::InvalidArgument`] if the sleep time is too long.
///
/// # Safety
///
/// This function is unsafe because:
/// - It may block the calling thread.
///
pub unsafe fn sleep(
    pid: ProcessIdentifier,
    seconds: usize,
    nanoseconds: usize,
    remaining: usize,
) -> Result<(), SleepError> {
    trace!("seconds={seconds:?}, nanoseconds={nanoseconds:?}, remaining={remaining:#x}");

    // Get the current time.
    let now: SystemTime = clock::now();

    // Calculate the wake up time.
    let timeout: Duration = Duration::new(seconds as u64, nanoseconds as u32);
    let alarm: SystemTime = match now.checked_add_duration(&timeout) {
        Some(wakeup_time) => wakeup_time,
        None => {
            let reason: &str = "invalid sleep time";
            return Err(SleepError::Generic(Error::new(ErrorCode::InvalidArgument, reason)));
        },
    };

    match ProcessManager::sleep(Some(alarm)) {
        Ok(()) => Ok(()),
        Err(SleepError::Interrupted(InterruptReason::TimedOut)) => Ok(()),
        Err(SleepError::Interrupted(InterruptReason::Signaled)) => {
            // The signal handler has not run yet, so this is the time left when the signal
            // interrupted the sleep.
            if remaining != 0 {
                store_unslept_time(pid, alarm, remaining)?;
            }
            Err(SleepError::Interrupted(InterruptReason::Signaled))
        },
        Err(error) => Err(error),
    }
}

///
/// # Description
///
/// Stores the time left until an interrupted sleep would have ended in user space.
///
/// # Parameters
///
/// - `pid`: Identifier of the calling process.
/// - `alarm`: Time at which the sleep would have ended.
/// - `remaining`: User-space address where to store the time left, as a [`SystemTime`] relative to
///   the epoch.
///
/// # Return
///
/// Upon successful completion, empty is returned. Otherwise, an error is returned instead.
///
/// # Errors
///
/// - [`SleepError::Generic`] with [`ErrorCode::BadAddress`] if the time left cannot be stored at
///   `remaining`, because the [`SystemTime`] there would not lie entirely in mapped and writable
///   pages of the user space of the process.
///
fn store_unslept_time(
    pid: ProcessIdentifier,
    alarm: SystemTime,
    remaining: usize,
) -> Result<(), SleepError> {
    // The sleep may have run out just as the signal arrived.
    let unslept: Duration = alarm.checked_sub(&clock::now()).unwrap_or(Duration::ZERO);
    let unslept: SystemTime =
        SystemTime::new(unslept.as_secs(), unslept.subsec_nanos()).unwrap_or(SystemTime::EPOCH);

    // SAFETY: the process manager is initialized and access to it is synchronized.
    let pm: &mut ProcessManager = unsafe { ProcessManager::get_mut() };

    // The address comes from user space. The copy writes through the physical alias of the
    // destination, which neither honors read-only pages nor fails gracefully on unmapped ones, so
    // check the destination first.
    let destination: VirtualAddress = VirtualAddress::new(remaining);
    let result: Result<(), Error> =
        if pm.is_user_region_writable(pid, destination, mem::size_of::<SystemTime>()) {
            pm::copy_to_user(pm, pid, remaining as *mut SystemTime, &unslept)
        } else {
            Err(Error::new(ErrorCode::BadAddress, "destination is not mapped and writable"))
        };
    if let Err(error) = result {
        let reason: &str = "cannot store unslept time";
        error!("{reason} (remaining={remaining:#x}, error={error:?})");
        return Err(SleepError::Generic(Error::new(ErrorCode::BadAddress, reason)));
    }

    Ok(())
}
