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
    ///
    pub fn new(realtime: SystemTime, monotonic: SystemTime) -> Self {
        Self {
            realtime,
            monotonic,
        }
    }

    /// Returns the current time of `clock`.
    fn of(&self, clock: TimerClock) -> SystemTime {
        match clock {
            TimerClock::Realtime => self.realtime,
            TimerClock::Monotonic => self.monotonic,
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
    /// timer even when the timer is disarmed, as POSIX requires.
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
            match now.monotonic.checked_add_duration(&value) {
                Some(deadline) => (TimerClock::Monotonic, Some(deadline)),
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
}
