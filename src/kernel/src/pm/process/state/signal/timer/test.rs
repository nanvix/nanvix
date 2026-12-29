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
    WaitStep,
};
use crate::pm::process::state::signal::{
    SignalControl,
    SignalDisposition,
};
use ::core::time::Duration;
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    pm::{
        SigInfo,
        SigSet,
        ThreadIdentifier,
        TimerEvent,
        TimerSpec,
        SIGALRM,
        SIGEV_NONE,
        SIGEV_SIGNAL,
        SIGEV_THREAD,
        SIGUSR1,
        SIG_MAX,
        SI_TIMER,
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

/// Bit for signal `signum` (1-based) in a signal set.
fn bit(signum: usize) -> SigSet {
    1u64 << (signum - 1)
}

/// Builds a time of whole seconds.
fn seconds(seconds: u64) -> SystemTime {
    SystemTime::new(seconds, 0).unwrap_or(SystemTime::EPOCH)
}

/// Builds the current times of the timer clocks, in whole seconds, for a process that has consumed
/// no CPU time.
fn now(realtime: u64, monotonic: u64) -> TimerNow {
    now_with_cpu_time(realtime, monotonic, 0)
}

/// Builds the current times of the timer clocks, in whole seconds, for a process that has consumed
/// `cpu_time` seconds of CPU time.
fn now_with_cpu_time(realtime: u64, monotonic: u64, cpu_time: u64) -> TimerNow {
    TimerNow::new(seconds(realtime), seconds(monotonic), seconds(cpu_time))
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

/// Builds a notification of a thread with `value`. Its signal, which a caller need not set, is
/// `SIGUSR1`, so that a test notices if it is posted.
fn thread_event(value: usize) -> TimerEvent {
    TimerEvent {
        notify: SIGEV_THREAD,
        signo: i32::try_from(SIGUSR1).unwrap_or(i32::MAX),
        value,
    }
}

/// Reports whether a result is an error with code `code`.
fn fails_with<T>(result: Result<T, Error>, code: ErrorCode) -> bool {
    matches!(result, Err(error) if error.code == code)
}

/// Disposition query under which no signal is ignored.
fn none_ignored(_signum: usize) -> bool {
    false
}

/// Builds the information about the notification of a timer of signal `signum` with `value`.
fn timer_info(signum: usize, value: u64) -> SigInfo {
    SigInfo {
        signo: u32::try_from(signum).unwrap_or_default(),
        code: SI_TIMER,
        value,
        ..SigInfo::default()
    }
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
    let events: [TimerEvent; 4] = [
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
/// The default notification posts `SIGALRM` with the identifier of the timer as its value.
///
fn test_default_notification_posts_sigalrm() -> bool {
    let mut table: TimerTable = TimerTable::default();
    let Ok(id) = table.create(TimerClock::Realtime, None) else {
        error!("failed to create a timer");
        return false;
    };
    if table.set(id, true, &spec(0, 500), &now(1000, 10)).is_err()
        || table.expire(&now(1000, 10), 0, none_ignored) != bit(SIGALRM)
        || table.take_notification(SIGALRM) != (usize::try_from(id).ok(), false)
    {
        error!("the default notification did not post SIGALRM with the identifier of the timer");
        return false;
    }
    true
}

///
/// # Description
///
/// A timer set relative to the current time runs on the monotonic clock: it keeps its remaining
/// time when the wall clock jumps forward, fires once, and the delivery of its signal reports its
/// value.
///
fn test_relative_timer_keeps_remaining_time() -> bool {
    let mut table: TimerTable = TimerTable::default();
    let Ok(id) = table.create(TimerClock::Realtime, Some(&signal_event(SIGUSR1, 0x1234))) else {
        error!("failed to create a timer");
        return false;
    };
    if table.set(id, false, &spec(0, 10), &now(1000, 100)).ok() != Some(spec(0, 0)) {
        error!("failed to arm a disarmed timer");
        return false;
    }

    // A snapshot restore moves the wall clock forward, but not the monotonic clock.
    let restored: TimerNow = now(5000, 104);
    if table.expire(&restored, 0, none_ignored) != 0
        || table.get(id, &restored).ok() != Some(spec(0, 6))
    {
        error!("a relative timer did not keep its remaining time across a wall-clock jump");
        return false;
    }

    let due: TimerNow = now(5006, 110);
    if table.expire(&due, 0, none_ignored) != bit(SIGUSR1)
        || table.expire(&due, bit(SIGUSR1), none_ignored) != 0
        || table.get(id, &due).ok() != Some(spec(0, 0))
    {
        error!("a one-shot timer did not fire exactly once");
        return false;
    }
    if table.pending_signals() != bit(SIGUSR1)
        || table.take_notification(SIGUSR1) != (Some(0x1234), false)
        || table.take_notification(SIGUSR1) != (None, false)
        || table.pending_signals() != 0
        || table.overrun(id).ok() != Some(0)
    {
        error!("the delivery of a timer signal was not attributed to its timer");
        return false;
    }
    true
}

///
/// # Description
///
/// A timer set to an absolute time compares it against its own clock: the wall clock for a
/// `CLOCK_REALTIME` timer and the monotonic clock for a `CLOCK_MONOTONIC` timer. A timer without
/// notification posts nothing.
///
fn test_absolute_timers_use_their_clock() -> bool {
    let mut table: TimerTable = TimerTable::default();
    let silent: TimerEvent = TimerEvent {
        notify: SIGEV_NONE,
        signo: 0,
        value: 0,
    };
    let (Ok(realtime), Ok(monotonic)) = (
        table.create(TimerClock::Realtime, Some(&silent)),
        table.create(TimerClock::Monotonic, Some(&silent)),
    ) else {
        error!("failed to create timers");
        return false;
    };
    let start: TimerNow = now(1000, 100);
    if table.set(realtime, true, &spec(0, 1010), &start).is_err()
        || table.set(monotonic, true, &spec(0, 110), &start).is_err()
        || table.get(realtime, &start).ok() != Some(spec(0, 10))
        || table.get(monotonic, &start).ok() != Some(spec(0, 10))
    {
        error!("failed to arm timers at absolute times");
        return false;
    }

    let restored: TimerNow = now(5000, 102);
    if table.expire(&restored, 0, none_ignored) != 0 || table.pending_signals() != 0 {
        error!("a timer without notification posted a signal");
        return false;
    }
    if table.get(realtime, &restored).ok() != Some(spec(0, 0))
        || table.get(monotonic, &restored).ok() != Some(spec(0, 8))
    {
        error!("an absolute timer was not measured against its own clock");
        return false;
    }
    true
}

///
/// # Description
///
/// A timer of the CPU-time clock of the process expires once the process has consumed its value of
/// CPU time, whether the value is relative to the CPU time consumed so far or an absolute CPU time,
/// whatever the other clocks do, and a periodic one reloads with its interval of CPU time.
///
fn test_cpu_time_timers_measure_cpu_time() -> bool {
    let mut table: TimerTable = TimerTable::default();
    let Ok(id) = table.create(TimerClock::ProcessCpuTime, Some(&signal_event(SIGUSR1, 3))) else {
        error!("failed to create a timer");
        return false;
    };

    // Five seconds of CPU time after the two that the process has consumed. The wall clock and the
    // monotonic clock advance while the process sleeps, but its CPU time does not.
    let asleep: TimerNow = now_with_cpu_time(9000, 900, 6);
    if table
        .set(id, false, &spec(0, 5), &now_with_cpu_time(1000, 100, 2))
        .is_err()
        || table.expire(&asleep, 0, none_ignored) != 0
        || table.get(id, &asleep).ok() != Some(spec(0, 1))
    {
        error!("a relative CPU-time timer did not measure the CPU time of the process");
        return false;
    }
    if table.expire(&now_with_cpu_time(9000, 900, 7), 0, none_ignored) != bit(SIGUSR1)
        || table.take_notification(SIGUSR1) != (Some(3), false)
    {
        error!("a relative CPU-time timer did not expire once its CPU time was consumed");
        return false;
    }

    // At ten seconds of CPU time, and then every two seconds of CPU time: 10 and 12 elapse by 13.
    let late: TimerNow = now_with_cpu_time(9500, 950, 13);
    if table
        .set(id, true, &spec(2, 10), &now_with_cpu_time(9000, 900, 7))
        .is_err()
        || table.get(id, &now_with_cpu_time(9500, 950, 8)).ok() != Some(spec(2, 2))
        || table.expire(&late, 0, none_ignored) != bit(SIGUSR1)
        || table.get(id, &late).ok() != Some(spec(2, 1))
        || table.take_notification(SIGUSR1) != (Some(3), false)
        || table.overrun(id).ok() != Some(1)
    {
        error!("a periodic CPU-time timer set to an absolute time did not measure CPU time");
        return false;
    }
    true
}

///
/// # Description
///
/// A periodic timer reloads with its interval, and the expirations that elapse while its
/// notification awaits delivery count as overruns, which the delivery records.
///
fn test_periodic_timer_counts_overruns() -> bool {
    let mut table: TimerTable = TimerTable::default();
    let Ok(id) = table.create(TimerClock::Monotonic, Some(&signal_event(SIGUSR1, 7))) else {
        error!("failed to create a timer");
        return false;
    };
    if table.set(id, false, &spec(2, 5), &now(0, 100)).is_err() {
        error!("failed to arm a periodic timer");
        return false;
    }

    // The first expiration, at 105, queues a notification; the next ones, at 107 and 109, overrun.
    if table.expire(&now(0, 105), 0, none_ignored) != bit(SIGUSR1)
        || table.expire(&now(0, 109), bit(SIGUSR1), none_ignored) != bit(SIGUSR1)
        || table.get(id, &now(0, 109)).ok() != Some(spec(2, 2))
    {
        error!("a periodic timer did not reload with its interval");
        return false;
    }
    if table.take_notification(SIGUSR1) != (Some(7), false) || table.overrun(id).ok() != Some(2) {
        error!("the overruns of a periodic timer were not recorded at delivery");
        return false;
    }

    // Once the notification is delivered, a late expiration queues another one, with the missed
    // expirations as overruns: 111, 113, and 115 elapse.
    if table.expire(&now(0, 115), 0, none_ignored) != bit(SIGUSR1)
        || table.take_notification(SIGUSR1) != (Some(7), false)
        || table.overrun(id).ok() != Some(2)
    {
        error!("a late periodic expiration did not count the missed expirations");
        return false;
    }
    true
}

///
/// # Description
///
/// Timers that share a signal queue a notification each, which are delivered oldest first, after an
/// instance of another source that was pending before them, and each timer counts its own
/// overruns.
///
fn test_timers_share_signal() -> bool {
    let mut table: TimerTable = TimerTable::default();
    let (Ok(first), Ok(second)) = (
        table.create(TimerClock::Monotonic, Some(&signal_event(SIGUSR1, 1))),
        table.create(TimerClock::Monotonic, Some(&signal_event(SIGUSR1, 2))),
    ) else {
        error!("failed to create timers");
        return false;
    };

    // The second timer expires first, at 1, and the first one, periodic, at 2 and 3.
    if table.set(first, false, &spec(1, 2), &now(0, 0)).is_err()
        || table.set(second, false, &spec(0, 1), &now(0, 0)).is_err()
        || table.expire(&now(0, 1), 0, none_ignored) != bit(SIGUSR1)
        || table.expire(&now(0, 3), bit(SIGUSR1), none_ignored) != bit(SIGUSR1)
    {
        error!("failed to expire timers that share a signal");
        return false;
    }
    if table.take_notification(SIGUSR1) != (Some(2), true)
        || table.take_notification(SIGUSR1) != (Some(1), false)
        || table.overrun(first).ok() != Some(1)
        || table.overrun(second).ok() != Some(0)
    {
        error!("the notifications of timers that share a signal were not delivered oldest first");
        return false;
    }

    // An instance that another source posted before the next notification is delivered first.
    if table.expire(&now(0, 4), bit(SIGUSR1), none_ignored) != bit(SIGUSR1)
        || table.take_notification(SIGUSR1) != (None, true)
        || table.take_notification(SIGUSR1) != (Some(1), false)
    {
        error!("a notification was delivered before an older instance of its signal");
        return false;
    }
    true
}

///
/// # Description
///
/// Disarming a timer returns its previous setting, keeps its interval as its reload value, and
/// stops its expirations. A timer whose signal is ignored still generates it, but queues no
/// notification.
///
fn test_disarm_and_ignored_signal() -> bool {
    let mut table: TimerTable = TimerTable::default();
    let Ok(id) = table.create(TimerClock::Monotonic, Some(&signal_event(SIGUSR1, 0))) else {
        error!("failed to create a timer");
        return false;
    };
    if table.set(id, false, &spec(1, 3), &now(0, 10)).is_err()
        || table.set(id, false, &spec(1, 0), &now(0, 11)).ok() != Some(spec(1, 2))
        || table.get(id, &now(0, 20)).ok() != Some(spec(1, 0))
        || table.expire(&now(0, 20), 0, none_ignored) != 0
    {
        error!("disarming a timer failed");
        return false;
    }
    if table.set(id, false, &spec(0, 1), &now(0, 20)).is_err()
        || table.expire(&now(0, 21), 0, |_| true) != bit(SIGUSR1)
        || table.pending_signals() != 0
        || table.get(id, &now(0, 21)).ok() != Some(spec(0, 0))
    {
        error!("a timer queued a notification of an ignored signal");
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
    let end: TimerNow = TimerNow::new(SystemTime::EPOCH, seconds(u64::MAX), SystemTime::EPOCH);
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

///
/// # Description
///
/// Timers that notify a thread generate no signal. Their notifications are taken oldest first, with
/// the identifier and the value of their timer, and each timer counts its own overruns, which
/// taking its notification records.
///
fn test_thread_notifications_post_no_signal() -> bool {
    let mut table: TimerTable = TimerTable::default();
    let waiter: ThreadIdentifier = ThreadIdentifier::from(7);
    let (Ok(first), Ok(second)) = (
        table.create(TimerClock::Monotonic, Some(&thread_event(1))),
        table.create(TimerClock::Monotonic, Some(&thread_event(2))),
    ) else {
        error!("failed to create timers that notify a thread");
        return false;
    };

    // The second timer expires first, at 1, and the first one, periodic, at 2 and 3.
    if table.set(first, false, &spec(1, 2), &now(0, 0)).is_err()
        || table.set(second, false, &spec(0, 1), &now(0, 0)).is_err()
        || table.expire(&now(0, 1), 0, none_ignored) != 0
        || table.expire(&now(0, 3), 0, none_ignored) != 0
        || table.pending_signals() != 0
        || table.take_notification(SIGUSR1) != (None, false)
    {
        error!("a timer that notifies a thread generated a signal");
        return false;
    }
    let taken: [Option<WaitStep>; 3] =
        ::core::array::from_fn(|_| table.wait_for_notification(waiter).ok());
    let expected: [Option<WaitStep>; 3] = [
        Some(WaitStep::Notified {
            id: second,
            value: 2,
        }),
        Some(WaitStep::Notified {
            id: first,
            value: 1,
        }),
        Some(WaitStep::Sleep),
    ];
    if taken != expected
        || table.overrun(first).ok() != Some(1)
        || table.overrun(second).ok() != Some(0)
        || table.notified_waiter().is_some()
    {
        error!("the notifications of timers that notify a thread were mistaken (taken={taken:?})");
        return false;
    }
    true
}

///
/// # Description
///
/// A single thread waits for the notifications of the timers that notify a thread, and must be woken
/// once one of them queues a notification. Ending the wait stops the waiter, or else the next thread
/// that waits, before it takes the notifications, which stay queued. Deleting a timer discards its
/// notification.
///
fn test_thread_notification_wait() -> bool {
    let mut table: TimerTable = TimerTable::default();
    let waiter: ThreadIdentifier = ThreadIdentifier::from(7);
    let other: ThreadIdentifier = ThreadIdentifier::from(8);
    let Ok(id) = table.create(TimerClock::Monotonic, Some(&thread_event(5))) else {
        error!("failed to create a timer that notifies a thread");
        return false;
    };
    if table.wait_for_notification(waiter).ok() != Some(WaitStep::Sleep)
        || !fails_with(table.wait_for_notification(other), ErrorCode::ResourceBusy)
        || table.notified_waiter().is_some()
        || table.set(id, false, &spec(0, 1), &now(0, 0)).is_err()
        || table.expire(&now(0, 1), 0, none_ignored) != 0
        || table.notified_waiter() != Some(waiter)
    {
        error!("the waiter of a queued notification was mistaken");
        return false;
    }

    // The end of the wait comes before the queued notification, which stays queued.
    if table.end_wait() != Some(waiter)
        || table.wait_for_notification(waiter).ok() != Some(WaitStep::Ended)
        || table.wait_for_notification(waiter).ok() != Some(WaitStep::Notified { id, value: 5 })
    {
        error!("the end of the wait did not come before the queued notification");
        return false;
    }

    // Ending the wait while no thread waits stops the next thread that waits.
    table.stop_waiting(waiter);
    if table.end_wait().is_some()
        || table.wait_for_notification(other).ok() != Some(WaitStep::Ended)
        || table.wait_for_notification(other).ok() != Some(WaitStep::Sleep)
    {
        error!("the end of the wait did not stop the next thread that waits");
        return false;
    }

    // Deleting a timer discards its notification.
    if table.set(id, false, &spec(0, 1), &now(0, 1)).is_err()
        || table.expire(&now(0, 2), 0, none_ignored) != 0
        || table.delete(id).is_err()
        || table.notified_waiter().is_some()
        || table.wait_for_notification(other).ok() != Some(WaitStep::Sleep)
    {
        error!("deleting a timer kept its notification");
        return false;
    }
    true
}

///
/// # Description
///
/// Waking up the wait for the notifications of the timers that notify a thread wakes the waiter, or
/// else the next thread that waits, which reports the wake-up after the end of the wait, in its
/// turn with these notifications, oldest first, so that neither delays the other. Wake-ups that no
/// wait reported yet count as one, and neither a forked child nor a replaced image inherits them.
///
fn test_thread_notification_wake() -> bool {
    let mut table: TimerTable = TimerTable::default();
    let waiter: ThreadIdentifier = ThreadIdentifier::from(7);
    if table.wake_wait().is_some()
        || table.wake_wait().is_some()
        || table.wait_for_notification(waiter).ok() != Some(WaitStep::Woken)
        || table.wait_for_notification(waiter).ok() != Some(WaitStep::Sleep)
        || table.notified_waiter().is_some()
        || table.wake_wait() != Some(waiter)
        || table.notified_waiter() != Some(waiter)
    {
        error!("a wake-up of the wait was mistaken");
        return false;
    }
    table.stop_waiting(waiter);

    // The pending wake-up, which came before the timer, comes before its expiration at 1, a wake-up
    // before the expiration at 2, and the expiration at 3 before a wake-up.
    let Ok(id) = table.create(TimerClock::Monotonic, Some(&thread_event(5))) else {
        error!("failed to create a timer that notifies a thread");
        return false;
    };
    let notified: Option<WaitStep> = Some(WaitStep::Notified { id, value: 5 });
    if table.set(id, false, &spec(1, 1), &now(0, 0)).is_err()
        || table.end_wait().is_some()
        || table.expire(&now(0, 1), 0, none_ignored) != 0
        || table.wait_for_notification(waiter).ok() != Some(WaitStep::Ended)
        || table.wait_for_notification(waiter).ok() != Some(WaitStep::Woken)
        || table.wait_for_notification(waiter).ok() != notified
        || table.wake_wait().is_some()
        || table.expire(&now(0, 2), 0, none_ignored) != 0
        || table.wait_for_notification(waiter).ok() != Some(WaitStep::Woken)
        || table.wait_for_notification(waiter).ok() != notified
        || table.expire(&now(0, 3), 0, none_ignored) != 0
        || table.wake_wait().is_some()
        || table.wait_for_notification(waiter).ok() != notified
        || table.wait_for_notification(waiter).ok() != Some(WaitStep::Woken)
        || table.wait_for_notification(waiter).ok() != Some(WaitStep::Sleep)
    {
        error!("the wake-ups and the notifications of a timer did not take turns");
        return false;
    }

    let mut control: SignalControl = SignalControl::default();
    if control.timers_mut().wake_wait().is_some() {
        error!("a wake-up reported a waiter while none waits");
        return false;
    }
    let mut child: SignalControl = control.inherited_for_fork();
    control.reset_for_exec();
    for signals in [&mut child, &mut control] {
        if signals.timers_mut().wait_for_notification(waiter).ok() != Some(WaitStep::Sleep) {
            error!("a forked child or a replaced image inherited a wake-up");
            return false;
        }
    }
    true
}

//==================================================================================================
// Signal Control Tests
//==================================================================================================

///
/// # Description
///
/// The signal of the notifications of POSIX timers stays pending until the last of them is
/// delivered. Discarding the pending signal, or ignoring it, discards the notifications, so that an
/// instance posted later does not report the value of a timer.
///
fn test_signal_control_queues_notifications() -> bool {
    let mut control: SignalControl = SignalControl::default();
    let timers: &mut TimerTable = control.timers_mut();
    let (Ok(first), Ok(second)) = (
        timers.create(TimerClock::Monotonic, Some(&signal_event(SIGUSR1, 1))),
        timers.create(TimerClock::Monotonic, Some(&signal_event(SIGUSR1, 2))),
    ) else {
        error!("failed to create timers");
        return false;
    };
    if timers.set(first, true, &spec(0, 1), &now(0, 0)).is_err()
        || timers.set(second, true, &spec(0, 1), &now(0, 0)).is_err()
        || control.expire_posix_timers(&now(0, 1), 0) != 0
        || control.take_pending(SIGUSR1) != timer_info(SIGUSR1, 1)
        || control.pending() != bit(SIGUSR1)
        || control.take_pending(SIGUSR1) != timer_info(SIGUSR1, 2)
        || control.pending() != 0
    {
        error!("the signal of timer notifications did not stay pending until the last delivery");
        return false;
    }

    for ignore in [false, true] {
        if control
            .timers_mut()
            .set(first, true, &spec(0, 2), &now(0, 1))
            .is_err()
            || control.expire_posix_timers(&now(0, 2), 0) != 0
            || control.pending() != bit(SIGUSR1)
        {
            error!("failed to queue a timer notification");
            return false;
        }
        if ignore {
            control.set_disposition(SIGUSR1, SignalDisposition::Ignore);
            control.set_disposition(SIGUSR1, SignalDisposition::Default);
        } else {
            control.clear_pending(SIGUSR1);
        }
        control.post(SIGUSR1);
        if control.take_pending(SIGUSR1).code == SI_TIMER || control.pending() != 0 {
            error!("a discarded timer notification was delivered (ignore={ignore})");
            return false;
        }
    }
    true
}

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

///
/// # Description
///
/// Neither a forked child nor a replaced image inherits the waiter for the notifications of the
/// timers that notify a thread, nor the end of its wait.
///
fn test_fork_and_exec_reset_timer_wait() -> bool {
    let mut control: SignalControl = SignalControl::default();
    let waiter: ThreadIdentifier = ThreadIdentifier::from(7);
    if control.timers_mut().wait_for_notification(waiter).ok() != Some(WaitStep::Sleep)
        || control.timers_mut().end_wait() != Some(waiter)
    {
        error!("failed to end a wait");
        return false;
    }
    let mut child: SignalControl = control.inherited_for_fork();
    control.reset_for_exec();
    // Another thread waits, so that a waiter that stayed recorded makes its wait fail with `EBUSY`.
    let other: ThreadIdentifier = ThreadIdentifier::from(8);
    for signals in [&mut child, &mut control] {
        if signals.timers().notified_waiter().is_some()
            || signals.timers_mut().wait_for_notification(other).ok() != Some(WaitStep::Sleep)
        {
            error!("a forked child or a replaced image inherited a wait");
            return false;
        }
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
    passed &= run_test!(test_default_notification_posts_sigalrm);
    passed &= run_test!(test_relative_timer_keeps_remaining_time);
    passed &= run_test!(test_absolute_timers_use_their_clock);
    passed &= run_test!(test_cpu_time_timers_measure_cpu_time);
    passed &= run_test!(test_periodic_timer_counts_overruns);
    passed &= run_test!(test_timers_share_signal);
    passed &= run_test!(test_disarm_and_ignored_signal);
    passed &= run_test!(test_set_rejects_invalid_setting);
    passed &= run_test!(test_thread_notifications_post_no_signal);
    passed &= run_test!(test_thread_notification_wait);
    passed &= run_test!(test_thread_notification_wake);
    passed &= run_test!(test_signal_control_queues_notifications);
    passed &= run_test!(test_fork_and_exec_drop_posix_timers);
    passed &= run_test!(test_fork_and_exec_reset_timer_wait);
    passed
}
