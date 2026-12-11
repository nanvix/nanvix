// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use super::{
    to_interval,
    TimerClock,
    TimerNow,
    TimerTable,
};
use crate::pm::process::state::signal::SignalControl;
use ::core::time::Duration;
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    pm::{
        TimerEvent,
        TimerSpec,
        SIGEV_SIGNAL,
        SIGEV_THREAD,
        SIG_MAX,
        TIMER_MAX,
    },
    time::{
        SystemTime,
        NANOSECONDS_PER_SECOND,
    },
};

//==================================================================================================
// Helpers
//==================================================================================================

/// Builds a time of whole seconds.
fn seconds(seconds: u64) -> SystemTime {
    SystemTime::new(seconds, 0).unwrap_or(SystemTime::EPOCH)
}

/// Builds the current times of the timer clocks, in whole seconds.
fn now(realtime: u64, monotonic: u64) -> TimerNow {
    TimerNow::new(seconds(realtime), seconds(monotonic))
}

/// Builds a timer setting of whole seconds.
fn spec(interval: u64, value: u64) -> TimerSpec {
    TimerSpec {
        interval: seconds(interval),
        value: seconds(value),
    }
}

/// Builds a notification that posts signal `signo` with `value`.
fn signal_event(signo: usize, value: usize) -> TimerEvent {
    TimerEvent {
        notify: SIGEV_SIGNAL,
        signo: i32::try_from(signo).unwrap_or(i32::MAX),
        value,
    }
}

/// Reports whether a result is an error with code `code`.
fn fails_with<T>(result: Result<T, Error>, code: ErrorCode) -> bool {
    matches!(result, Err(error) if error.code == code)
}

//==================================================================================================
// Timer Table Tests
//==================================================================================================

///
/// # Description
///
/// Timers get the lowest free identifier, a full table rejects another timer, and the identifier of
/// a deleted timer is reused.
///
fn test_create_assigns_lowest_free_identifier() -> bool {
    let mut table: TimerTable = TimerTable::default();
    for expected in 1..=TIMER_MAX {
        match table.create(TimerClock::Monotonic, None) {
            Ok(id) if usize::try_from(id).ok() == Some(expected) => {},
            result => {
                error!("unexpected timer identifier (expected={expected}, result={result:?})");
                return false;
            },
        }
    }
    if !fails_with(table.create(TimerClock::Realtime, None), ErrorCode::TryAgain) {
        error!("a full timer table accepted another timer");
        return false;
    }
    if table.delete(5).is_err()
        || table.delete(5).is_ok()
        || table.create(TimerClock::Realtime, None).ok() != Some(5)
    {
        error!("the deletion or the reuse of a timer identifier failed");
        return false;
    }
    let past_end: u32 = u32::try_from(TIMER_MAX + 1).unwrap_or(u32::MAX);
    if table.delete(0).is_ok() || table.delete(past_end).is_ok() {
        error!("an invalid timer identifier was accepted");
        return false;
    }
    true
}

///
/// # Description
///
/// An unsupported notification method or an invalid signal is rejected, and no timer is created.
///
fn test_create_rejects_invalid_notification() -> bool {
    let mut table: TimerTable = TimerTable::default();
    let thread: TimerEvent = TimerEvent {
        notify: SIGEV_THREAD,
        signo: 0,
        value: 0,
    };
    let unknown: TimerEvent = TimerEvent {
        notify: -1,
        signo: 0,
        value: 0,
    };
    let negative: TimerEvent = TimerEvent {
        notify: SIGEV_SIGNAL,
        signo: -1,
        value: 0,
    };
    let events: [TimerEvent; 5] = [
        thread,
        unknown,
        negative,
        signal_event(0, 0),
        signal_event(SIG_MAX + 1, 0),
    ];
    for event in events.iter() {
        if !fails_with(table.create(TimerClock::Monotonic, Some(event)), ErrorCode::InvalidArgument)
        {
            error!("an invalid notification was accepted (event={event:?})");
            return false;
        }
    }
    if table.has_posix_timers() {
        error!("a rejected notification created a timer");
        return false;
    }
    true
}

///
/// # Description
///
/// A setting with an invalid number of nanoseconds, an expiration beyond the range of the clock, or
/// an identifier that names no timer is rejected, and leaves the timer unchanged.
///
fn test_set_rejects_invalid_setting() -> bool {
    let mut table: TimerTable = TimerTable::default();
    let Ok(id) = table.create(TimerClock::Monotonic, None) else {
        error!("failed to create a timer");
        return false;
    };
    // A setting copied from user space may carry any number of nanoseconds.
    if to_interval(1, NANOSECONDS_PER_SECOND).is_ok()
        || to_interval(1, NANOSECONDS_PER_SECOND - 1).ok()
            != Some(Duration::new(1, NANOSECONDS_PER_SECOND - 1))
    {
        error!("an invalid number of nanoseconds was accepted");
        return false;
    }
    let end: TimerNow = TimerNow::new(SystemTime::EPOCH, seconds(u64::MAX));
    if !fails_with(table.set(id, false, &spec(0, 1), &end), ErrorCode::InvalidArgument)
        || table.get(id, &end).ok() != Some(spec(0, 0))
    {
        error!("an expiration beyond the range of the clock was accepted");
        return false;
    }
    let unknown: u32 = id + 1;
    if !fails_with(table.set(unknown, false, &spec(0, 1), &end), ErrorCode::InvalidArgument)
        || !fails_with(table.get(unknown, &end), ErrorCode::InvalidArgument)
        || !fails_with(table.overrun(unknown), ErrorCode::InvalidArgument)
    {
        error!("an identifier that names no timer was accepted");
        return false;
    }
    true
}

//==================================================================================================
// Signal Control Tests
//==================================================================================================

///
/// # Description
///
/// A forked child gets neither the alarm nor the POSIX timers of its parent, and an image
/// replacement deletes the POSIX timers but keeps the alarm.
///
fn test_fork_and_exec_drop_posix_timers() -> bool {
    let mut control: SignalControl = SignalControl::default();
    let Ok(id) = control.timers_mut().create(TimerClock::Monotonic, None) else {
        error!("failed to create a timer");
        return false;
    };
    if control.set_alarm(5, SystemTime::EPOCH).is_err()
        || control
            .timers_mut()
            .set(id, false, &spec(0, 1), &now(0, 0))
            .is_err()
    {
        error!("failed to arm the timers");
        return false;
    }

    let child: SignalControl = control.inherited_for_fork();
    if child.timers().has_posix_timers() || child.timers().alarm().is_some() {
        error!("a forked child inherited timers");
        return false;
    }

    control.reset_for_exec();
    if control.timers().has_posix_timers()
        || control.timers().alarm() != Some(seconds(5))
        || !fails_with(control.timers().get(id, &now(0, 0)), ErrorCode::InvalidArgument)
    {
        error!("an image replacement did not delete only the POSIX timers");
        return false;
    }
    true
}

//==================================================================================================
// Test Aggregator
//==================================================================================================

///
/// # Description
///
/// Runs all in-kernel unit tests for the per-process timers.
///
/// # Returns
///
/// `true` if every test passed, `false` otherwise.
///
pub(crate) fn test() -> bool {
    let mut passed: bool = true;
    passed &= run_test!(test_create_assigns_lowest_free_identifier);
    passed &= run_test!(test_create_rejects_invalid_notification);
    passed &= run_test!(test_set_rejects_invalid_setting);
    passed &= run_test!(test_fork_and_exec_drop_posix_timers);
    passed
}
