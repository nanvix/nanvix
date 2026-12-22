// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//!
//! # Per-Process Timers
//!
//! The timer table of a process holds the one-shot `SIGALRM` timer of `alarm()` and up to
//! [`TIMER_MAX`] POSIX timers created by `timer_create()`. The process manager expires the due
//! timers at scheduling points, so an expiration is noticed up to one scheduling quantum late.
//!
//! A POSIX timer set to an interval relative to the current time, or to a time of the monotonic
//! clock, runs on the monotonic clock, which a snapshot restore preserves: it keeps its remaining
//! time when the wall clock jumps forward. A timer set to a time of the wall clock compares that
//! time against the wall clock. The `alarm()` timer runs on the wall clock.
//!
//! A POSIX timer of the CPU-time clock of the process measures the CPU time that the threads of the
//! process consume, which advances only while one of them runs. The process manager charges that
//! time when a thread leaves the processor, and expires the timer then, so the timer too is noticed
//! up to one scheduling quantum late.
//!
//! A POSIX timer queues at most one notification: while it awaits delivery, further expirations of
//! the timer count as overruns. The notifications of timers that share a signal are delivered in
//! turn, oldest first, and the signal stays pending until the last of them is delivered. The
//! delivery of a notification reports the value of its timer.
//!

//==================================================================================================
// Modules
//==================================================================================================

#[cfg(feature = "test")]
mod test;

//==================================================================================================
// Imports
//==================================================================================================

use ::alloc::boxed::Box;
use ::core::time::Duration;
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    pm::{
        SigSet,
        TimerEvent,
        TimerSpec,
        DELAYTIMER_MAX,
        SIGALRM,
        SIGEV_NONE,
        SIGEV_SIGNAL,
        SIG_MAX,
        TIMER_MAX,
    },
    time::{
        SystemTime,
        NANOSECONDS_PER_SECOND,
    },
};

//==================================================================================================
// Exports
//==================================================================================================

#[cfg(feature = "test")]
pub(crate) use test::test;

//==================================================================================================
// Constants
//==================================================================================================

/// Largest overrun count of a timer.
const OVERRUN_MAX: u32 = DELAYTIMER_MAX.unsigned_abs();

//==================================================================================================
// Structures
//==================================================================================================

///
/// # Description
///
/// Clock against which a timer is measured.
///
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimerClock {
    /// Wall-clock time, which jumps forward when a snapshot is restored.
    Realtime,
    /// Monotonic time since boot, which a snapshot restore preserves.
    Monotonic,
    /// CPU time consumed by the threads of the process, including the terminated ones.
    ProcessCpuTime,
}

///
/// # Description
///
/// Current times of the clocks against which timers are measured.
///
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimerNow {
    /// Current wall-clock time.
    realtime: SystemTime,
    /// Current monotonic time.
    monotonic: SystemTime,
    /// CPU time that the process has consumed.
    process_cpu_time: SystemTime,
}

///
/// # Description
///
/// A POSIX timer.
///
#[derive(Debug)]
struct PosixTimer {
    /// Clock that the timer measures.
    clock: TimerClock,
    /// Clock against which `deadline` is compared.
    base: TimerClock,
    /// Time of the next expiration, or [`None`] while the timer is disarmed.
    deadline: Option<SystemTime>,
    /// Reload value of the timer: its period, or zero for a one-shot timer. A disarmed timer keeps
    /// the reload value of its last setting.
    interval: Duration,
    /// Signal posted on each expiration, or zero for no notification.
    signo: usize,
    /// Value that accompanies the signal.
    value: usize,
    /// Sequence number of the notification of the timer that awaits delivery, if any.
    queued: Option<u64>,
    /// Expirations since the one that queued the notification that awaits delivery.
    overrun: u32,
    /// Overrun count of the last notification of the timer that was delivered.
    delivered_overrun: u32,
}

///
/// # Description
///
/// POSIX timers of a process, and the order of their notifications.
///
#[derive(Debug)]
struct PosixTimers {
    /// Timers, indexed by identifier minus one. Each timer is allocated separately, so that every
    /// allocation stays small.
    slots: [Option<Box<PosixTimer>>; TIMER_MAX],
    /// Sequence number of the next notification that a timer queues.
    sequence: u64,
    /// Signals whose process-directed pending instance stands only for timer notifications: no
    /// other instance of the signal was pending when a timer queued the first of them.
    owned: SigSet,
}

///
/// # Description
///
/// Timer table of a process.
///
#[derive(Debug, Default)]
pub struct TimerTable {
    /// Wall-clock deadline of the one-shot `SIGALRM` timer of `alarm()`.
    alarm: Option<SystemTime>,
    /// POSIX timers, allocated by the first `timer_create()`.
    timers: Option<Box<PosixTimers>>,
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Converts a time interval into a [`SystemTime`] relative to the epoch.
fn to_system_time(interval: Duration) -> SystemTime {
    SystemTime::new(interval.as_secs(), interval.subsec_nanos()).unwrap_or(SystemTime::EPOCH)
}

/// Converts a time of a timer setting, given as its seconds and nanoseconds, into a time interval,
/// rejecting a number of nanoseconds outside `[0, 1_000_000_000)`, which a setting copied from user
/// space may carry.
fn to_interval(seconds: u64, nanoseconds: u32) -> Result<Duration, Error> {
    if nanoseconds >= NANOSECONDS_PER_SECOND {
        return Err(invalid_argument("invalid timer setting"));
    }
    Ok(Duration::new(seconds, nanoseconds))
}

/// Logs and builds an [`ErrorCode::InvalidArgument`] error.
fn invalid_argument(reason: &'static str) -> Error {
    error!("{reason}");
    Error::new(ErrorCode::InvalidArgument, reason)
}

/// Allocates a value of the timer table on the kernel heap, failing with [`ErrorCode::TryAgain`]
/// if the kernel heap is out of memory.
fn try_allocate<T>(value: T) -> Result<Box<T>, Error> {
    crate::mm::try_box(value).map_err(|error| {
        error!("failed to allocate timer (error={error:?})");
        Error::new(ErrorCode::TryAgain, "failed to allocate timer")
    })
}

//==================================================================================================
// Implementations
//==================================================================================================

impl TimerNow {
    ///
    /// # Description
    ///
    /// Creates the current times of the timer clocks.
    ///
    /// # Parameters
    ///
    /// - `realtime`: Current wall-clock time.
    /// - `monotonic`: Current monotonic time.
    /// - `process_cpu_time`: CPU time that the process has consumed.
    ///
    pub fn new(realtime: SystemTime, monotonic: SystemTime, process_cpu_time: SystemTime) -> Self {
        Self {
            realtime,
            monotonic,
            process_cpu_time,
        }
    }

    /// Returns the current time of `clock`.
    fn of(&self, clock: TimerClock) -> SystemTime {
        match clock {
            TimerClock::Realtime => self.realtime,
            TimerClock::Monotonic => self.monotonic,
            TimerClock::ProcessCpuTime => self.process_cpu_time,
        }
    }
}

impl PosixTimer {
    /// Returns the setting of the timer: its period and the time until its next expiration.
    fn setting(&self, now: &TimerNow) -> TimerSpec {
        let remaining: Duration = self.deadline.map_or(Duration::ZERO, |deadline| {
            deadline
                .checked_sub(&now.of(self.base))
                .unwrap_or(Duration::ZERO)
        });
        TimerSpec {
            interval: to_system_time(self.interval),
            value: to_system_time(remaining),
        }
    }

    ///
    /// # Description
    ///
    /// Expires the timer if it is due. A periodic timer is reloaded with the first expiration
    /// after `now`, and a one-shot timer is disarmed.
    ///
    /// # Returns
    ///
    /// The number of expirations that elapsed, or [`None`] if the timer is not due.
    ///
    fn expire(&mut self, now: &TimerNow) -> Option<u32> {
        let deadline: SystemTime = self.deadline?;
        let late: Duration = now.of(self.base).checked_sub(&deadline).ok()?;
        if self.interval.is_zero() {
            self.deadline = None;
            return Some(1);
        }
        let period: u128 = self.interval.as_nanos();
        let expirations: u128 = late.as_nanos() / period + 1;
        // An expiration beyond the range of the clock is never reached, so the timer is disarmed.
        self.deadline = expirations.checked_mul(period).and_then(|advance| {
            let nanoseconds_per_second: u128 = u128::from(NANOSECONDS_PER_SECOND);
            let seconds: u64 = u64::try_from(advance / nanoseconds_per_second).ok()?;
            let nanoseconds: u32 = u32::try_from(advance % nanoseconds_per_second).ok()?;
            deadline.checked_add_duration(&Duration::new(seconds, nanoseconds))
        });
        Some(u32::try_from(expirations).unwrap_or(u32::MAX))
    }
}

impl TimerTable {
    ///
    /// # Description
    ///
    /// Returns the wall-clock deadline of the `alarm()` timer.
    ///
    /// # Returns
    ///
    /// The deadline, or [`None`] if the timer is disarmed.
    ///
    pub fn alarm(&self) -> Option<SystemTime> {
        self.alarm
    }

    ///
    /// # Description
    ///
    /// Sets the wall-clock deadline of the `alarm()` timer.
    ///
    /// # Parameters
    ///
    /// - `deadline`: New deadline, or [`None`] to disarm the timer.
    ///
    pub fn set_alarm(&mut self, deadline: Option<SystemTime>) {
        self.alarm = deadline;
    }

    ///
    /// # Description
    ///
    /// Creates a disarmed POSIX timer.
    ///
    /// # Parameters
    ///
    /// - `clock`: Clock that the timer measures.
    /// - `event`: Notification of the expirations of the timer, or [`None`] to post `SIGALRM` with
    ///   the identifier of the timer as its value.
    ///
    /// # Returns
    ///
    /// Upon success, the identifier of the timer is returned: the lowest free identifier between
    /// one and [`TIMER_MAX`]. Upon failure, an error is returned instead.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::InvalidArgument`] if `event` requests another notification method than
    ///   [`SIGEV_NONE`] or [`SIGEV_SIGNAL`], or an invalid signal.
    /// - [`ErrorCode::TryAgain`] if the table is full or the kernel heap is out of memory.
    ///
    pub fn create(&mut self, clock: TimerClock, event: Option<&TimerEvent>) -> Result<u32, Error> {
        let (signo, value): (usize, Option<usize>) = match event {
            None => (SIGALRM, None),
            Some(event) if event.notify == SIGEV_NONE => (0, Some(event.value)),
            Some(event) if event.notify == SIGEV_SIGNAL => match usize::try_from(event.signo) {
                Ok(signo) if (1..=SIG_MAX).contains(&signo) => (signo, Some(event.value)),
                _ => return Err(invalid_argument("invalid timer signal")),
            },
            Some(_) => return Err(invalid_argument("unsupported timer notification")),
        };

        if self.timers.is_none() {
            self.timers = Some(try_allocate(PosixTimers {
                slots: ::core::array::from_fn(|_| None),
                sequence: 0,
                owned: 0,
            })?);
        }
        let Some((slot, id)) = self
            .timers
            .iter_mut()
            .flat_map(|timers| timers.slots.iter_mut())
            .zip(1u32..)
            .find(|(slot, _)| slot.is_none())
        else {
            error!("timer table is full");
            return Err(Error::new(ErrorCode::TryAgain, "timer table is full"));
        };

        *slot = Some(try_allocate(PosixTimer {
            clock,
            base: clock,
            deadline: None,
            interval: Duration::ZERO,
            signo,
            value: value.unwrap_or(id as usize),
            queued: None,
            overrun: 0,
            delivered_overrun: 0,
        })?);
        Ok(id)
    }

    ///
    /// # Description
    ///
    /// Deletes a POSIX timer. A signal that the timer posted stays pending.
    ///
    /// # Parameters
    ///
    /// - `id`: Identifier of the timer.
    ///
    /// # Returns
    ///
    /// Upon success, empty is returned. Upon failure, an error is returned instead.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::InvalidArgument`] if `id` names no timer.
    ///
    pub fn delete(&mut self, id: u32) -> Result<(), Error> {
        match self.slot_mut(id) {
            Some(slot) if slot.is_some() => {
                *slot = None;
                Ok(())
            },
            _ => Err(invalid_argument("invalid timer identifier")),
        }
    }

    ///
    /// # Description
    ///
    /// Gets the setting of a POSIX timer: its reload value, which a disarmed timer keeps, and the
    /// time until its next expiration, which is zero for a disarmed timer.
    ///
    /// # Parameters
    ///
    /// - `id`: Identifier of the timer.
    /// - `now`: Current times of the timer clocks.
    ///
    /// # Returns
    ///
    /// Upon success, the setting of the timer is returned. Upon failure, an error is returned
    /// instead.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::InvalidArgument`] if `id` names no timer.
    ///
    pub fn get(&self, id: u32, now: &TimerNow) -> Result<TimerSpec, Error> {
        Ok(self.timer(id)?.setting(now))
    }

    ///
    /// # Description
    ///
    /// Arms or disarms a POSIX timer.
    ///
    /// A zero value disarms the timer. Otherwise, the timer expires once the value elapses or, if
    /// `absolute` is set, once its clock reaches the value, which may have passed already. A timer
    /// with a non-zero interval then reloads with it. The interval becomes the reload value of the
    /// timer even when the timer is disarmed, as POSIX requires. The value of a timer of the
    /// CPU-time clock of the process elapses as the process consumes CPU time.
    ///
    /// # Parameters
    ///
    /// - `id`: Identifier of the timer.
    /// - `absolute`: Whether the value of `setting` is a time of the clock of the timer.
    /// - `setting`: New setting.
    /// - `now`: Current times of the timer clocks.
    ///
    /// # Returns
    ///
    /// Upon success, the previous setting of the timer is returned. Upon failure, an error is
    /// returned instead, and the timer is left unchanged.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::InvalidArgument`] if `id` names no timer, or if `setting` holds an invalid
    ///   time or an expiration beyond the range of the clock.
    ///
    pub fn set(
        &mut self,
        id: u32,
        absolute: bool,
        setting: &TimerSpec,
        now: &TimerNow,
    ) -> Result<TimerSpec, Error> {
        let interval: Duration =
            to_interval(setting.interval.seconds(), setting.interval.nanoseconds())?;
        let value: Duration = to_interval(setting.value.seconds(), setting.value.nanoseconds())?;
        let timer: &mut PosixTimer = self.timer_mut(id)?;
        let (base, deadline): (TimerClock, Option<SystemTime>) = if value.is_zero() {
            (timer.clock, None)
        } else if absolute {
            (timer.clock, Some(to_system_time(value)))
        } else {
            // An interval of the wall clock elapses on the monotonic clock, which a snapshot
            // restore preserves, but an interval of CPU time elapses only while the process runs.
            let base: TimerClock = match timer.clock {
                TimerClock::Realtime | TimerClock::Monotonic => TimerClock::Monotonic,
                TimerClock::ProcessCpuTime => TimerClock::ProcessCpuTime,
            };
            match now.of(base).checked_add_duration(&value) {
                Some(deadline) => (base, Some(deadline)),
                None => return Err(invalid_argument("timer expiration is out of range")),
            }
        };
        let old_setting: TimerSpec = timer.setting(now);
        timer.base = base;
        timer.deadline = deadline;
        timer.interval = interval;
        timer.overrun = 0;
        Ok(old_setting)
    }

    ///
    /// # Description
    ///
    /// Gets the overrun count of a POSIX timer.
    ///
    /// # Parameters
    ///
    /// - `id`: Identifier of the timer.
    ///
    /// # Returns
    ///
    /// Upon success, the number of extra expirations between the generation and the delivery of
    /// the last signal of the timer that was delivered is returned. Upon failure, an error is
    /// returned instead.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::InvalidArgument`] if `id` names no timer.
    ///
    pub fn overrun(&self, id: u32) -> Result<u32, Error> {
        Ok(self.timer(id)?.delivered_overrun)
    }

    ///
    /// # Description
    ///
    /// Expires the due POSIX timers.
    ///
    /// A timer whose signal is discarded queues no notification. A timer whose notification awaits
    /// delivery counts its expirations as overruns instead of queuing another one.
    ///
    /// # Parameters
    ///
    /// - `now`: Current times of the timer clocks.
    /// - `pending`: Process-directed pending signals.
    /// - `discarded`: Reports whether a generated signal is discarded rather than left pending, for
    ///   example because the process ignores it.
    ///
    /// # Returns
    ///
    /// The signals that the expirations generated, including the discarded ones, whose generation
    /// still affects job control. The caller must post the signals of the queued notifications
    /// (see [`Self::pending_signals`]).
    ///
    pub fn expire(
        &mut self,
        now: &TimerNow,
        pending: SigSet,
        mut discarded: impl FnMut(usize) -> bool,
    ) -> SigSet {
        let Some(timers) = self.timers.as_deref_mut() else {
            return 0;
        };
        let mut generated: SigSet = 0;
        for timer in timers.slots.iter_mut().flatten() {
            let Some(expirations) = timer.expire(now) else {
                continue;
            };
            if timer.signo == 0 {
                continue;
            }
            let bit: SigSet = 1u64 << (timer.signo - 1);
            generated |= bit;
            if discarded(timer.signo) {
                continue;
            }
            if timer.queued.is_some() {
                timer.overrun = timer.overrun.saturating_add(expirations).min(OVERRUN_MAX);
            } else {
                if (pending & bit) == 0 {
                    timers.owned |= bit;
                }
                timer.queued = Some(timers.sequence);
                timers.sequence = timers.sequence.wrapping_add(1);
                timer.overrun = expirations.saturating_sub(1).min(OVERRUN_MAX);
            }
        }
        generated
    }

    ///
    /// # Description
    ///
    /// Returns the signals that the due POSIX timers generate when they expire.
    ///
    /// # Parameters
    ///
    /// - `now`: Current times of the timer clocks.
    ///
    /// # Returns
    ///
    /// The signals that [`Self::expire`] generates at `now`.
    ///
    pub fn due_signals(&self, now: &TimerNow) -> SigSet {
        self.iter()
            .filter(|timer| {
                timer
                    .deadline
                    .is_some_and(|deadline| now.of(timer.base) >= deadline)
            })
            .filter(|timer| timer.signo != 0)
            .fold(0, |signals, timer| signals | (1u64 << (timer.signo - 1)))
    }

    ///
    /// # Description
    ///
    /// Takes the process-directed instance of a signal that is delivered next: the oldest
    /// notification of the signal that a POSIX timer queued, unless an instance that another source
    /// posted was pending before it. The timer of the notification records its overrun count.
    ///
    /// # Parameters
    ///
    /// - `signum`: Signal being delivered (1-based).
    ///
    /// # Returns
    ///
    /// The value of the timer whose notification is taken, or [`None`] for an instance of another
    /// source or of a deleted timer, and whether notifications of the signal remain, which keep the
    /// signal pending.
    ///
    pub fn take_notification(&mut self, signum: usize) -> (Option<usize>, bool) {
        let Some(timers) = self.timers.as_deref_mut() else {
            return (None, false);
        };
        let bit: SigSet = 1u64 << (signum - 1);
        let value: Option<usize> = if (timers.owned & bit) != 0 {
            timers
                .slots
                .iter_mut()
                .flatten()
                .filter(|timer| timer.signo == signum && timer.queued.is_some())
                .min_by_key(|timer| timer.queued)
                .map(|timer| {
                    timer.queued = None;
                    timer.delivered_overrun = ::core::mem::take(&mut timer.overrun);
                    timer.value
                })
        } else {
            None
        };
        let remaining: bool = timers
            .slots
            .iter()
            .flatten()
            .any(|timer| timer.signo == signum && timer.queued.is_some());
        timers.owned &= !bit;
        if remaining {
            timers.owned |= bit;
        }
        (value, remaining)
    }

    ///
    /// # Description
    ///
    /// Discards the notifications of a signal that the POSIX timers queued, and their overruns, as
    /// the pending signal is discarded.
    ///
    /// # Parameters
    ///
    /// - `signum`: Signal being discarded (1-based).
    ///
    pub fn discard_signal(&mut self, signum: usize) {
        if let Some(timers) = self.timers.as_deref_mut() {
            timers.owned &= !(1u64 << (signum - 1));
        }
        for timer in self.iter_mut().filter(|timer| timer.signo == signum) {
            timer.queued = None;
            timer.overrun = 0;
        }
    }

    ///
    /// # Description
    ///
    /// Returns the signals of the notifications that the POSIX timers queued and that were not
    /// delivered yet.
    ///
    /// # Returns
    ///
    /// The set of signals.
    ///
    pub fn pending_signals(&self) -> SigSet {
        self.iter()
            .filter(|timer| timer.queued.is_some() && timer.signo != 0)
            .fold(0, |signals, timer| signals | (1u64 << (timer.signo - 1)))
    }

    ///
    /// # Description
    ///
    /// Reports whether the process has POSIX timers.
    ///
    /// # Returns
    ///
    /// `true` if the process has at least one POSIX timer, `false` otherwise.
    ///
    pub fn has_posix_timers(&self) -> bool {
        self.iter().next().is_some()
    }

    ///
    /// # Description
    ///
    /// Deletes all POSIX timers, leaving the `alarm()` timer in place.
    ///
    pub fn delete_posix_timers(&mut self) {
        self.timers = None;
    }

    /// Returns the slot of the timer table that `id` names, if any.
    fn slot_mut(&mut self, id: u32) -> Option<&mut Option<Box<PosixTimer>>> {
        let index: usize = usize::try_from(id).ok()?.checked_sub(1)?;
        self.timers.as_deref_mut()?.slots.get_mut(index)
    }

    /// Returns the timer that `id` names.
    fn timer(&self, id: u32) -> Result<&PosixTimer, Error> {
        usize::try_from(id)
            .ok()
            .and_then(|id| id.checked_sub(1))
            .and_then(|index| self.timers.as_deref()?.slots.get(index)?.as_deref())
            .ok_or_else(|| invalid_argument("invalid timer identifier"))
    }

    /// Returns the timer that `id` names, for modification.
    fn timer_mut(&mut self, id: u32) -> Result<&mut PosixTimer, Error> {
        self.slot_mut(id)
            .and_then(|slot| slot.as_deref_mut())
            .ok_or_else(|| invalid_argument("invalid timer identifier"))
    }

    /// Iterates over the POSIX timers.
    fn iter(&self) -> impl Iterator<Item = &PosixTimer> {
        self.timers
            .iter()
            .flat_map(|timers| timers.slots.iter())
            .filter_map(|slot| slot.as_deref())
    }

    /// Iterates over the POSIX timers, for modification.
    fn iter_mut(&mut self) -> impl Iterator<Item = &mut PosixTimer> {
        self.timers
            .iter_mut()
            .flat_map(|timers| timers.slots.iter_mut())
            .filter_map(|slot| slot.as_deref_mut())
    }
}
