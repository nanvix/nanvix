// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Lint Configuration
//==================================================================================================

#![forbid(clippy::unwrap_used)]
#![forbid(clippy::expect_used)]

//==================================================================================================
// Modules
//==================================================================================================

#[cfg(feature = "test")]
mod delivery_test;
mod interrupted;
#[cfg(feature = "test")]
mod kill_test;
mod mmio;
mod runnable;
mod running;
pub(crate) mod sigframe;
pub(crate) mod signal;
#[cfg(feature = "test")]
mod signal_test;
mod sleeping;
mod stacks;
mod sync_entry;
#[cfg(feature = "test")]
mod sync_test;
#[cfg(feature = "test")]
mod test;
#[cfg(feature = "test")]
mod test_detach;
mod zombie;

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    event::EventOwnership,
    hal::{
        io::{
            AnyIoPort,
            IoPortWidth,
            MmioTag,
        },
        mem::{
            Address,
            PageAligned,
            VirtualAddress,
        },
    },
    ipc::Mailbox,
    mm::Vmem,
    pm::{
        clock,
        process::{
            capability::Capabilities,
            state::{
                signal::{
                    default_action,
                    DefaultAction,
                    SignalControl,
                    SignalDisposition,
                    TimerNow,
                    UNBLOCKABLE,
                },
                sync_entry::{
                    CondEntry,
                    MutexEntry,
                },
            },
            LifecycleTerminationCredit,
        },
        sync::{
            condvar::Condvar,
            mutex::Mutex,
        },
        thread::{
            ThreadRef,
            ThreadRefMut,
        },
        DeliverySequence,
    },
};
use ::alloc::collections::LinkedList;
use ::config::{
    kernel::{
        COND_OPEN_MAX,
        MUTEX_OPEN_MAX,
    },
    memory_layout::{
        USER_MMIO_BASE_RAW,
        USER_MMIO_END_RAW,
    },
};
use ::sorted_vec::SortedVec;
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    event::Event,
    ipc::Message,
    pm::{
        Capability,
        ConditionAddress,
        MutexAddress,
        ProcessIdentifier,
        SigSet,
        ThreadIdentifier,
        SIGALRM,
        SIGCONT,
        SIGKILL,
        SIGSTOP,
        SIGTSTP,
        SIGTTIN,
        SIGTTOU,
    },
    time::SystemTime,
    ExitStatus,
};

//==================================================================================================
// Exports
//==================================================================================================

pub use interrupted::InterruptedProcess;
pub use mmio::AttachedMmio;
pub use runnable::RunnableProcess;
pub use running::RunningProcess;
pub use signal::exception_to_signal;
pub use sleeping::SleepingProcess;
pub use stacks::ThreadStacks;
#[cfg(feature = "test")]
pub(super) use test::test;
pub use zombie::ZombieProcess;
pub(crate) use zombie::{
    PendingProcessTermination,
    ZombieProcessTransition,
};

///
/// # Description
///
/// Reports whether an ownership guard matches the event being unregistered. Scheduling events are
/// owned as a single class, so any scheduling guard matches a scheduling unregistration; other
/// events match exactly.
///
/// # Parameters
///
/// - `owned`: Event carried by the ownership guard.
/// - `requested`: Event being unregistered.
///
/// # Returns
///
/// `true` if the guard matches the requested event, otherwise `false`.
///
pub(crate) fn event_guard_matches(owned: &Event, requested: &Event) -> bool {
    match requested {
        Event::Scheduling(_) => matches!(owned, Event::Scheduling(_)),
        _ => owned == requested,
    }
}

//==================================================================================================
// ProcessRefMut
//==================================================================================================

pub enum ProcessRefMut<'a> {
    Runnable(&'a mut RunnableProcess),
    Running(&'a mut RunningProcess),
    Sleeping(&'a mut SleepingProcess),
    Interrupted(&'a mut InterruptedProcess),
    Zombie(&'a mut ZombieProcess),
}

impl ProcessRefMut<'_> {
    pub fn state_mut(&mut self) -> &mut ProcessState {
        match self {
            ProcessRefMut::Runnable(process) => process.state_mut(),
            ProcessRefMut::Running(process) => process.state_mut(),
            ProcessRefMut::Sleeping(process) => process.state_mut(),
            ProcessRefMut::Interrupted(process) => process.state_mut(),
            ProcessRefMut::Zombie(process) => process.state_mut(),
        }
    }

    ///
    /// # Description
    ///
    /// Finds a mutable reference to a thread by identifier, searching across all process states.
    ///
    /// # Parameters
    ///
    /// - `tid`: Identifier of the thread to find.
    ///
    /// # Returns
    ///
    /// If found, returns `Some` with a mutable thread reference. Otherwise, returns `None`.
    ///
    pub fn find_thread_mut(&mut self, tid: ThreadIdentifier) -> Option<ThreadRefMut<'_>> {
        match self {
            ProcessRefMut::Runnable(process) => process.find_thread_mut(tid),
            ProcessRefMut::Running(process) => process.find_thread_mut(tid),
            ProcessRefMut::Sleeping(process) => process.find_thread_mut(tid),
            ProcessRefMut::Interrupted(process) => process.find_thread_mut(tid),
            ProcessRefMut::Zombie(process) => process.find_thread_mut(tid),
        }
    }

    /// Visits every live thread without changing its scheduling state. Zombies are excluded.
    pub(crate) fn for_each_live_thread_mut(&mut self, visit: impl FnMut(ThreadRefMut<'_>)) {
        match self {
            Self::Runnable(process) => process.for_each_live_thread_mut(visit),
            Self::Running(process) => process.for_each_live_thread_mut(visit),
            Self::Sleeping(process) => process.for_each_live_thread_mut(visit),
            Self::Interrupted(process) => process.for_each_live_thread_mut(visit),
            Self::Zombie(_) => {},
        }
    }

    /// Returns the signals blocked by every live thread, or all signals if none remain.
    pub(crate) fn blocked_by_all(&mut self) -> SigSet {
        let mut blocked: SigSet = SigSet::MAX;
        self.for_each_live_thread_mut(|mut thread| {
            blocked &= thread.thread_state_mut().blocked();
        });
        blocked
    }

    ///
    /// # Description
    ///
    /// Returns the signals that stay pending once they are generated for the process, whatever
    /// their actions: those that every live thread blocks, and those that a thread waits for in
    /// `sigtimedwait()`. Their actions are decided once they become deliverable, or they are taken.
    ///
    /// # Returns
    ///
    /// The set of signals, which never includes `SIGKILL` or `SIGSTOP`.
    ///
    pub(crate) fn kept_signals(&mut self) -> SigSet {
        let mut awaited: SigSet = 0;
        self.for_each_live_thread_mut(|thread| {
            if let ThreadRefMut::Sleeping(thread) = thread {
                awaited |= thread.thread_state().awaited();
            }
        });
        (self.blocked_by_all() | awaited) & !UNBLOCKABLE
    }

    ///
    /// # Description
    ///
    /// Returns a sleeping thread that waits for a signal in `sigtimedwait()`, so that it takes the
    /// signal once it is generated.
    ///
    /// # Parameters
    ///
    /// - `target`: The thread that the signal is directed at, or [`None`] for a signal directed at
    ///   the process, which any thread may take.
    /// - `signum`: The signal number (1-based).
    ///
    /// # Returns
    ///
    /// The identifier of the thread, or [`None`] if no thread that may take the signal waits for it.
    ///
    pub(crate) fn signal_waiter(
        &mut self,
        target: Option<ThreadIdentifier>,
        signum: usize,
    ) -> Option<ThreadIdentifier> {
        let bit: SigSet = 1u64 << (signum - 1);
        let mut waiter: Option<ThreadIdentifier> = None;
        self.for_each_live_thread_mut(|thread| {
            if let ThreadRefMut::Sleeping(thread) = thread {
                if waiter.is_none()
                    && (thread.thread_state().awaited() & bit) != 0
                    && target.is_none_or(|tid| tid == thread.id())
                {
                    waiter = Some(thread.id());
                }
            }
        });
        waiter
    }

    /// Discards a signal from the process-directed and every live thread-directed pending set.
    pub(crate) fn discard_pending(&mut self, signum: usize) {
        self.state_mut().signals_mut().clear_pending(signum);
        self.for_each_live_thread_mut(|mut thread| {
            thread.thread_state_mut().clear_pending(signum);
        });
    }

    ///
    /// # Description
    ///
    /// Applies the effects that generating signals has on job control, whatever their dispositions
    /// and masks: `SIGCONT` continues the process and discards its pending stop signals, a stop
    /// signal discards its pending `SIGCONT`, and `SIGKILL` continues the process, so that it runs
    /// to take the default action of the signal. When `SIGCONT` and a stop signal are generated in
    /// turn, their effects must be applied in turn.
    ///
    /// # Parameters
    ///
    /// - `generated`: Signals generated for the process.
    ///
    pub(crate) fn apply_job_control(&mut self, generated: SigSet) {
        let stop_signals: [usize; 4] = [SIGSTOP, SIGTSTP, SIGTTIN, SIGTTOU];
        if (generated & (1u64 << (SIGCONT - 1))) != 0 {
            for signum in stop_signals {
                self.discard_pending(signum);
            }
        }
        if stop_signals
            .iter()
            .any(|&signum| (generated & (1u64 << (signum - 1))) != 0)
        {
            self.discard_pending(SIGCONT);
        }
        let continued: SigSet = (1u64 << (SIGCONT - 1)) | (1u64 << (SIGKILL - 1));
        if (generated & continued) != 0 && self.state_mut().is_stopped() {
            self.state_mut().set_stopped(false);
            let pid: ProcessIdentifier = self.state_mut().pid();
            trace!("continued process (pid={pid:?})");
        }
    }

    /// Returns the current times of the clocks against which the timers of the process are
    /// measured, given the current wall-clock time. A running process is first charged for the CPU
    /// time of its running thread, so that its CPU-time clock is exact.
    pub(crate) fn timer_now(&mut self, realtime: SystemTime) -> TimerNow {
        let cpu_time_ns: u64 = match self {
            Self::Running(process) => process.cpu_times_ns().0,
            process => process.state_mut().cpu_time_ns(),
        };
        TimerNow::new(realtime, clock::monotonic(), clock::from_nanoseconds(cpu_time_ns))
    }

    /// Expires the due timers of the process: the alarm (see [`Self::expire_alarm`]), and the POSIX
    /// timers (see [`Self::expire_posix_timers`]).
    pub(crate) fn expire_timers(&mut self, now: SystemTime) {
        self.expire_alarm(now);
        if self.state_mut().signals().timers().has_posix_timers() {
            let now: TimerNow = self.timer_now(now);
            self.expire_posix_timers(&now);
        }
    }

    /// Expires the alarm of the process if it is due (see [`SignalControl::expire_alarm`]). As for
    /// `kill()`, an ignored `SIGALRM` stays pending if it is kept (see [`Self::kept_signals`]).
    pub(crate) fn expire_alarm(&mut self, now: SystemTime) {
        // Only a due alarm needs the masks of the threads.
        let due: bool = self
            .state_mut()
            .signals()
            .timers()
            .alarm()
            .is_some_and(|deadline| now >= deadline);
        if !due {
            return;
        }
        let kept: bool = (self.kept_signals() & (1u64 << (SIGALRM - 1))) != 0;
        self.state_mut().signals_mut().expire_alarm(now, kept);
    }

    /// Expires the due POSIX timers of the process at `now`, whose signals have the effects of
    /// `kill()`. They first take their effects on job control (see [`Self::apply_job_control`]),
    /// `SIGCONT` before the stop signals that expire along with it. Then they queue the
    /// notifications of their timers, or take their default actions at once (see
    /// [`SignalControl::expire_posix_timers`]): a stop signal stops the process, unless the process
    /// has to die (see [`ProcessState::set_stopped`]).
    pub(crate) fn expire_posix_timers(&mut self, now: &TimerNow) {
        let generated: SigSet = self.state_mut().signals().timers().due_signals(now);
        let continued: SigSet = generated & ((1u64 << (SIGCONT - 1)) | (1u64 << (SIGKILL - 1)));
        self.apply_job_control(continued);
        let kept: SigSet = self.kept_signals();
        let stops: SigSet = self
            .state_mut()
            .signals_mut()
            .expire_posix_timers(now, kept);
        self.apply_job_control(generated & !continued);
        if stops != 0 && self.state_mut().set_stopped(true) {
            let pid: ProcessIdentifier = self.state_mut().pid();
            trace!("stopped by timer signal (pid={pid:?}, signals={stops:#x})");
        }
    }

    ///
    /// # Description
    ///
    /// Selects the next pending signal whose default action a thread permits, and discards the
    /// pending ignored signals that it permits on the way. A signal that the masks block stays
    /// pending, whatever its action, until it becomes deliverable or a thread takes it. A pending
    /// `SIGCONT` with its default action is discarded as an ignored signal is, as it continued the
    /// process when it was generated.
    ///
    /// # Parameters
    ///
    /// - `tid`: Identifier of the thread.
    /// - `blocked`: The blocked mask of the thread.
    /// - `thread_pending`: The signals pending against the thread.
    ///
    /// # Returns
    ///
    /// The signal and its terminating or stopping default action, or [`None`] if no pending default
    /// action is deliverable.
    ///
    pub(crate) fn next_pending_default(
        &mut self,
        tid: ThreadIdentifier,
        blocked: SigSet,
        thread_pending: SigSet,
    ) -> Option<(usize, DefaultAction)> {
        let process_pending: SigSet = self.state_mut().signals_mut().pending();
        let pending: SigSet = process_pending | thread_pending;
        if pending == 0 {
            return None;
        }
        let all_blocked: SigSet = self.blocked_by_all() & !UNBLOCKABLE;
        let process_deliverable: SigSet = process_pending & !all_blocked;
        let thread_deliverable: SigSet = thread_pending & !blocked;
        let mut deliverable: SigSet = process_deliverable | thread_deliverable;
        while deliverable != 0 {
            let signum: usize = (deliverable.trailing_zeros() as usize) + 1;
            let bit: SigSet = 1u64 << (signum - 1);
            deliverable &= !bit;
            let action: DefaultAction = match self.state_mut().signals_mut().disposition(signum) {
                Some(SignalDisposition::Ignore) => DefaultAction::Ignore,
                Some(SignalDisposition::Default) => default_action(signum),
                Some(SignalDisposition::Handler(_)) | None => continue,
            };
            if !matches!(action, DefaultAction::Ignore | DefaultAction::Continue) {
                return Some((signum, action));
            }
            // Discard only the deliverable instances, as the blocked ones stay pending.
            if (process_deliverable & bit) != 0 {
                self.state_mut().signals_mut().clear_pending(signum);
            }
            if (thread_deliverable & bit) != 0 {
                if let Some(mut thread) = self.find_thread_mut(tid) {
                    thread.thread_state_mut().clear_pending(signum);
                }
            }
        }
        None
    }
}

pub enum ProcessRef<'a> {
    Runnable(&'a RunnableProcess),
    Running(&'a RunningProcess),
    Sleeping(&'a SleepingProcess),
    Interrupted(&'a InterruptedProcess),
    Zombie(&'a ZombieProcess),
}

impl ProcessRef<'_> {
    pub fn state(&self) -> &ProcessState {
        match self {
            ProcessRef::Runnable(process) => process.state(),
            ProcessRef::Running(process) => process.state(),
            ProcessRef::Sleeping(process) => process.state(),
            ProcessRef::Interrupted(process) => process.state(),
            ProcessRef::Zombie(process) => process.state(),
        }
    }

    ///
    /// # Description
    ///
    /// Finds an immutable reference to a thread by identifier, searching across all process states.
    ///
    /// # Parameters
    ///
    /// - `tid`: Identifier of the thread to find.
    ///
    /// # Returns
    ///
    /// If found, returns `Some` with a thread reference. Otherwise, returns `None`.
    ///
    pub fn find_thread(&self, tid: ThreadIdentifier) -> Option<ThreadRef<'_>> {
        match self {
            ProcessRef::Runnable(process) => process.find_thread(tid),
            ProcessRef::Running(process) => process.find_thread(tid),
            ProcessRef::Sleeping(process) => process.find_thread(tid),
            ProcessRef::Interrupted(process) => process.find_thread(tid),
            ProcessRef::Zombie(process) => process.find_thread(tid),
        }
    }
}

//==================================================================================================
// Process
//==================================================================================================

///
/// # Description
///
/// A type that represents the inner state of a process.
///
pub struct ProcessState {
    /// Process identifier.
    pid: ProcessIdentifier,
    /// Process identifier of the parent process.
    parent: ProcessIdentifier,
    /// Capacity reserved for this process's future lifecycle termination record. The kernel process
    /// has no credit because it has no lifecycle creation or termination record.
    termination_credit: Option<LifecycleTerminationCredit>,
    /// Capabilities.
    capabilities: Capabilities,
    /// Memory address space.
    vmem: Vmem,
    /// Stacks of the threads, whose pages are mapped on demand.
    stacks: ThreadStacks,
    /// Event ownerships.
    events: LinkedList<EventOwnership>,
    /// Incoming messages.
    mailbox: Mailbox,
    /// Next event-service class considered by this process.
    delivery_cursor: usize,
    /// Memory mapped I/O regions, with the addresses where they are mapped in the MMIO window.
    mmio: LinkedList<AttachedMmio>,
    /// I/O ports.
    pmio: LinkedList<AnyIoPort>,
    /// Mutexes, sorted by user address for binary search. The table holds at most
    /// `MUTEX_OPEN_MAX` entries, so one compact buffer stores it.
    mutexes: SortedVec<MutexEntry>,
    /// Condition variables, sorted by user address for binary search. The table holds at most
    /// `COND_OPEN_MAX` entries, so one compact buffer stores it.
    conditions: SortedVec<CondEntry>,
    /// Pending exit status set when `exit()` is called with threads still running.
    pending_exit_status: Option<ExitStatus>,
    /// Per-process signal control block.
    ///
    /// Holds the process-wide signal dispositions installed via `sigaction()`.
    signals: SignalControl,
    /// Job-control stopped flag. Set when a stop signal (`SIGSTOP`/`SIGTSTP`/`SIGTTIN`/`SIGTTOU`)
    /// suspends the process and cleared when `SIGCONT` resumes it. A stopped process is skipped by
    /// the scheduler — none of its threads run — until it is continued, modelling the POSIX
    /// *stopped* state without a dedicated scheduling list.
    stopped: bool,
    /// Whether the process is terminating: the kernel terminated it, or one of its threads exited
    /// it, and its remaining threads only run to finish its exit. It is never cleared.
    terminating: bool,
    /// CPU time charged to all threads of the process, including terminated ones, in nanoseconds.
    cpu_time_ns: u64,
    /// CPU time of the terminated children that the process waited for, including that of the
    /// terminated children that they waited for, in nanoseconds.
    children_cpu_time_ns: u64,
}

impl ProcessState {
    pub(super) fn new(
        pid: ProcessIdentifier,
        parent: ProcessIdentifier,
        termination_credit: Option<LifecycleTerminationCredit>,
        vmem: Vmem,
    ) -> Self {
        Self {
            pid,
            parent,
            termination_credit,
            capabilities: Capabilities::default(),
            vmem,
            stacks: ThreadStacks::new(),
            events: LinkedList::new(),
            mailbox: Mailbox::default(),
            delivery_cursor: 0,
            mmio: LinkedList::new(),
            pmio: LinkedList::new(),
            mutexes: SortedVec::new(),
            conditions: SortedVec::new(),
            pending_exit_status: None,
            signals: SignalControl::default(),
            stopped: false,
            terminating: false,
            cpu_time_ns: 0,
            children_cpu_time_ns: 0,
        }
    }

    pub fn pid(&self) -> ProcessIdentifier {
        self.pid
    }

    ///
    /// # Description
    ///
    /// Returns the CPU time charged to the process.
    ///
    /// # Returns
    ///
    /// The CPU time charged to all threads of the process, in nanoseconds.
    ///
    pub fn cpu_time_ns(&self) -> u64 {
        self.cpu_time_ns
    }

    ///
    /// # Description
    ///
    /// Adds CPU time charged to one of the threads of the process.
    ///
    /// # Parameters
    ///
    /// - `elapsed_ns`: CPU time to add, in nanoseconds.
    ///
    pub(super) fn add_cpu_time_ns(&mut self, elapsed_ns: u64) {
        self.cpu_time_ns = self.cpu_time_ns.saturating_add(elapsed_ns);
    }

    ///
    /// # Description
    ///
    /// Returns the CPU time of the terminated children that the process waited for.
    ///
    /// # Returns
    ///
    /// The CPU time of the terminated children that the process waited for, including that of the
    /// terminated children that they waited for, in nanoseconds.
    ///
    pub fn children_cpu_time_ns(&self) -> u64 {
        self.children_cpu_time_ns
    }

    ///
    /// # Description
    ///
    /// Adds the CPU time of a terminated child that the process waited for.
    ///
    /// # Parameters
    ///
    /// - `cpu_time_ns`: CPU time of the child, including that of the terminated children that it
    ///   waited for, in nanoseconds.
    ///
    pub(super) fn add_children_cpu_time_ns(&mut self, cpu_time_ns: u64) {
        self.children_cpu_time_ns = self.children_cpu_time_ns.saturating_add(cpu_time_ns);
    }

    ///
    /// # Description
    ///
    /// Returns the CPU time charged to the process and to the terminated children that it waited
    /// for, which its parent accounts when it waits for the process.
    ///
    /// # Returns
    ///
    /// The CPU time of the process and of the terminated children that it waited for, in
    /// nanoseconds.
    ///
    pub fn cpu_time_with_children_ns(&self) -> u64 {
        self.cpu_time_ns.saturating_add(self.children_cpu_time_ns)
    }

    pub fn ppid(&self) -> ProcessIdentifier {
        self.parent
    }

    /// Takes the capacity credit reserved for this process's termination record.
    pub(super) fn take_termination_credit(&mut self) -> Option<LifecycleTerminationCredit> {
        self.termination_credit.take()
    }

    ///
    /// # Description
    ///
    /// Installs the capacity credit reserved for this process's termination record.
    ///
    /// # Parameters
    ///
    /// - `credit`: The capacity credit to install for the process's future termination record.
    ///
    /// # Panics
    ///
    /// This function panics if a termination credit is already installed.
    ///
    fn install_termination_credit(&mut self, credit: LifecycleTerminationCredit) {
        assert!(
            self.termination_credit.is_none(),
            "process termination credit was already installed"
        );
        self.termination_credit = Some(credit);
    }

    ///
    /// # Description
    ///
    /// Sets the pending exit status for the process if one is not already set. This is used
    /// when a thread calls `exit()` to terminate the process, but there are other threads that
    /// need to be terminated first. The exit status from the first thread that called `exit()`
    /// is preserved and used as the final process exit status.
    ///
    /// If a pending exit status is already set (from an earlier `exit()` call), this function
    /// does nothing, ensuring that the original exit status is not overwritten by subsequent
    /// threads being terminated.
    ///
    /// # Parameters
    ///
    /// - `status`: The exit status to store (only if not already set).
    ///
    pub fn set_pending_exit_status(&mut self, status: ExitStatus) {
        if self.pending_exit_status.is_none() {
            self.pending_exit_status = Some(status);
        }
    }

    ///
    /// # Description
    ///
    /// Takes the pending exit status, if any. Returns the stored exit status and clears it.
    /// This is called when the last thread in the process terminates to retrieve the exit
    /// status that was set by the thread that originally called `exit()`.
    ///
    /// # Returns
    ///
    /// The pending exit status if one was set, otherwise `None`.
    ///
    pub fn take_pending_exit_status(&mut self) -> Option<ExitStatus> {
        self.pending_exit_status.take()
    }

    pub fn set_capability(&mut self, capability: Capability) {
        self.capabilities.set(capability)
    }

    pub fn clear_capability(&mut self, capability: Capability) {
        self.capabilities.clear(capability)
    }

    pub fn has_capability(&self, capability: Capability) -> bool {
        self.capabilities.has(capability)
    }

    pub fn vmem(&self) -> &Vmem {
        &self.vmem
    }

    pub fn vmem_mut(&mut self) -> &mut Vmem {
        &mut self.vmem
    }

    ///
    /// # Description
    ///
    /// Returns the stacks of the threads of the process.
    ///
    /// # Returns
    ///
    /// A reference to the [`ThreadStacks`] of this process.
    ///
    pub fn stacks(&self) -> &ThreadStacks {
        &self.stacks
    }

    ///
    /// # Description
    ///
    /// Returns the stacks of the threads of the process.
    ///
    /// # Returns
    ///
    /// A mutable reference to the [`ThreadStacks`] of this process.
    ///
    pub fn stacks_mut(&mut self) -> &mut ThreadStacks {
        &mut self.stacks
    }

    ///
    /// # Description
    ///
    /// Returns a mutable reference to the per-process signal control block.
    ///
    /// # Returns
    ///
    /// A mutable reference to the [`SignalControl`] of this process.
    ///
    pub fn signals_mut(&mut self) -> &mut SignalControl {
        &mut self.signals
    }

    ///
    /// # Description
    ///
    /// Returns an immutable reference to the per-process signal control block.
    ///
    /// # Returns
    ///
    /// An immutable reference to the [`SignalControl`] of this process.
    ///
    pub fn signals(&self) -> &SignalControl {
        &self.signals
    }

    ///
    /// # Description
    ///
    /// Replaces the per-process signal control block.
    ///
    /// Used by `fork()` to install the dispositions and restorer inherited from the parent into the
    /// freshly created child.
    ///
    /// # Parameters
    ///
    /// - `signals`: The signal control block to install.
    ///
    pub fn set_signals(&mut self, signals: SignalControl) {
        self.signals = signals;
    }

    ///
    /// # Description
    ///
    /// Reports whether the process is job-control *stopped*.
    ///
    /// # Returns
    ///
    /// `true` if the process is stopped (and therefore not schedulable until continued), `false`
    /// otherwise.
    ///
    pub fn is_stopped(&self) -> bool {
        self.stopped
    }

    ///
    /// # Description
    ///
    /// Sets or clears the job-control *stopped* flag of the process.
    ///
    /// While set, the scheduler skips the process so none of its threads run; clearing it (on
    /// `SIGCONT`) makes the process schedulable again, resuming its threads from where they were
    /// suspended.
    ///
    /// A process that has to die does not stop, as it must run to finish its exit: one that is
    /// terminating (see [`Self::set_terminating`]), or that a pending `SIGKILL` terminates once it
    /// runs.
    ///
    /// # Parameters
    ///
    /// - `stopped`: `true` to stop the process, `false` to continue it.
    ///
    /// # Returns
    ///
    /// `true` if the process is now stopped, `false` otherwise.
    ///
    pub fn set_stopped(&mut self, stopped: bool) -> bool {
        let killed: bool = (self.signals.pending() & (1u64 << (SIGKILL - 1))) != 0;
        self.stopped = stopped && !self.terminating && !killed;
        self.stopped
    }

    ///
    /// # Description
    ///
    /// Marks the process as terminating, and continues it if it is stopped. From then on, its
    /// remaining threads only run to finish its exit, so stop signals no longer stop it (see
    /// [`Self::set_stopped`]).
    ///
    pub fn set_terminating(&mut self) {
        self.terminating = true;
        self.stopped = false;
    }

    ///
    /// # Description
    ///
    /// Replaces the process's address space with `vmem`, returning the previous one.
    ///
    /// This is used by `execv()` to install a freshly built image's address space while keeping
    /// the rest of the process state (identity, capabilities) intact. The caller is responsible
    /// for reclaiming the returned address space once it is no longer the active one (i.e. after
    /// the context switch into the new image has loaded the new page directory).
    ///
    /// # Parameters
    ///
    /// - `vmem`: The new address space to install.
    ///
    /// # Returns
    ///
    /// The address space that was previously installed.
    ///
    pub fn replace_vmem(&mut self, vmem: Vmem) -> Vmem {
        core::mem::replace(&mut self.vmem, vmem)
    }

    ///
    /// # Description
    ///
    /// Discards the mutexes and condition variables of the process, as part of an `execv()` image
    /// replacement. They are keyed by user addresses of the outgoing image, and the new image must
    /// start without any synchronization object of the outgoing one.
    ///
    /// The caller must ensure that no thread waits on these objects, which holds for the
    /// single-threaded process that `execv()` requires. A mutex that the calling thread holds stays
    /// alive in its guard until that thread is reaped, but the new image no longer reaches it.
    ///
    fn discard_sync_objects(&mut self) {
        self.mutexes.clear();
        self.conditions.clear();
    }

    ///
    /// # Description
    ///
    /// Checks whether the process owns any "special" resources, which a copy of the process could
    /// not share and which cannot be carried across an image replacement. A process is considered
    /// to own special resources when it holds any of the following:
    ///
    /// - One or more allocated memory-mapped I/O regions.
    /// - One or more allocated port-mapped I/O ports.
    /// - One or more event ownerships.
    /// - One or more in-flight (buffered) inter-process messages in its mailbox.
    ///
    /// Mutexes and condition variables are intentionally excluded because their addresses
    /// alias user-space objects and are recreated lazily on access from the cloned address
    /// space. Resources covered above, by contrast, are uniquely owned by the parent and
    /// cannot be safely transferred to a child via address-space cloning alone.
    ///
    /// Image replacement refuses a process that owns special resources. Duplication checks the
    /// narrower [`Self::has_special_resources_for`] instead, which counts only the buffered
    /// messages that the duplicating thread could receive. The two agree for a single-threaded
    /// process, because the messages of a thread are deleted when it exits.
    ///
    /// # Scope
    ///
    /// This predicate only inspects per-process state. It does **not** inspect global state
    /// such as the rendezvous lists used by `push`/`pull`; threads belonging to this process
    /// that are currently sleeping on a rendezvous are not tracked here. Such pending
    /// rendezvous reference user buffers in the parent's address space only, so they remain
    /// correct after duplication: copy-on-write resolution on the kernel-side write paths
    /// (`vmcopy_user_to_user`, `copy_to_user_unaligned`) ensures wake-up writes hit the
    /// parent's private frames, not the child's.
    ///
    /// # Returns
    ///
    /// `true` if the process owns any of the resources listed above, otherwise `false`.
    ///
    pub fn has_special_resources(&self) -> bool {
        self.has_exclusive_resources() || !self.mailbox.is_empty()
    }

    ///
    /// # Description
    ///
    /// Checks whether the process owns any "special" resources that prevent a thread from
    /// duplicating it. These are the resources that [`Self::has_special_resources`] reports,
    /// except that a buffered message counts only if the duplicating thread could receive it,
    /// that is, if it is addressed to that thread or to the whole process. A copy of the process
    /// has a copy of the duplicating thread only, so the messages addressed to other threads
    /// stay with the process, whose threads receive them as usual.
    ///
    /// # Parameters
    ///
    /// - `tid`: Identifier of the thread that duplicates the process.
    ///
    /// # Returns
    ///
    /// `true` if the process owns memory-mapped I/O regions, port-mapped I/O ports, or event
    /// ownerships, or buffers a message that `tid` could receive, otherwise `false`.
    ///
    pub fn has_special_resources_for(&self, tid: ThreadIdentifier) -> bool {
        self.has_exclusive_resources() || self.mailbox.has_message_for(tid)
    }

    ///
    /// # Description
    ///
    /// Checks whether the process owns resources that only it may hold, and that a copy of the
    /// process could therefore not share: allocated memory-mapped I/O regions, allocated
    /// port-mapped I/O ports, or event ownerships.
    ///
    /// # Returns
    ///
    /// `true` if the process owns any of the resources listed above, otherwise `false`.
    ///
    fn has_exclusive_resources(&self) -> bool {
        !self.mmio.is_empty() || !self.pmio.is_empty() || !self.events.is_empty()
    }

    ///
    /// # Description
    ///
    /// Copies data from the user space of the process to kernel space, as
    /// [`Vmem::copy_from_user_unaligned`] does, but first maps the pages of the source that lie on a
    /// stack and are not mapped yet (see [`ThreadStacks`]). Pages are looked up only if the copy
    /// finds one that is not mapped, so that copies from mapped pages cost nothing more.
    ///
    /// # Parameters
    ///
    /// - `dst`: Destination address in kernel space.
    /// - `src`: Source address in user space.
    /// - `size`: Number of bytes to copy.
    ///
    /// # Returns
    ///
    /// Upon successful completion, empty is returned. Upon failure, an error is returned instead.
    ///
    pub fn copy_from_user_unaligned(
        &mut self,
        dst: VirtualAddress,
        src: VirtualAddress,
        size: usize,
    ) -> Result<(), Error> {
        let stacks: &ThreadStacks = &self.stacks;
        self.vmem
            .copy_from_user_unaligned_or_else(dst, src, size, |vmem: &mut Vmem| {
                stacks.back(vmem, src, size)
            })
    }

    ///
    /// # Description
    ///
    /// Copies data from kernel space to the user space of the process, as
    /// [`Vmem::copy_to_user_unaligned`] does, but first maps the pages of the destination that lie
    /// on a stack and are not mapped yet (see [`ThreadStacks`]). Pages are looked up only if the
    /// check of the destination finds one that is not mapped, so that copies to mapped pages cost
    /// nothing more.
    ///
    /// # Parameters
    ///
    /// - `dst`: Destination address in user space.
    /// - `src`: Source address in kernel space.
    /// - `size`: Number of bytes to copy.
    ///
    /// # Returns
    ///
    /// Upon successful completion, empty is returned. Upon failure, an error is returned instead.
    ///
    pub fn copy_to_user_unaligned(
        &mut self,
        dst: VirtualAddress,
        src: VirtualAddress,
        size: usize,
    ) -> Result<(), Error> {
        let stacks: &ThreadStacks = &self.stacks;
        self.vmem
            .copy_to_user_unaligned_or_else(dst, src, size, |vmem: &mut Vmem| {
                stacks.back(vmem, dst, size)
            })
    }

    ///
    /// # Description
    ///
    /// Checks whether a user region is mapped and writable, and whether any page of it is
    /// copy-on-write, as [`Vmem::check_user_region_writable`] does, once the pages of the region
    /// that lie on a stack and are not mapped yet are mapped (see [`ThreadStacks`]).
    ///
    /// # Parameters
    ///
    /// - `start`: Starting virtual address of the region.
    /// - `size`: Size of the region in bytes.
    ///
    /// # Returns
    ///
    /// `None` if the region is not writable. Otherwise, `Some(true)` if a page of it is
    /// copy-on-write, and `Some(false)` if none is.
    ///
    pub fn check_user_region_writable(
        &mut self,
        start: VirtualAddress,
        size: usize,
    ) -> Option<bool> {
        let mut checked: Option<bool> = self.vmem.check_user_region_writable(start, size);
        if checked.is_none() && self.back_stack_pages(start, size) {
            checked = self.vmem.check_user_region_writable(start, size);
        }
        checked
    }

    ///
    /// # Description
    ///
    /// Maps, zeroed, the pages of a user region that lie on a stack but are not mapped yet (see
    /// [`ThreadStacks::back`]).
    ///
    /// # Parameters
    ///
    /// - `start`: Starting virtual address of the region.
    /// - `size`: Size of the region in bytes.
    ///
    /// # Returns
    ///
    /// `true` if a page was mapped, `false` otherwise.
    ///
    pub fn back_stack_pages(&mut self, start: VirtualAddress, size: usize) -> bool {
        self.stacks.back(&mut self.vmem, start, size)
    }

    pub fn add_event(&mut self, ownership: EventOwnership) {
        self.events.push_back(ownership)
    }

    ///
    /// # Description
    ///
    /// Removes the ownership guards that match an event being unregistered.
    ///
    /// # Parameters
    ///
    /// - `ev`: Event being unregistered.
    ///
    pub fn remove_event(&mut self, ev: &Event) {
        self.events
            .retain(|ownership| !event_guard_matches(ownership.event(), ev))
    }

    ///
    /// # Description
    ///
    /// Posts a message into this process's mailbox.
    ///
    /// # Parameters
    ///
    /// - `sequence`: Sequence number assigned to the message.
    /// - `message`: Message to be posted.
    ///
    pub fn post_message(&mut self, sequence: DeliverySequence, message: Message) {
        self.mailbox.send(sequence, message)
    }

    ///
    /// # Description
    ///
    /// Peeks the oldest mailbox message eligible for a thread without consuming it. A message is
    /// eligible when it is addressed either to the thread itself or to its process.
    ///
    /// # Parameters
    ///
    /// - `tid`: Identifier of the receiving thread.
    ///
    /// # Returns
    ///
    /// The selected message and its delivery sequence, or [`None`] if no mailbox message is
    /// eligible for the thread.
    ///
    pub fn peek_message(&self, tid: ThreadIdentifier) -> Option<(DeliverySequence, Message)> {
        self.mailbox.peek(tid)
    }

    ///
    /// # Description
    ///
    /// Commits delivery of a mailbox message previously selected by [`Self::peek_message`]. The
    /// selected message is removed from the mailbox only when its delivery sequence still matches
    /// the oldest message eligible for the receiving thread.
    ///
    /// # Parameters
    ///
    /// - `tid`: Identifier of the receiving thread.
    /// - `sequence`: Delivery sequence returned by [`Self::peek_message`].
    ///
    /// # Returns
    ///
    /// `true` if the selected message was removed, or `false` if no mailbox message is eligible for
    /// the thread.
    ///
    /// # Panics
    ///
    /// This function panics if an eligible message exists but `sequence` does not identify it. This
    /// indicates a stale, duplicate, or otherwise invalid delivery token.
    ///
    pub fn commit_message(&mut self, tid: ThreadIdentifier, sequence: DeliverySequence) -> bool {
        self.mailbox.commit(tid, sequence)
    }

    ///
    /// # Description
    ///
    /// Returns this process's event-service cursor.
    ///
    /// # Returns
    ///
    /// This process's event-service cursor.
    ///
    pub fn delivery_cursor(&self) -> usize {
        self.delivery_cursor
    }

    ///
    /// # Description
    ///
    /// Sets this process's event-service cursor.
    ///
    /// # Parameters
    ///
    /// - `cursor`: New event-service cursor for this process.
    ///
    pub fn set_delivery_cursor(&mut self, cursor: usize) {
        self.delivery_cursor = cursor;
    }

    /// Removes every buffered message addressed exactly to `tid`.
    pub fn purge_thread_messages(&mut self, tid: ThreadIdentifier) -> usize {
        self.mailbox.purge_thread(tid)
    }

    /// Removes every buffered message.
    pub fn purge_messages(&mut self) -> usize {
        self.mailbox.purge_all()
    }

    /// # Description
    ///
    /// Adds an MMIO region, mapped in the MMIO window of the process, to the process state.
    ///
    /// # Parameters
    ///
    /// - `attached`: The I/O memory region to add, and the address where it is mapped.
    ///
    /// # Note
    ///
    /// Tag uniqueness is enforced by [`IoMemoryAllocator`], which guarantees that no two regions
    /// with the same tag can be allocated simultaneously.
    ///
    pub fn add_mmio(&mut self, attached: AttachedMmio) {
        self.mmio.push_back(attached)
    }

    ///
    /// # Description
    ///
    /// Removes the MMIO region identified by the given tag from the process state.
    ///
    /// # Parameters
    ///
    /// - `tag`: Tag that uniquely identifies the region to remove.
    ///
    /// # Note
    ///
    /// Tag uniqueness is enforced by [`IoMemoryAllocator`], so at most one region will match.
    ///
    /// The removed region is dropped, which returns it to the allocator. Callers must therefore
    /// unmap the pages of the region from the MMIO window first.
    ///
    pub fn remove_mmio(&mut self, tag: MmioTag) {
        if let Some(index) = self.mmio.iter().position(|r| r.tag() == tag) {
            // Remove only the first region that matches the given tag.
            self.mmio.remove(index);
        }
    }

    ///
    /// # Description
    ///
    /// Removes all MMIO regions from the process state.
    ///
    /// # Returns
    ///
    /// The MMIO regions that were attached to the process. Dropping a region returns it to the
    /// allocator, so callers must unmap the pages of a region from the MMIO window before dropping
    /// it.
    ///
    pub fn take_mmio(&mut self) -> LinkedList<AttachedMmio> {
        ::core::mem::take(&mut self.mmio)
    }

    ///
    /// # Description
    ///
    /// Retrieves a reference to the MMIO region identified by the given tag.
    ///
    /// # Parameters
    ///
    /// - `tag`: Tag that uniquely identifies the region to look up.
    ///
    /// # Returns
    ///
    /// A reference to the [`AttachedMmio`] if found, or `None` otherwise.
    ///
    pub fn mmio_info(&self, tag: MmioTag) -> Option<&AttachedMmio> {
        self.mmio.iter().find(|r| r.tag() == tag)
    }

    ///
    /// # Description
    ///
    /// Finds the first range of the MMIO window of the process that is free and large enough for an
    /// MMIO region.
    ///
    /// # Parameters
    ///
    /// - `size`: Size of the region in bytes.
    ///
    /// # Returns
    ///
    /// Upon success, the address of the first range of the window that spans `size` bytes and
    /// overlaps no region attached to the process is returned. Upon failure, an error is returned
    /// instead.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::OutOfMemory`]: No range of the window is free and large enough.
    ///
    pub fn mmio_window(&self, size: usize) -> Result<PageAligned<VirtualAddress>, Error> {
        let fits = |start: usize| -> bool {
            match start.checked_add(size) {
                Some(end) if end <= USER_MMIO_END_RAW => self.mmio.iter().all(|attached| {
                    end <= attached.vaddr().into_raw_value() || start >= attached.end()
                }),
                _ => false,
            }
        };

        // The first free range starts either at the base of the window or right after a region.
        let start: Option<usize> = ::core::iter::once(USER_MMIO_BASE_RAW)
            .chain(self.mmio.iter().map(AttachedMmio::end))
            .filter(|start| fits(*start))
            .min();
        match start {
            Some(start) => PageAligned::from_raw_value(start),
            None => {
                let reason: &str = "no range of the mmio window is large enough";
                error!("{reason} (pid={:?}, size={size:#x})", self.pid);
                Err(Error::new(ErrorCode::OutOfMemory, reason))
            },
        }
    }

    pub fn add_pmio(&mut self, port: AnyIoPort) {
        self.pmio.push_back(port)
    }

    pub fn remove_pmio(&mut self, port_number: u16) -> Result<AnyIoPort, Error> {
        let index: Option<usize> = self.pmio.iter().position(|p| p.number() == port_number);
        match index {
            Some(index) => Ok(self.pmio.remove(index)),
            None => {
                let reason: &'static str = "io port not found";
                error!("{:?}", reason);
                Err(Error::new(ErrorCode::NoSuchEntry, reason))
            },
        }
    }

    fn get_pmio(&self, port_number: u16) -> Result<&AnyIoPort, Error> {
        let port: Option<&AnyIoPort> = self.pmio.iter().find(|p| p.number() == port_number);
        match port {
            Some(port) => Ok(port),
            None => {
                let reason: &'static str = "io port not found";
                error!("{:?}", reason);
                Err(Error::new(ErrorCode::NoSuchEntry, reason))
            },
        }
    }

    pub fn read_pmio(&self, port_number: u16, port_width: IoPortWidth) -> Result<u32, Error> {
        let port: &AnyIoPort = self.get_pmio(port_number)?;
        port.read(port_width)
    }

    pub fn write_pmio(
        &mut self,
        port_number: u16,
        port_width: IoPortWidth,
        value: u32,
    ) -> Result<(), Error> {
        let port: &mut AnyIoPort = self.get_pmio_mut(port_number)?;
        port.write(port_width, value)
    }

    ///
    /// # Description
    ///
    /// Returns a mutex that is associated with the given address.
    ///
    /// # Parameters
    ///
    /// - `mutex_addr`: Address of the mutex.
    ///
    /// # Returns
    ///
    /// On success, the mutex that is associated with the given address is returned.  If no mutex is
    /// associated with the given address, a new mutex is created and returned.  On failure, an
    /// error is returned instead.
    ///
    pub fn get_mutex(&mut self, mutex_addr: MutexAddress) -> Result<Mutex, Error> {
        // Check if maximum number of mutexes has been reached.
        // Only reject if the mutex is not already present, since accessing an
        // existing entry does not grow the table. Checking the size first spares
        // the lookup unless the table is full.
        if self.mutexes.len() >= MUTEX_OPEN_MAX
            && self
                .mutexes
                .lookup_by(&mutex_addr, MutexEntry::address)
                .is_none()
        {
            let reason: &'static str = "maximum number of mutexes reached";
            error!("{:?} (addr={:#x?})", reason, mutex_addr);
            return Err(Error::new(ErrorCode::OutOfMemory, reason));
        }

        Ok(self
            .mutexes
            .get_or_insert_with(&mutex_addr, MutexEntry::address, || {
                MutexEntry::new(mutex_addr, Mutex::new())
            })
            .object()
            .clone())
    }

    ///
    /// # Description
    ///
    /// Releases a mutex associated with the given address.
    ///
    /// # Parameters
    ///
    /// - `mtuex_addr`: Address of the mutex.
    ///
    /// # Returns
    ///
    /// Upon success, empty result is returned. Upon failure, an error is returned instead.
    ///
    pub fn put_mutex(&mut self, mutex_addr: MutexAddress) -> Result<(), Error> {
        // Check if mutex exists.
        let Some(entry): Option<&MutexEntry> =
            self.mutexes.lookup_by(&mutex_addr, MutexEntry::address)
        else {
            let reason: &'static str = "mutex not found";
            error!("{:?} (addr={:#x?})", reason, mutex_addr);
            return Err(Error::new(ErrorCode::NoSuchEntry, reason));
        };

        // Free the entry once only the table and the caller reference the mutex.
        if entry.object().reference_count() <= 2 {
            let _: Option<MutexEntry> = self.mutexes.remove_by(&mutex_addr, MutexEntry::address);
        }

        Ok(())
    }

    ///
    /// # Description
    ///
    /// Returns a condition variable that is associated with the given address.
    ///
    /// # Parameters
    ///
    /// - `cond_addr`: Address of the condition variable.
    ///
    /// # Returns
    ///
    /// On success, the condition variable that is associated with the given address is returned. If
    /// no condition variable is associated with the given address, a new condition variable is
    /// created and returned. On failure, an error is returned instead.
    ///
    pub fn get_cond(&mut self, cond_addr: ConditionAddress) -> Result<Condvar, Error> {
        // Check if maximum number of condition variables has been reached.
        // Only reject if the condvar is not already present, since accessing an
        // existing entry does not grow the table. Checking the size first spares
        // the lookup unless the table is full.
        if self.conditions.len() >= COND_OPEN_MAX
            && self
                .conditions
                .lookup_by(&cond_addr, CondEntry::address)
                .is_none()
        {
            let reason: &'static str = "maximum number of condition variables reached";
            error!("{:?} (addr={:#x?})", reason, cond_addr);
            return Err(Error::new(ErrorCode::OutOfMemory, reason));
        }

        Ok(self
            .conditions
            .get_or_insert_with(&cond_addr, CondEntry::address, || {
                CondEntry::new(cond_addr, Condvar::new())
            })
            .object()
            .clone())
    }

    ///
    /// # Description
    ///
    /// Releases a condition variable associated with the given address.
    ///
    /// # Parameters
    ///
    /// - `cond_addr`: Address of the condition variable.
    ///
    /// # Returns
    ///
    /// Upon success, empty result is returned. Upon failure, an error is returned instead.
    ///
    pub fn put_cond(&mut self, cond_addr: ConditionAddress) -> Result<(), Error> {
        // Check if condition variable exists.
        let Some(entry): Option<&CondEntry> =
            self.conditions.lookup_by(&cond_addr, CondEntry::address)
        else {
            let reason: &'static str = "condition variable not found";
            error!("{:?} (addr={:#x?})", reason, cond_addr);
            return Err(Error::new(ErrorCode::NoSuchEntry, reason));
        };

        // Free the entry once only the table references the condition variable.
        if entry.object().reference_count() <= 1 {
            let _: Option<CondEntry> = self.conditions.remove_by(&cond_addr, CondEntry::address);
        }

        Ok(())
    }

    fn get_pmio_mut(&mut self, port_number: u16) -> Result<&mut AnyIoPort, Error> {
        let port: Option<&mut AnyIoPort> = self.pmio.iter_mut().find(|p| p.number() == port_number);
        match port {
            Some(port) => Ok(port),
            None => {
                let reason: &'static str = "io port not found";
                error!("{:?}", reason);
                Err(Error::new(ErrorCode::NoSuchEntry, reason))
            },
        }
    }
}

impl ::core::fmt::Debug for ProcessState {
    fn fmt(&self, f: &mut ::core::fmt::Formatter) -> ::core::fmt::Result {
        write!(f, "{{ pid: {:?} }}", self.pid)
    }
}
