// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::time::cpu_clock::{
    self,
    CpuClock,
};
use ::core::{
    mem::MaybeUninit,
    time::Duration,
};
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    kcall::pm::{
        __kcall_getmonotonic,
        __kcall_gettime,
        __kcall_sleep,
    },
    time::SystemTime,
};
use ::sysapi::{
    ffi::{
        c_int,
        c_long,
    },
    sys_types::{
        clockid_t,
        time_t,
    },
    time::{
        clock_ids::{
            CLOCK_MONOTONIC,
            CLOCK_REALTIME,
        },
        timespec,
        TIMER_ABSTIME,
    },
};

//==================================================================================================
// Constants
//==================================================================================================

/// Longest interval that a single sleep kernel call accepts.
const MAX_SLEEP_INTERVAL: Duration = Duration::from_secs(u32::MAX as u64);

//==================================================================================================
// Structures
//==================================================================================================

///
/// # Description
///
/// Clock against which a sleep is measured.
///
#[derive(Debug, Clone, Copy)]
enum SleepClock {
    /// System-wide clock that measures real time.
    Realtime,
    /// System-wide monotonic clock.
    Monotonic,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl SleepClock {
    ///
    /// # Description
    ///
    /// Resolves the clock that a clock identifier names.
    ///
    /// # Parameters
    ///
    /// - `clock_id`: Clock identifier.
    ///
    /// # Returns
    ///
    /// Upon success, the clock named by `clock_id` is returned. Upon failure, an error is returned
    /// instead.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::InvalidArgument`] if `clock_id` names an unknown clock, the CPU-time clock of
    ///   the calling thread, or the CPU-time clock of another process or thread.
    /// - [`ErrorCode::OperationNotSupported`] if `clock_id` names the CPU-time clock of the calling
    ///   process.
    ///
    fn resolve(clock_id: clockid_t) -> Result<Self, Error> {
        match clock_id {
            CLOCK_REALTIME => return Ok(Self::Realtime),
            CLOCK_MONOTONIC => return Ok(Self::Monotonic),
            _ => {},
        }

        let (code, reason): (ErrorCode, &str) = match cpu_clock::resolve(clock_id)? {
            // POSIX requires sleeping on the CPU-time clock of the calling thread to fail with
            // EINVAL, because that clock cannot advance while the thread sleeps.
            Some(CpuClock::Thread) => (
                ErrorCode::InvalidArgument,
                "cannot sleep on the CPU-time clock of the calling thread",
            ),
            Some(CpuClock::Process) => {
                (ErrorCode::OperationNotSupported, "cannot sleep on CPU-time clocks")
            },
            None => (ErrorCode::InvalidArgument, "invalid clock id"),
        };
        ::syslog::warn!("clock_nanosleep(): {reason} (clock_id={clock_id:?})");
        Err(Error::new(code, reason))
    }

    ///
    /// # Description
    ///
    /// Reads the current time of the clock.
    ///
    /// # Returns
    ///
    /// Upon success, the current time of the clock is returned. Upon failure, an error is returned
    /// instead.
    ///
    fn now(self) -> Result<SystemTime, Error> {
        let mut now: SystemTime = SystemTime::default();
        match self {
            Self::Realtime => __kcall_gettime(&mut now)?,
            Self::Monotonic => __kcall_getmonotonic(&mut now)?,
        }
        Ok(now)
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Suspends the calling thread until a time interval elapses or until a clock reaches an absolute
/// time, as measured by that clock.
///
/// The kernel measures sleeps against its own clock, which may run ahead of the requested clock
/// (for instance, the real-time clock jumps forward when a snapshot is restored, but the monotonic
/// clock does not). Both kinds of sleep therefore wait for a deadline on the requested clock, which
/// they check again whenever the kernel wakes the thread up.
///
/// A signal whose action is to invoke a handler interrupts the sleep. As with `nanosleep()`, the
/// kernel currently restarts the interrupted sleep instead if the handler was installed with
/// `SA_RESTART`. The unslept interval of an interrupted relative sleep is measured after the
/// handler returns, so it counts the time that the handler ran as slept.
///
/// # Parameters
///
/// - `clock_id`: Clock against which the sleep is measured.
/// - `flags`: [`TIMER_ABSTIME`] if `req` is an absolute time of the clock, or zero if `req` is an
///   interval relative to the current time. Other bits are ignored.
/// - `req`: Requested time interval or absolute time.
/// - `rem`: Storage for the unslept interval of a relative sleep that a signal interrupts. It is
///   written only in that case and never read, so it may be uninitialized.
///
/// # Returns
///
/// Upon successful completion, empty is returned. Upon failure, an error is returned instead.
///
/// # Errors
///
/// - [`ErrorCode::Interrupted`] if a caught signal interrupted the sleep.
/// - [`ErrorCode::InvalidArgument`] if `req` has a negative number of seconds or a number of
///   nanoseconds outside `[0, 1_000_000_000)`, or if `clock_id` names an unknown clock, the
///   CPU-time clock of the calling thread, or the CPU-time clock of another process or thread.
/// - [`ErrorCode::OperationNotSupported`] if `clock_id` names the CPU-time clock of the calling
///   process.
///
pub fn clock_nanosleep(
    clock_id: clockid_t,
    flags: c_int,
    req: &timespec,
    rem: Option<&mut MaybeUninit<timespec>>,
) -> Result<(), Error> {
    ::syslog::trace!(
        "clock_nanosleep(): clock_id={clock_id:?}, flags={flags:?}, req={req:?}, has_rem={}",
        rem.is_some()
    );

    let clock: SleepClock = SleepClock::resolve(clock_id)?;
    let requested: SystemTime = to_system_time(req)?;
    let is_absolute: bool = (flags & TIMER_ABSTIME) != 0;

    let deadline: SystemTime = if is_absolute {
        requested
    } else {
        let interval: Duration = Duration::new(requested.seconds(), requested.nanoseconds());
        match clock.now()?.checked_add_duration(&interval) {
            Some(deadline) => deadline,
            None => {
                let reason: &str = "sleep time is out of range";
                ::syslog::warn!("clock_nanosleep(): {reason} (req={req:?})");
                return Err(Error::new(ErrorCode::InvalidArgument, reason));
            },
        }
    };

    loop {
        // Stop once the deadline is reached. An absolute time that has already passed returns
        // right away, without suspending the calling thread.
        let remaining: Duration = match deadline.checked_sub(&clock.now()?) {
            Ok(remaining) if !remaining.is_zero() => remaining,
            _ => return Ok(()),
        };

        // TODO (#3389): Stop the kernel from restarting an interrupted sleep when the signal handler
        // was installed with `SA_RESTART`, so that sleeps always fail with `EINTR`, as on Linux.
        match __kcall_sleep(remaining.min(MAX_SLEEP_INTERVAL)) {
            Ok(()) => {},
            Err(error) if error.code == ErrorCode::Interrupted => {
                if !is_absolute {
                    if let Some(rem) = rem {
                        // TODO (#3390): Report the interval that was left when the kernel
                        // interrupted the sleep, rather than when the signal handler returned.
                        //
                        // If the clock cannot be read, report the interval that the interrupted
                        // kernel call was asked to sleep, which is never shorter than the unslept
                        // interval.
                        let unslept: Duration = clock
                            .now()
                            .map(|now| deadline.checked_sub(&now).unwrap_or(Duration::ZERO))
                            .unwrap_or(remaining);
                        rem.write(to_timespec(unslept));
                    }
                }
                return Err(error);
            },
            Err(error) => {
                ::syslog::warn!("clock_nanosleep(): failed to sleep (error={error:?})");
                return Err(error);
            },
        }
    }
}

///
/// # Description
///
/// Converts a requested sleep time into a system time, checking that it is valid.
///
/// # Parameters
///
/// - `req`: Requested time interval or absolute time.
///
/// # Returns
///
/// Upon success, the requested time is returned. Upon failure, an error is returned instead.
///
/// # Errors
///
/// - [`ErrorCode::InvalidArgument`] if `req` has a negative number of seconds or a number of
///   nanoseconds outside `[0, 1_000_000_000)`.
///
fn to_system_time(req: &timespec) -> Result<SystemTime, Error> {
    // Negative values do not fit in unsigned integers, and `SystemTime::new()` rejects a number of
    // nanoseconds that is not below one second.
    if let (Ok(seconds), Ok(nanoseconds)) = (u64::try_from(req.tv_sec), u32::try_from(req.tv_nsec))
    {
        if let Some(requested) = SystemTime::new(seconds, nanoseconds) {
            return Ok(requested);
        }
    }

    let reason: &str = "invalid sleep time";
    ::syslog::warn!("clock_nanosleep(): {reason} (req={req:?})");
    Err(Error::new(ErrorCode::InvalidArgument, reason))
}

///
/// # Description
///
/// Converts a time interval into a `timespec` structure.
///
/// # Parameters
///
/// - `interval`: Time interval.
///
/// # Returns
///
/// The time interval, with its number of seconds saturated to the range of `time_t`.
///
fn to_timespec(interval: Duration) -> timespec {
    timespec {
        tv_sec: time_t::try_from(interval.as_secs()).unwrap_or(time_t::MAX),
        // The cast is lossless, because the sub-second part of an interval is always below one
        // billion nanoseconds, which fits in `c_long`.
        tv_nsec: interval.subsec_nanos() as c_long,
    }
}
