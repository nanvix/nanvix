// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Tests the kernel call through which the C library waits for the notifications of the timers that
//! notify a thread (`SIGEV_THREAD`).
//!
//! Such a timer posts no signal: `timer_wait()` takes its notifications, and sleeps until one is
//! queued, or until the wait is ended or woken up. The timers below name `SIGUSR1`, whose default
//! action terminates the process, so that the test fails if the kernel posts it.

//==================================================================================================
// Imports
//==================================================================================================

use ::core::{
    ptr,
    sync::atomic::{
        AtomicBool,
        Ordering,
    },
    time::Duration,
};
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    kcall::{
        pm,
        sched,
        timer,
    },
    pm::{
        TimerEvent,
        TimerSpec,
        TimerWaitOutcome,
        CLOCK_MONOTONIC,
        SIGEV_THREAD,
        SIGUSR1,
    },
    time::SystemTime,
};
use ::sysapi::signal::sigval;

//==================================================================================================
// Constants
//==================================================================================================

/// Ordering used for all atomic operations.
const ORDER: Ordering = Ordering::SeqCst;

/// Period of the timer, in nanoseconds.
const PERIOD_NS: u32 = 10_000_000;

/// Time during which the notification of the timer awaits being taken, which spans several periods.
const OVERRUN_DELAY: Duration = Duration::from_millis(60);

/// Lowest overrun count that the expirations of [`OVERRUN_DELAY`] produce.
const MIN_OVERRUN: u32 = 2;

/// Value of the timer.
const VALUE: usize = 0x5157;

/// Number of times the main thread yields once the waiter is about to wait, so that it sleeps.
const SETTLE_YIELDS: usize = 8;

/// Exit status of a waiter whose wait was ended.
const WAIT_ENDED: usize = 0;

/// Exit status of a waiter whose wait was not ended.
const WAIT_FAILED: usize = 1;

/// Exit status of a waiter whose wait was woken up.
const WAIT_WOKEN: usize = 2;

//==================================================================================================
// Global Variables
//==================================================================================================

/// Set by the waiter once it is about to wait.
static WAITING: AtomicBool = AtomicBool::new(false);

/// Set by the main thread right before it wakes up the wait.
static WAKING: AtomicBool = AtomicBool::new(false);

//==================================================================================================
// Functions
//==================================================================================================

/// Builds an error that fails the test.
fn failure(reason: &'static str) -> Error {
    ::syslog::error!("timer_wait: {reason}");
    Error::new(ErrorCode::OperationNotPermitted, reason)
}

/// Takes a notification, and returns the identifier and the value of its timer, or `None` if the
/// wait was ended.
fn take() -> Result<Option<(u32, usize)>, Error> {
    let mut value: sigval = sigval {
        sival_ptr: ptr::null_mut(),
    };
    let timer_id: Option<u32> = match timer::__kcall_timer_wait(&mut value)? {
        TimerWaitOutcome::Notified(timer_id) => Some(timer_id),
        TimerWaitOutcome::Ended => None,
        TimerWaitOutcome::Woken => return Err(failure("the wait was woken up")),
    };
    // SAFETY: the kernel wrote the whole value, which spans the pointer member.
    Ok(timer_id.map(|timer_id| (timer_id, unsafe { value.sival_ptr }.addr())))
}

/// Waits once, and returns the outcome of the wait.
fn wait() -> Result<TimerWaitOutcome, Error> {
    let mut value: sigval = sigval {
        sival_ptr: ptr::null_mut(),
    };
    timer::__kcall_timer_wait(&mut value)
}

/// Waits for a notification, which no timer queues, until the main thread ends the wait.
extern "C" fn waiter(_arg: usize) -> usize {
    WAITING.store(true, ORDER);
    match take() {
        Ok(None) => WAIT_ENDED,
        outcome => {
            ::syslog::error!("timer_wait: the wait must end (outcome={outcome:?})");
            WAIT_FAILED
        },
    }
}

/// Waits for a notification, which no timer queues, until the main thread wakes up the wait.
extern "C" fn woken_waiter(_arg: usize) -> usize {
    WAITING.store(true, ORDER);
    match wait() {
        // A wake-up that the main thread did not raise yet was left pending.
        Ok(TimerWaitOutcome::Woken) if WAKING.load(ORDER) => WAIT_WOKEN,
        outcome => {
            ::syslog::error!("timer_wait: the wait must be woken up (outcome={outcome:?})");
            WAIT_FAILED
        },
    }
}

/// The notifications of a periodic timer carry the identifier and the value of the timer, and the
/// expirations that elapse while one awaits being taken count as overruns of the timer.
fn test_take_notifications() -> Result<(), Error> {
    let event: TimerEvent<sigval> = TimerEvent {
        notify: SIGEV_THREAD,
        signo: SIGUSR1 as i32,
        value: sigval {
            sival_ptr: ptr::without_provenance_mut(VALUE),
        },
    };
    let timer_id: u32 = timer::__kcall_timer_create(CLOCK_MONOTONIC, Some(&event))?;
    let period: SystemTime =
        SystemTime::new(0, PERIOD_NS).ok_or_else(|| failure("invalid timer period"))?;
    let setting: TimerSpec = TimerSpec {
        interval: period,
        value: period,
    };
    timer::__kcall_timer_settime(timer_id, 0, &setting, None)?;

    // The caller sleeps until the first expiration.
    let first: Option<(u32, usize)> = take()?;
    pm::__kcall_sleep(OVERRUN_DELAY, None)?;
    let second: Option<(u32, usize)> = take()?;
    let overrun: u32 = timer::__kcall_timer_getoverrun(timer_id)?;
    timer::__kcall_timer_delete(timer_id)?;
    if first != Some((timer_id, VALUE)) || second != Some((timer_id, VALUE)) {
        ::syslog::error!(
            "timer_wait: unexpected notifications (first={first:?}, second={second:?})"
        );
        return Err(failure("the notifications did not carry the timer"));
    }
    if overrun < MIN_OVERRUN {
        ::syslog::error!("timer_wait: too few overruns (overrun={overrun})");
        return Err(failure("the expirations did not count as overruns"));
    }
    Ok(())
}

/// Ending the wait stops the thread that waits, or else the next one that waits.
fn test_end_wait() -> Result<(), Error> {
    timer::__kcall_timer_end_wait()?;
    if take()?.is_some() {
        return Err(failure("the end of the wait did not stop the next wait"));
    }

    WAITING.store(false, ORDER);
    let status: usize = crate::signal_epoch::with_worker(waiter, 0, |_| {
        while !WAITING.load(ORDER) {
            sched::__kcall_sched_yield()?;
        }
        for _ in 0..SETTLE_YIELDS {
            sched::__kcall_sched_yield()?;
        }
        timer::__kcall_timer_end_wait()
    })?;
    if status != WAIT_ENDED {
        return Err(failure("the end of the wait did not stop the waiter"));
    }
    Ok(())
}

/// A wake-up of the wait comes after the notifications that the timers queued before it, wake-ups
/// that no wait reported yet count as one, and a wake-up wakes the thread that waits.
fn test_wake_wait() -> Result<(), Error> {
    let event: TimerEvent<sigval> = TimerEvent {
        notify: SIGEV_THREAD,
        signo: SIGUSR1 as i32,
        value: sigval {
            sival_ptr: ptr::without_provenance_mut(VALUE),
        },
    };
    let timer_id: u32 = timer::__kcall_timer_create(CLOCK_MONOTONIC, Some(&event))?;
    let setting: TimerSpec = TimerSpec {
        interval: SystemTime::EPOCH,
        value: SystemTime::new(0, PERIOD_NS).ok_or_else(|| failure("invalid timer period"))?,
    };
    timer::__kcall_timer_settime(timer_id, 0, &setting, None)?;

    // The timer expires before the wake-ups.
    pm::__kcall_sleep(OVERRUN_DELAY, None)?;
    timer::__kcall_timer_wake()?;
    timer::__kcall_timer_wake()?;
    let first: TimerWaitOutcome = wait()?;
    let second: TimerWaitOutcome = wait()?;
    timer::__kcall_timer_delete(timer_id)?;
    if first != TimerWaitOutcome::Notified(timer_id) || second != TimerWaitOutcome::Woken {
        ::syslog::error!("timer_wait: unexpected outcomes (first={first:?}, second={second:?})");
        return Err(failure("the wake-up did not come after the notification"));
    }

    // No wake-up is left pending, so the waiter sleeps until the main thread wakes it up.
    WAITING.store(false, ORDER);
    WAKING.store(false, ORDER);
    let status: usize = crate::signal_epoch::with_worker(woken_waiter, 0, |_| {
        while !WAITING.load(ORDER) {
            sched::__kcall_sched_yield()?;
        }
        for _ in 0..SETTLE_YIELDS {
            sched::__kcall_sched_yield()?;
        }
        WAKING.store(true, ORDER);
        timer::__kcall_timer_wake()
    })?;
    if status != WAIT_WOKEN {
        return Err(failure("the wake-up did not wake the waiter"));
    }
    Ok(())
}

/// Runs the tests of the wait for timer notifications.
pub fn run() -> Result<(), Error> {
    ::syslog::info!("timer_wait: starting");
    test_take_notifications()?;
    test_end_wait()?;
    test_wake_wait()?;
    ::syslog::info!("timer_wait: passed");
    Ok(())
}
