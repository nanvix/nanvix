// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Modules
//==================================================================================================

// TODO (#2854): Remove this lint allowance once the timer kernel calls use the timer table.
#[allow(dead_code)]
mod timer;

//==================================================================================================
// Imports
//==================================================================================================

use crate::hal::mem::{
    Address,
    VirtualAddress,
};
use ::alloc::boxed::Box;
use ::arch::cpu::excp::Exception;
use ::core::time::Duration;
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    pm::{
        SigAction,
        SigSet,
        SIGABRT,
        SIGALRM,
        SIGBUS,
        SIGCHLD,
        SIGCONT,
        SIGFPE,
        SIGILL,
        SIGKILL,
        SIGQUIT,
        SIGSEGV,
        SIGSTOP,
        SIGSYS,
        SIGTRAP,
        SIGTSTP,
        SIGTTIN,
        SIGTTOU,
        SIGURG,
        SIGWINCH,
        SIGXCPU,
        SIGXFSZ,
        SIG_BLOCK,
        SIG_DFL,
        SIG_IGN,
        SIG_MAX,
        SIG_SETMASK,
        SIG_UNBLOCK,
    },
    time::SystemTime,
};

//==================================================================================================
// Exports
//==================================================================================================

#[cfg(feature = "test")]
pub(super) use timer::test as timer_test;
#[cfg(feature = "test")]
pub(crate) use timer::TimerClock;
pub use timer::{
    TimerNow,
    TimerTable,
};

//==================================================================================================
// Constants
//==================================================================================================

/// Signals that can never be blocked, caught, or ignored: `SIGKILL` and `SIGSTOP`.
///
/// POSIX requires that any attempt to block these signals be silently ignored rather than reported
/// as an error, so they are cleared from every computed blocked-signal mask.
pub const UNBLOCKABLE: SigSet = (1u64 << (SIGKILL - 1)) | (1u64 << (SIGSTOP - 1));

//==================================================================================================
// Structures
//==================================================================================================

///
/// # Description
///
/// Parameters of a user-space signal handler installed via `sigaction()`.
///
// Boxed by [`SignalDisposition::Handler`] so that a disposition is only pointer-sized. Storing this
// payload inline in every one of the 64 disposition slots would push the per-process table past the
// kernel heap's maximum slab size (512 bytes); see [`crate::mm::kheap`].
#[derive(Debug, Clone)]
pub struct SignalHandler {
    /// Entry point of the user-space handler.
    pub entry: VirtualAddress,
    /// Additional signals to block while the handler runs.
    pub mask: u64,
    /// Handler flags.
    pub flags: i32,
    /// Extended handler slot used when `SA_SIGINFO` is set.
    pub sigaction: usize,
}

///
/// # Description
///
/// Disposition of a single signal.
///
#[derive(Debug, Clone)]
pub enum SignalDisposition {
    /// Take the default action for the signal.
    Default,
    /// Ignore the signal.
    Ignore,
    /// Run a user-space handler installed via `sigaction()`.
    Handler(Box<SignalHandler>),
}

///
/// # Description
///
/// Per-process signal control block.
///
#[derive(Debug)]
pub struct SignalControl {
    /// Disposition for each of the 64 signals, indexed by `signum - 1`.
    ///
    // Split into two 32-entry halves so that each half is a single heap allocation that stays
    // within the kernel heap's maximum slab size (512 bytes) regardless of pointer width: a
    // 64-bit `SignalDisposition` is 16 bytes, so a single 64-entry table would be 1024 bytes and
    // exceed the largest slab. Two 32-entry halves keep `ProcessState` in its original size class.
    dispositions: [Box<[SignalDisposition; 32]>; 2],
    /// Process-directed pending signals not yet claimed by a thread.
    ///
    /// Set by the signal-posting primitive (`kill()`) and read when delivery is evaluated.
    pending: u64,
    /// Address of the user-space return trampoline (restorer).
    ///
    /// Registered by the `SigRestorer` kernel call and read when an asynchronous signal frame is
    /// built, to set the handler's return address.
    restorer: Option<VirtualAddress>,
    /// Timers that post signals to the process: the one-shot `SIGALRM` timer of `alarm()`, whose
    /// deadline is independent of thread sleep deadlines, and the POSIX timers.
    timers: TimerTable,
}

//==================================================================================================
// Compile-Time Assertions
//==================================================================================================

// Enforce, at build time, that each half of the dispositions table fits the kernel heap's largest
// slab size class (512 bytes; see `crate::mm::kheap`). The kernel heap rejects any allocation whose
// size or alignment exceeds that bound, which would turn `SignalControl::default()` into a runtime
// allocation failure. The table is split into two `Box<[SignalDisposition; 32]>` halves so that each
// allocation stays within the bound even when `SignalDisposition` is 16 bytes wide (64-bit).
::static_assert::assert_eq!(::core::mem::size_of::<[SignalDisposition; 32]>() <= 512);
::static_assert::assert_eq!(::core::mem::align_of::<[SignalDisposition; 32]>() <= 512);

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Combines the `current` blocked-signal mask with `set` according to `how`.
///
/// # Parameters
///
/// - `how`: One of [`SIG_BLOCK`], [`SIG_UNBLOCK`], or [`SIG_SETMASK`].
/// - `current`: The current blocked-signal mask.
/// - `set`: The signals to apply per `how`.
///
/// # Returns
///
/// The updated mask, or [`None`] if `how` is not a recognized value.
///
pub(super) fn apply_how(how: i32, current: SigSet, set: SigSet) -> Option<SigSet> {
    match how {
        SIG_BLOCK => Some(current | set),
        SIG_UNBLOCK => Some(current & !set),
        SIG_SETMASK => Some(set),
        _ => None,
    }
}

///
/// # Description
///
/// Computes the next blocked-signal mask, applying `how` and then silently clearing the signals
/// that can never be blocked ([`UNBLOCKABLE`]).
///
/// # Parameters
///
/// - `how`: One of [`SIG_BLOCK`], [`SIG_UNBLOCK`], or [`SIG_SETMASK`].
/// - `current`: The current blocked-signal mask.
/// - `set`: The signals to apply per `how`.
///
/// # Returns
///
/// The updated mask with [`SIGKILL`]/[`SIGSTOP`] cleared, or [`None`] if `how` is invalid.
///
pub fn compute_blocked(how: i32, current: SigSet, set: SigSet) -> Option<SigSet> {
    apply_how(how, current, set).map(|next| next & !UNBLOCKABLE)
}

///
/// # Description
///
/// Returns the disposition installed for signal `signum` in a table of dispositions.
///
/// # Parameters
///
/// - `dispositions`: Table of dispositions, split into two halves.
/// - `signum`: The signal number (1-based).
///
/// # Returns
///
/// A reference to the disposition for `signum`, or [`None`] if `signum` is out of range.
///
fn disposition_in(
    dispositions: &[Box<[SignalDisposition; 32]>; 2],
    signum: usize,
) -> Option<&SignalDisposition> {
    let idx: usize = signum.wrapping_sub(1);
    dispositions.get(idx / 32)?.get(idx % 32)
}

//==================================================================================================
// Default Actions
//==================================================================================================

///
/// # Description
///
/// The action performed for a signal whose disposition is the default ([`SIG_DFL`]).
///
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DefaultAction {
    /// Abnormally terminate the process.
    Terminate,
    /// Abnormally terminate the process and emit a diagnostic (a core dump is future work).
    Core,
    /// Ignore (discard) the signal.
    Ignore,
    /// Stop (suspend) the process.
    Stop,
    /// Continue the process if it is stopped.
    Continue,
}

///
/// # Description
///
/// Returns the default action for signal `signum`, as defined by POSIX.
///
/// # Parameters
///
/// - `signum`: The signal number (1-based).
///
/// # Returns
///
/// The [`DefaultAction`] taken when `signum` has the default disposition. Signals without an
/// explicitly assigned default action (unassigned slots and the real-time range) terminate the
/// process, matching the POSIX default for catchable signals.
///
pub fn default_action(signum: usize) -> DefaultAction {
    match signum {
        SIGQUIT | SIGILL | SIGTRAP | SIGABRT | SIGBUS | SIGFPE | SIGSEGV | SIGXCPU | SIGXFSZ
        | SIGSYS => DefaultAction::Core,
        SIGCHLD | SIGURG | SIGWINCH => DefaultAction::Ignore,
        SIGSTOP | SIGTSTP | SIGTTIN | SIGTTOU => DefaultAction::Stop,
        SIGCONT => DefaultAction::Continue,
        // All remaining signals — SIGHUP, SIGINT, SIGKILL, SIGUSR1, SIGUSR2, SIGPIPE, SIGALRM,
        // SIGTERM, SIGVTALRM, SIGPROF, SIGIO, and any unassigned or real-time signal — terminate.
        _ => DefaultAction::Terminate,
    }
}

///
/// # Description
///
/// Outcome of evaluating a posted signal in the kernel's `kill()` primitive.
///
/// The cross-process termination path (`terminate()`) operates on a non-running target and can run
/// entirely inside the process manager. Self-termination, however, must unwind through the calling
/// thread's own `exit()`, which performs a context switch and never returns; that step is therefore
/// deferred to the kernel-call handler, which is not holding a borrow of the process manager.
///
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KillOutcome {
    /// The signal needs no further kernel-call work: it was queued for later delivery, it was
    /// discarded, only the existence check was performed, or the target was terminated via the
    /// cross-process path.
    Done,
    /// The signal's default action terminates the caller itself; the kernel-call handler must
    /// complete the termination by invoking `exit()` on the calling process.
    TerminateSelf,
}

//==================================================================================================
// Synchronous Exception Mapping
//==================================================================================================

///
/// # Description
///
/// Maps a synchronous CPU exception vector to the signal it generates on the faulting thread, as
/// defined by the signals design.
///
/// Only the faults that POSIX surfaces as catchable synchronous signals are mapped; every other
/// vector returns [`None`] so the exception path leaves its handling unchanged (in-kernel
/// resolution, owner forwarding via `evctrl()`, or termination):
///
/// | Vector | Condition | Signal |
/// | --- | --- | --- |
/// | `#DE` | Divide error | [`SIGFPE`] |
/// | `#UD` | Invalid opcode | [`SIGILL`] |
/// | `#GP` | General protection | [`SIGSEGV`] |
/// | `#PF` | Page fault (no valid mapping) | [`SIGSEGV`] |
/// | `#BP`/`#DB` | Breakpoint / debug | [`SIGTRAP`] |
///
/// # Parameters
///
/// - `vector`: The CPU exception vector number.
///
/// # Returns
///
/// The signal number (1-based) generated by the exception, or [`None`] if the vector does not map
/// to a synchronous signal.
///
pub fn exception_to_signal(vector: u32) -> Option<usize> {
    match Exception::try_from_vector(vector as usize)? {
        Exception::DivisionByZero => Some(SIGFPE),
        Exception::InvalidOpcode => Some(SIGILL),
        Exception::GeneralProtectionFault | Exception::PageFault => Some(SIGSEGV),
        Exception::Breakpoint | Exception::Debug => Some(SIGTRAP),
        _ => None,
    }
}

//==================================================================================================
// Implementations
//==================================================================================================

impl SignalDisposition {
    /// Returns whether this disposition discards signal `signum`, even while it is blocked.
    pub fn is_ignored(&self, signum: usize) -> bool {
        matches!(self, Self::Ignore)
            || (matches!(self, Self::Default) && default_action(signum) == DefaultAction::Ignore)
    }

    ///
    /// # Description
    ///
    /// Renders this disposition as the [`SigAction`] structure returned through the `oldact`
    /// argument of `sigaction()`.
    ///
    /// # Returns
    ///
    /// The [`SigAction`] that describes this disposition.
    ///
    pub fn to_sigaction(&self) -> SigAction {
        match self {
            SignalDisposition::Default => SigAction {
                sa_handler: SIG_DFL,
                sa_mask: 0,
                sa_flags: 0,
                sa_sigaction: 0,
            },
            SignalDisposition::Ignore => SigAction {
                sa_handler: SIG_IGN,
                sa_mask: 0,
                sa_flags: 0,
                sa_sigaction: 0,
            },
            SignalDisposition::Handler(handler) => SigAction {
                sa_handler: handler.entry.into_raw_value(),
                sa_mask: handler.mask,
                sa_flags: handler.flags,
                sa_sigaction: handler.sigaction,
            },
        }
    }
}

impl SignalControl {
    ///
    /// # Description
    ///
    /// Returns the disposition currently installed for signal `signum`.
    ///
    /// # Parameters
    ///
    /// - `signum`: The signal number (1-based).
    ///
    /// # Returns
    ///
    /// A reference to the disposition for `signum`, or [`None`] if `signum` is out of range.
    ///
    pub fn disposition(&self, signum: usize) -> Option<&SignalDisposition> {
        disposition_in(&self.dispositions, signum)
    }

    ///
    /// # Description
    ///
    /// Installs `disposition` for signal `signum`, returning the disposition it replaced.
    /// Installing [`SignalDisposition::Ignore`] discards its process-directed pending instance, and
    /// the notifications of POSIX timers that it stands for. The caller must discard
    /// thread-directed instances and signals newly ignored by default.
    ///
    /// # Parameters
    ///
    /// - `signum`: The signal number (1-based).
    /// - `disposition`: The disposition to install.
    ///
    /// # Returns
    ///
    /// The previous disposition for `signum`, or [`None`] if `signum` is out of range (in which
    /// case nothing is installed).
    ///
    pub fn set_disposition(
        &mut self,
        signum: usize,
        disposition: SignalDisposition,
    ) -> Option<SignalDisposition> {
        let idx: usize = signum.wrapping_sub(1);
        let slot: &mut SignalDisposition =
            self.dispositions.get_mut(idx / 32)?.get_mut(idx % 32)?;
        let previous: SignalDisposition = ::core::mem::replace(slot, disposition);
        if matches!(slot, SignalDisposition::Ignore) {
            self.pending &= !(1u64 << idx);
            self.timers.discard_signal(signum);
        }
        Some(previous)
    }

    ///
    /// # Description
    ///
    /// Adds `signum` to the process-directed pending set.
    ///
    /// # Parameters
    ///
    /// - `signum`: The signal number (1-based).
    ///
    /// # Returns
    ///
    /// `true` if the signal was newly posted (it was not already pending), or `false` if `signum`
    /// is out of range or was already pending.
    ///
    pub fn post(&mut self, signum: usize) -> bool {
        if signum == 0 || signum > SIG_MAX {
            return false;
        }
        let bit: u64 = 1u64 << (signum - 1);
        let newly: bool = (self.pending & bit) == 0;
        self.pending |= bit;
        newly
    }

    ///
    /// # Description
    ///
    /// Returns the process-directed pending set.
    ///
    /// # Returns
    ///
    /// The set of signals pending against the process but not yet claimed by a thread.
    ///
    // Exercised by the in-kernel unit tests and read by a later phase of the signals effort
    // (`sigpending()` and asynchronous delivery).
    #[allow(dead_code)]
    pub fn pending(&self) -> u64 {
        self.pending
    }

    ///
    /// # Description
    ///
    /// Removes `signum` from the process-directed pending set, discarding the notifications of POSIX
    /// timers that it stands for.
    ///
    /// # Parameters
    ///
    /// - `signum`: The signal number (1-based).
    ///
    pub fn clear_pending(&mut self, signum: usize) {
        if signum != 0 && signum <= SIG_MAX {
            self.pending &= !(1u64 << (signum - 1));
            self.timers.discard_signal(signum);
        }
    }

    ///
    /// # Description
    ///
    /// Takes the process-directed pending instance of `signum` that is delivered next (see
    /// [`TimerTable::take_notification`]). The signal stays pending while notifications of POSIX
    /// timers remain.
    ///
    /// # Parameters
    ///
    /// - `signum`: The signal number (1-based).
    ///
    /// # Returns
    ///
    /// The value of the POSIX timer whose notification is taken, or [`None`] if the instance is not
    /// the notification of a timer.
    ///
    pub fn take_pending(&mut self, signum: usize) -> Option<usize> {
        if signum == 0 || signum > SIG_MAX {
            return None;
        }
        let (value, remaining): (Option<usize>, bool) = self.timers.take_notification(signum);
        if !remaining {
            self.pending &= !(1u64 << (signum - 1));
        }
        value
    }

    ///
    /// # Description
    ///
    /// Returns the address of the user-space signal-return trampoline (restorer), if registered.
    ///
    /// # Returns
    ///
    /// The restorer address, or [`None`] if the process has not registered one.
    ///
    pub fn restorer(&self) -> Option<VirtualAddress> {
        self.restorer
    }

    ///
    /// # Description
    ///
    /// Registers the address of the user-space signal-return trampoline (restorer).
    ///
    /// The restorer is re-resolved from the freshly loaded image after `execv()`, because caught
    /// dispositions are reset to the default on exec.
    ///
    /// # Parameters
    ///
    /// - `restorer`: The restorer address, or [`None`] to clear it.
    ///
    pub fn set_restorer(&mut self, restorer: Option<VirtualAddress>) {
        self.restorer = restorer;
    }

    ///
    /// # Description
    ///
    /// Replaces the process alarm, preserving any signal already due for delivery.
    ///
    /// # Parameters
    ///
    /// - `seconds`: Delay in seconds, or zero to cancel.
    /// - `now`: Current wall-clock time.
    ///
    /// # Returns
    ///
    /// Remaining whole seconds on the previous alarm, rounded up, or an error if time overflows.
    ///
    pub fn set_alarm(&mut self, seconds: u32, now: SystemTime) -> Result<u32, Error> {
        let deadline: Option<SystemTime> = if seconds == 0 {
            None
        } else {
            Some(
                now.checked_add_duration(&Duration::from_secs(u64::from(seconds)))
                    .ok_or_else(|| {
                        error!("set_alarm(): deadline overflow (seconds={seconds}, now={now:?})");
                        Error::new(ErrorCode::ValueOutOfRange, "alarm deadline overflow")
                    })?,
            )
        };
        self.expire_alarm(now);
        let remaining: u32 = match self.timers.alarm() {
            Some(previous) => match previous.checked_sub(&now) {
                Ok(remaining) => {
                    let seconds: u64 =
                        remaining.as_secs() + u64::from(remaining.subsec_nanos() != 0);
                    u32::try_from(seconds).map_err(|_| {
                        error!("set_alarm(): remaining time overflow (seconds={seconds})");
                        Error::new(ErrorCode::ValueOutOfRange, "alarm remaining time overflow")
                    })?
                },
                Err(_) => 0,
            },
            None => 0,
        };
        self.timers.set_alarm(deadline);
        Ok(remaining)
    }

    ///
    /// # Description
    ///
    /// Disarms an expired alarm and posts SIGALRM unless its disposition is ignore.
    ///
    /// # Parameters
    ///
    /// - `now`: Current wall-clock time.
    ///
    /// # Returns
    ///
    /// Whether a signal was posted. Blocked signals remain pending until unmasked.
    ///
    pub fn expire_alarm(&mut self, now: SystemTime) -> bool {
        if !self.timers.alarm().is_some_and(|deadline| now >= deadline) {
            return false;
        }
        self.timers.set_alarm(None);
        if matches!(self.disposition(SIGALRM), Some(SignalDisposition::Ignore)) {
            return false;
        }
        self.post(SIGALRM);
        true
    }

    ///
    /// # Description
    ///
    /// Returns the timer table of the process.
    ///
    /// # Returns
    ///
    /// A reference to the [`TimerTable`] of the process.
    ///
    // TODO (#2854): Remove this lint allowance once the timer kernel calls use the timer table.
    #[allow(dead_code)]
    pub fn timers(&self) -> &TimerTable {
        &self.timers
    }

    ///
    /// # Description
    ///
    /// Returns the timer table of the process, for modification.
    ///
    /// # Returns
    ///
    /// A mutable reference to the [`TimerTable`] of the process.
    ///
    // TODO (#2854): Remove this lint allowance once the timer kernel calls use the timer table.
    #[allow(dead_code)]
    pub fn timers_mut(&mut self) -> &mut TimerTable {
        &mut self.timers
    }

    ///
    /// # Description
    ///
    /// Expires the due POSIX timers of the process. As for `kill()`, a timer leaves its signal
    /// pending, by queuing a notification, only if a handler catches the signal, if its default
    /// action terminates the process, or if its default action stops the process while every live
    /// thread blocks it. The other signals are discarded: the ignored ones, `SIGCONT` by default,
    /// and the stop signals by default, which stop the process instead. The caller must apply the
    /// effects of the signals on job control, and stop the process.
    ///
    /// # Parameters
    ///
    /// - `now`: Current times of the timer clocks.
    /// - `blocked`: Signals that every live thread of the process blocks.
    ///
    /// # Returns
    ///
    /// The generated signals whose default action stops the process.
    ///
    pub fn expire_posix_timers(&mut self, now: &TimerNow, blocked: SigSet) -> SigSet {
        let dispositions: &[Box<[SignalDisposition; 32]>; 2] = &self.dispositions;
        let mut stops: SigSet = 0;
        self.timers.expire(now, self.pending, |signum| {
            let bit: SigSet = 1u64 << (signum - 1);
            match disposition_in(dispositions, signum) {
                Some(SignalDisposition::Handler(_)) => false,
                Some(SignalDisposition::Default) => match default_action(signum) {
                    DefaultAction::Terminate | DefaultAction::Core => false,
                    DefaultAction::Stop if (blocked & bit) != 0 => false,
                    DefaultAction::Stop => {
                        stops |= bit;
                        true
                    },
                    DefaultAction::Ignore | DefaultAction::Continue => true,
                },
                Some(SignalDisposition::Ignore) | None => true,
            }
        });
        self.pending |= self.timers.pending_signals();
        stops
    }

    ///
    /// # Description
    ///
    /// Returns the pending signals that timers posted: `SIGALRM`, whatever posted it, and the
    /// signals of the notifications of POSIX timers that await delivery. A sleeping thread that can
    /// take one of them must be woken.
    ///
    /// # Returns
    ///
    /// The set of signals.
    ///
    pub fn pending_timer_signals(&self) -> SigSet {
        self.pending & ((1u64 << (SIGALRM - 1)) | self.timers.pending_signals())
    }

    ///
    /// # Description
    ///
    /// Produces the signal control block a forked child inherits from this (the parent's) one.
    ///
    /// The signal dispositions are copied verbatim, as POSIX requires, and the restorer is inherited
    /// because the child shares the parent's address space (the trampoline lives at the same
    /// address). The pending set is *not* inherited: a freshly forked child starts with no pending
    /// signals, no alarm, and no POSIX timers.
    ///
    /// # Returns
    ///
    /// A [`SignalControl`] carrying the inherited dispositions and restorer with an empty pending
    /// set.
    ///
    pub fn inherited_for_fork(&self) -> Self {
        Self {
            dispositions: self.dispositions.clone(),
            pending: 0,
            restorer: self.restorer,
            timers: TimerTable::default(),
        }
    }

    ///
    /// # Description
    ///
    /// Resets the signal control block for an `execv()` image replacement.
    ///
    /// Caught dispositions point at handler code in the outgoing image, so they are reset to the
    /// default; [`SIG_IGN`] and [`SIG_DFL`] dispositions are preserved, as POSIX requires. Pending
    /// signals are process state and survive the replacement, with one exception: a pending signal
    /// whose disposition is reset to [`SIG_DFL`] and whose default action is to ignore it (for
    /// example, `SIGCHLD`) is discarded, whether or not it is blocked, as POSIX requires whenever a
    /// signal action is set to [`SIG_DFL`]. The restorer lives in the outgoing image, so it is
    /// dropped — the freshly loaded image re-registers its own restorer at startup.
    /// The process alarm deadline survives the image replacement, but the POSIX timers are deleted,
    /// as POSIX requires.
    ///
    /// # Returns
    ///
    /// The set of caught signals that the reset leaves ignored by default. Their pending instances
    /// are discarded from the process-directed pending set; the caller must likewise discard them
    /// from any thread-directed pending set that it carries over to the new image.
    ///
    pub fn reset_for_exec(&mut self) -> SigSet {
        let mut ignored: SigSet = 0;
        for signum in 1..=SIG_MAX {
            if !matches!(self.disposition(signum), Some(SignalDisposition::Handler(_))) {
                continue;
            }
            self.set_disposition(signum, SignalDisposition::Default);
            if default_action(signum) == DefaultAction::Ignore {
                ignored |= 1u64 << (signum - 1);
            }
        }
        self.pending &= !ignored;
        self.restorer = None;
        self.timers.delete_posix_timers();
        ignored
    }
}

impl Default for SignalControl {
    fn default() -> Self {
        Self {
            dispositions: [
                Box::new(::core::array::from_fn(|_| SignalDisposition::Default)),
                Box::new(::core::array::from_fn(|_| SignalDisposition::Default)),
            ],
            pending: 0,
            restorer: None,
            timers: TimerTable::default(),
        }
    }
}
