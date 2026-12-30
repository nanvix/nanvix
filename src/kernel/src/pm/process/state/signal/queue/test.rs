// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::pm::process::state::signal::{
    SignalControl,
    SignalDisposition,
    TimerClock,
    TimerNow,
};
use ::sys::{
    error::ErrorCode,
    pm::{
        SigInfo,
        SigSet,
        TimerEvent,
        TimerSpec,
        SIGEV_SIGNAL,
        SIGQUEUE_MAX,
        SIGRTMIN,
        SIGUSR1,
        SI_QUEUE,
        SI_TIMER,
        SI_USER,
    },
    time::SystemTime,
};

//==================================================================================================
// Helpers
//==================================================================================================

/// Process that sends the queued signals of the tests.
const SENDER: i32 = 7;

/// Bit for signal `signum` (1-based) in a signal set.
fn bit(signum: usize) -> SigSet {
    1u64 << (signum - 1)
}

/// Builds the information about an instance of signal `signum` that `sigqueue()` sent with `value`.
fn queued(signum: usize, value: u64) -> SigInfo {
    SigInfo {
        signo: u32::try_from(signum).unwrap_or_default(),
        code: SI_QUEUE,
        value,
        pid: SENDER,
        uid: 0,
    }
}

/// Builds the information about an instance of signal `signum` posted with `code` and `value`, but
/// without sender.
fn anonymous(signum: usize, code: i32, value: u64) -> SigInfo {
    SigInfo {
        signo: u32::try_from(signum).unwrap_or_default(),
        code,
        value,
        ..SigInfo::default()
    }
}

/// Builds the current times of the timer clocks, in whole seconds of the monotonic clock.
fn now(seconds: u64) -> TimerNow {
    let time: SystemTime = SystemTime::new(seconds, 0).unwrap_or(SystemTime::EPOCH);
    TimerNow::new(time, time, SystemTime::EPOCH)
}

/// Creates a POSIX timer of `control` that posts `signum` with `value`, and expires it at once.
fn expire_timer(control: &mut SignalControl, signum: usize, value: usize) -> Option<u32> {
    let event: TimerEvent = TimerEvent {
        notify: SIGEV_SIGNAL,
        signo: i32::try_from(signum).ok()?,
        value,
    };
    let setting: TimerSpec = TimerSpec {
        interval: SystemTime::EPOCH,
        value: SystemTime::new(1, 0)?,
    };
    let id: u32 = control
        .timers_mut()
        .create(TimerClock::Monotonic, Some(&event))
        .ok()?;
    control
        .timers_mut()
        .set(id, false, &setting, &now(0))
        .ok()?;
    control.expire_posix_timers(&now(1), 0);
    Some(id)
}

/// Reports whether posting an instance fails because it cannot be queued.
fn refused(control: &mut SignalControl, info: SigInfo) -> bool {
    matches!(control.post_info(info, true), Err(error) if error.code == ErrorCode::TryAgain)
}

//==================================================================================================
// Signal Control Tests
//==================================================================================================

///
/// # Description
///
/// A realtime signal queues each of its instances, which report their information in the order in
/// which they were generated, and stays pending until the last of them is taken. A standard signal
/// keeps the information of its first pending instance, with which later instances coalesce.
///
fn test_realtime_signals_queue_instances() -> bool {
    let mut control: SignalControl = SignalControl::default();
    for info in [
        queued(SIGRTMIN, 1),
        queued(SIGRTMIN, 2),
        queued(SIGUSR1, 3),
        queued(SIGUSR1, 4),
    ] {
        if let Err(error) = control.post_info(info, true) {
            error!("failed to post a signal (info={info:?}, error={error:?})");
            return false;
        }
    }
    if control.take_pending(SIGRTMIN) != queued(SIGRTMIN, 1)
        || control.pending() != bit(SIGRTMIN) | bit(SIGUSR1)
        || control.take_pending(SIGRTMIN) != queued(SIGRTMIN, 2)
        || control.take_pending(SIGUSR1) != queued(SIGUSR1, 3)
        || control.pending() != 0
    {
        error!("the instances of the signals were not queued as expected");
        return false;
    }
    true
}

///
/// # Description
///
/// The instances of a signal are taken in the order in which they were generated, whatever their
/// sources: an instance posted without information, which is the oldest, as the later ones coalesce
/// with it, then the queued instances and the notifications of the POSIX timers in turn.
///
fn test_instances_follow_generation_order() -> bool {
    let mut control: SignalControl = SignalControl::default();
    control.post(SIGRTMIN);
    if control.post_info(queued(SIGRTMIN, 1), true).is_err()
        || expire_timer(&mut control, SIGRTMIN, 9).is_none()
        || control.post_info(queued(SIGRTMIN, 2), true).is_err()
    {
        error!("failed to generate the instances of a signal");
        return false;
    }
    let expected: [SigInfo; 4] = [
        anonymous(SIGRTMIN, SI_USER, 0),
        queued(SIGRTMIN, 1),
        anonymous(SIGRTMIN, SI_TIMER, 9),
        queued(SIGRTMIN, 2),
    ];
    for (step, expected) in expected.into_iter().enumerate() {
        let taken: SigInfo = control.take_pending(SIGRTMIN);
        if taken != expected || (control.pending() == 0) != (step == 3) {
            error!("unexpected instance (step={step}, taken={taken:?}, expected={expected:?})");
            return false;
        }
    }
    true
}

///
/// # Description
///
/// The notification of a POSIX timer that awaits delivery stays pending, with its information and
/// its place in order, once the timer is deleted or the process replaces its image. An instance
/// posted without information later still precedes the notification of another timer.
///
fn test_deleted_timers_keep_notifications() -> bool {
    let mut control: SignalControl = SignalControl::default();
    let posted: bool = control.post_info(queued(SIGRTMIN, 1), true).is_ok();
    let Some(id) = expire_timer(&mut control, SIGRTMIN, 9) else {
        error!("failed to expire a timer");
        return false;
    };
    if !posted
        || control.post_info(queued(SIGRTMIN, 2), true).is_err()
        || control.delete_timer(id).is_err()
        || control.take_pending(SIGRTMIN) != queued(SIGRTMIN, 1)
        || control.take_pending(SIGRTMIN) != anonymous(SIGRTMIN, SI_TIMER, 9)
        || control.take_pending(SIGRTMIN) != queued(SIGRTMIN, 2)
    {
        error!("the notification of a deleted timer did not keep its place");
        return false;
    }
    control.post(SIGRTMIN);
    if expire_timer(&mut control, SIGRTMIN, 11).is_none()
        || control.take_pending(SIGRTMIN) != anonymous(SIGRTMIN, SI_USER, 0)
        || control.take_pending(SIGRTMIN) != anonymous(SIGRTMIN, SI_TIMER, 11)
        || expire_timer(&mut control, SIGRTMIN, 13).is_none()
    {
        error!("an instance without information took the notification of a timer");
        return false;
    }
    control.reset_for_exec();
    if control.timers().has_posix_timers()
        || control.take_pending(SIGRTMIN) != anonymous(SIGRTMIN, SI_TIMER, 13)
        || control.pending() != 0
    {
        error!("replacing the image of the process dropped a timer notification");
        return false;
    }
    true
}

///
/// # Description
///
/// Once the queue of a process is full, an instance of a realtime signal that must be queued fails,
/// while one that may lose its information, or one of a standard signal, is posted without it, and
/// the notification of a deleted timer stays behind the older instances of its signal. Discarding
/// or ignoring a signal discards its queued instances, and a forked child inherits none.
///
fn test_full_queue_and_discards() -> bool {
    let mut control: SignalControl = SignalControl::default();
    for value in 0..SIGQUEUE_MAX as u64 {
        if control.post_info(queued(SIGRTMIN, value), true).is_err() {
            error!("the queue refused an instance (value={value})");
            return false;
        }
    }
    if !refused(&mut control, queued(SIGRTMIN, 0))
        || control.post_info(queued(SIGRTMIN + 1, 0), false).is_err()
        || control.post_info(queued(SIGUSR1, 0), true).is_err()
        || control.take_pending(SIGRTMIN + 1) != anonymous(SIGRTMIN + 1, SI_USER, 0)
        || control.take_pending(SIGUSR1) != anonymous(SIGUSR1, SI_USER, 0)
    {
        error!("a full queue did not refuse or strip the instances as expected");
        return false;
    }
    // The notification of a deleted timer then coalesces with the older instances of its signal
    // rather than precede them, or stays pending without information if it is alone.
    let deleted: Option<u32> = expire_timer(&mut control, SIGRTMIN, 9);
    let alone: Option<u32> = expire_timer(&mut control, SIGRTMIN + 2, 9);
    if deleted.is_none_or(|id| control.delete_timer(id).is_err())
        || alone.is_none_or(|id| control.delete_timer(id).is_err())
        || control.take_pending(SIGRTMIN + 2) != anonymous(SIGRTMIN + 2, SI_USER, 0)
        || control.take_pending(SIGRTMIN) != queued(SIGRTMIN, 0)
        || control.post_info(queued(SIGRTMIN, 0), true).is_err()
        || expire_timer(&mut control, SIGRTMIN, 9).is_none()
        || control.reset_for_exec() != 0
        || control.take_pending(SIGRTMIN) != queued(SIGRTMIN, 1)
    {
        error!("the notification of a deleted timer preceded older instances");
        return false;
    }

    let child: SignalControl = control.inherited_for_fork();
    control.clear_pending(SIGRTMIN);
    if child.pending() != 0
        || control.pending() != 0
        || control.post_info(queued(SIGRTMIN, 1), true).is_err()
    {
        error!("discarding a signal did not discard its queued instances");
        return false;
    }
    control.set_disposition(SIGRTMIN, SignalDisposition::Ignore);
    control.set_disposition(SIGRTMIN, SignalDisposition::Default);
    control.post(SIGRTMIN);
    if control.take_pending(SIGRTMIN) != anonymous(SIGRTMIN, SI_USER, 0) || control.pending() != 0 {
        error!("ignoring a signal did not discard its queued instances");
        return false;
    }
    true
}

//==================================================================================================
// Public Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Runs all in-kernel unit tests for the signal queue.
///
/// # Returns
///
/// `true` if every test passed, `false` otherwise.
///
pub(crate) fn test() -> bool {
    let mut passed: bool = true;
    passed &= run_test!(test_realtime_signals_queue_instances);
    passed &= run_test!(test_instances_follow_generation_order);
    passed &= run_test!(test_deleted_timers_keep_notifications);
    passed &= run_test!(test_full_queue_and_discards);
    passed
}
