// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//!
//! # Per-Process Timers
//!
//! POSIX timers are kernel objects of the calling process. A timer ID (`timer_t`) carries the
//! identifier that the kernel assigns to the timer, between one and `TIMER_MAX`, so it is never
//! null. Timers measure `CLOCK_REALTIME`, `CLOCK_MONOTONIC`, or the CPU-time clock of the calling
//! process, and they notify their expirations with a signal (`SIGEV_SIGNAL`), by calling a function
//! on a helper thread of the library (`SIGEV_THREAD`, see `crate::time::timer_thread`), or not at
//! all (`SIGEV_NONE`). A timer of the CPU-time clock expires once the threads of the process have
//! consumed its value of CPU time, which the kernel notices up to one scheduling quantum late, and
//! which includes the time during which the host deschedules the virtual processor.
//!

//==================================================================================================
// Imports
//==================================================================================================

use crate::time::{
    cpu_clock::{
        self,
        CpuClock,
    },
    timer_thread,
};
use ::core::ptr;
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    kcall::timer::{
        __kcall_timer_create,
        __kcall_timer_getoverrun,
        __kcall_timer_gettime,
        __kcall_timer_settime,
    },
    pm::{
        TimerEvent,
        TimerSpec,
    },
    time::SystemTime,
};
use ::sysapi::{
    ffi::{
        c_int,
        c_long,
    },
    signal::{
        sigevent,
        sigval,
        SIGCANCEL,
        SIGEV_NONE,
        SIGEV_SIGNAL,
        SIGEV_THREAD,
    },
    sys_types::{
        clockid_t,
        time_t,
        timer_t,
    },
    time::{
        clock_ids::{
            CLOCK_MONOTONIC,
            CLOCK_PROCESS_CPUTIME_ID,
            CLOCK_REALTIME,
        },
        itimerspec,
        timespec,
    },
};

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Creates a per-process timer. The timer starts disarmed.
///
/// # Parameters
///
/// - `clock_id`: Clock that the timer measures.
/// - `event`: Notification of the expirations of the timer, or `None` to post `SIGALRM` with the
///   timer ID as its value.
///
/// # Returns
///
/// Upon success, the ID of the timer is returned. Upon failure, an error is returned instead.
///
/// # Errors
///
/// - [`ErrorCode::TryAgain`] if the calling process already has `TIMER_MAX` timers, or if `event`
///   requests `SIGEV_THREAD` and the helper thread that calls the functions cannot be created.
/// - [`ErrorCode::InvalidArgument`] if `clock_id` names an unknown clock, or if `event` requests
///   another notification method than `SIGEV_NONE`, `SIGEV_SIGNAL` and `SIGEV_THREAD`, an invalid
///   signal, such as the one that the library reserves for cancellation requests, or
///   `SIGEV_THREAD` without a function.
/// - [`ErrorCode::OperationNotSupported`] if `clock_id` names the CPU-time clock of a thread, or
///   of another process.
///
pub fn timer_create(clock_id: clockid_t, event: Option<&sigevent>) -> Result<timer_t, Error> {
    ::syslog::trace!("timer_create(): clock_id={clock_id:?}, has_event={}", event.is_some());

    let clock_id: clockid_t = kernel_clock(clock_id)?;
    let id: u32 = match event {
        // Thread attributes are accepted but not applied: the function runs on the helper thread.
        Some(event) if event.sigev_notify == SIGEV_THREAD => match event.sigev_notify_function {
            Some(function) => timer_thread::create_timer(clock_id, function, event.sigev_value)?,
            None => {
                let reason: &str = "no notification function";
                ::syslog::warn!("timer_create(): {reason}");
                return Err(Error::new(ErrorCode::InvalidArgument, reason));
            },
        },
        event => {
            let event: Option<TimerEvent<sigval>> = event.map(to_timer_event).transpose()?;
            __kcall_timer_create(clock_id, event.as_ref())?
        },
    };
    Ok(ptr::without_provenance_mut(id as usize))
}

///
/// # Description
///
/// Arms or disarms a per-process timer.
///
/// # Parameters
///
/// - `timer`: ID of the timer.
/// - `flags`: `TIMER_ABSTIME` if the value of `setting` is an absolute time of the clock of the
///   timer, or zero if it is an interval relative to the current time.
/// - `setting`: New setting. A zero value disarms the timer; otherwise, the timer expires once the
///   value elapses (or is reached), and then once per interval, unless the interval is zero.
///
/// # Returns
///
/// Upon success, the previous setting of the timer is returned. Upon failure, an error is returned
/// instead.
///
/// # Errors
///
/// - [`ErrorCode::InvalidArgument`] if `timer` names no timer of the calling process, if `flags` is
///   neither zero nor `TIMER_ABSTIME`, or if `setting` has a negative number of seconds, a number
///   of nanoseconds outside `[0, 1_000_000_000)`, or an expiration out of the range of the clock.
///   The timer is left unchanged then.
///
pub fn timer_settime(
    timer: timer_t,
    flags: c_int,
    setting: &itimerspec,
) -> Result<itimerspec, Error> {
    ::syslog::trace!("timer_settime(): timer={timer:?}, flags={flags:?}, setting={setting:?}");

    let new_setting: TimerSpec = TimerSpec {
        interval: to_system_time(&setting.it_interval)?,
        value: to_system_time(&setting.it_value)?,
    };
    let mut old_setting: TimerSpec = TimerSpec::default();
    // The kernel rejects flags other than TIMER_ABSTIME before it changes the timer.
    __kcall_timer_settime(to_timer_id(timer)?, flags, &new_setting, Some(&mut old_setting))?;
    Ok(to_itimerspec(&old_setting))
}

///
/// # Description
///
/// Gets the time until the next expiration of a per-process timer, which is zero for a disarmed
/// timer, and its interval.
///
/// # Parameters
///
/// - `timer`: ID of the timer.
///
/// # Returns
///
/// Upon success, the setting of the timer is returned. Upon failure, an error is returned instead.
///
/// # Errors
///
/// - [`ErrorCode::InvalidArgument`] if `timer` names no timer of the calling process.
///
pub fn timer_gettime(timer: timer_t) -> Result<itimerspec, Error> {
    ::syslog::trace!("timer_gettime(): timer={timer:?}");

    let mut setting: TimerSpec = TimerSpec::default();
    __kcall_timer_gettime(to_timer_id(timer)?, &mut setting)?;
    Ok(to_itimerspec(&setting))
}

///
/// # Description
///
/// Deletes a per-process timer. A signal that the timer posted and that is still pending stays
/// pending, but a notification of a timer that calls a function that awaits being taken is
/// discarded, although the function may be running.
///
/// # Parameters
///
/// - `timer`: ID of the timer.
///
/// # Returns
///
/// Upon success, empty is returned. Upon failure, an error is returned instead.
///
/// # Errors
///
/// - [`ErrorCode::InvalidArgument`] if `timer` names no timer of the calling process.
///
pub fn timer_delete(timer: timer_t) -> Result<(), Error> {
    ::syslog::trace!("timer_delete(): timer={timer:?}");

    timer_thread::delete_timer(to_timer_id(timer)?)
}

///
/// # Description
///
/// Gets the overrun count of a per-process timer: the number of extra expirations of the timer
/// between the generation and the delivery of its last signal that was delivered, up to
/// `DELAYTIMER_MAX`.
///
/// # Parameters
///
/// - `timer`: ID of the timer.
///
/// # Returns
///
/// Upon success, the overrun count is returned. Upon failure, an error is returned instead.
///
/// # Errors
///
/// - [`ErrorCode::InvalidArgument`] if `timer` names no timer of the calling process.
///
pub fn timer_getoverrun(timer: timer_t) -> Result<c_int, Error> {
    ::syslog::trace!("timer_getoverrun(): timer={timer:?}");

    let overrun: u32 = __kcall_timer_getoverrun(to_timer_id(timer)?)?;
    c_int::try_from(overrun)
        .map_err(|_| Error::new(ErrorCode::ValueOutOfRange, "overrun count out of range"))
}

/// Resolves the clock that `clock_id` names into the clock identifier that the kernel takes:
/// `CLOCK_REALTIME`, `CLOCK_MONOTONIC`, or `CLOCK_PROCESS_CPUTIME_ID` for the CPU-time clock of the
/// calling process, whichever identifier names it.
fn kernel_clock(clock_id: clockid_t) -> Result<clockid_t, Error> {
    if clock_id == CLOCK_REALTIME || clock_id == CLOCK_MONOTONIC {
        return Ok(clock_id);
    }

    // The CPU-time clocks of threads are defined but unsupported, and so are those of other
    // processes, which `cpu_clock::resolve()` rejects.
    let (code, reason): (ErrorCode, &str) = match cpu_clock::resolve(clock_id) {
        Ok(Some(CpuClock::Process)) => return Ok(CLOCK_PROCESS_CPUTIME_ID),
        Ok(None) => (ErrorCode::InvalidArgument, "invalid clock id"),
        Ok(Some(CpuClock::Thread)) | Err(_) => (
            ErrorCode::OperationNotSupported,
            "timers cannot measure the CPU-time clocks of threads and of other processes",
        ),
    };
    ::syslog::warn!("timer_create(): {reason} (clock_id={clock_id:?})");
    Err(Error::new(code, reason))
}

/// Converts the notification of a new timer into its kernel representation. A `SIGEV_SIGNAL`
/// notification keeps its value as is: the caller may have set any member of the union, and only
/// that one, so the value is copied as a whole and never read. A `SIGEV_NONE` notification delivers
/// no value, which the caller need not set, so it is replaced by a null one. A `SIGEV_SIGNAL`
/// notification cannot post the signal that the library reserves for cancellation requests.
fn to_timer_event(event: &sigevent) -> Result<TimerEvent<sigval>, Error> {
    match event.sigev_notify {
        SIGEV_NONE => Ok(TimerEvent {
            notify: SIGEV_NONE,
            signo: 0,
            value: sigval {
                sival_ptr: ptr::null_mut(),
            },
        }),
        SIGEV_SIGNAL if event.sigev_signo == SIGCANCEL => {
            let reason: &str = "reserved signal";
            ::syslog::warn!("timer_create(): {reason} (signo={:?})", event.sigev_signo);
            Err(Error::new(ErrorCode::InvalidArgument, reason))
        },
        SIGEV_SIGNAL => Ok(TimerEvent {
            notify: SIGEV_SIGNAL,
            signo: event.sigev_signo,
            value: event.sigev_value,
        }),
        // `timer_create()` hands `SIGEV_THREAD` notifications to the helper thread.
        notify => {
            let reason: &str = "unsupported notification method";
            ::syslog::warn!("timer_create(): {reason} (notify={notify:?})");
            Err(Error::new(ErrorCode::InvalidArgument, reason))
        },
    }
}

/// Converts a timer ID into the identifier of the timer in the kernel.
fn to_timer_id(timer: timer_t) -> Result<u32, Error> {
    u32::try_from(timer.addr()).map_err(|_| {
        let reason: &str = "invalid timer id";
        ::syslog::warn!("to_timer_id(): {reason} (timer={timer:?})");
        Error::new(ErrorCode::InvalidArgument, reason)
    })
}

/// Converts a time of a timer setting into a system time, checking that it is valid.
fn to_system_time(time: &timespec) -> Result<SystemTime, Error> {
    // Negative values do not fit in unsigned integers, and `SystemTime::new()` rejects a number of
    // nanoseconds that is not below one second.
    if let (Ok(seconds), Ok(nanoseconds)) =
        (u64::try_from(time.tv_sec), u32::try_from(time.tv_nsec))
    {
        if let Some(time) = SystemTime::new(seconds, nanoseconds) {
            return Ok(time);
        }
    }

    let reason: &str = "invalid timer setting";
    ::syslog::warn!("to_system_time(): {reason} (time={time:?})");
    Err(Error::new(ErrorCode::InvalidArgument, reason))
}

/// Converts a setting of a timer into an `itimerspec` structure.
fn to_itimerspec(setting: &TimerSpec) -> itimerspec {
    itimerspec {
        it_interval: to_timespec(&setting.interval),
        it_value: to_timespec(&setting.value),
    }
}

/// Converts a time into a `timespec` structure, saturating its number of seconds to `time_t`.
fn to_timespec(time: &SystemTime) -> timespec {
    timespec {
        tv_sec: time_t::try_from(time.seconds()).unwrap_or(time_t::MAX),
        // The cast is lossless, because the number of nanoseconds is below one billion, which fits
        // in `c_long`.
        tv_nsec: time.nanoseconds() as c_long,
    }
}
