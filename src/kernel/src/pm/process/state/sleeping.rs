// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::pm::{
    process::state::{
        interrupted::{
            kill_sleeping,
            InterruptedProcess,
        },
        runnable::RunnableProcess,
        ProcessRefMut,
        ProcessState,
    },
    thread::{
        InterruptReason,
        InterruptedThread,
        ReadyThread,
        SleepingThread,
        ThreadRef,
        ThreadRefMut,
        ZombieThread,
    },
};
use ::alloc::{
    boxed::Box,
    collections::vec_deque::VecDeque,
};
use ::sys::{
    pm::{
        SigSet,
        ThreadIdentifier,
    },
    time::SystemTime,
};
use ::type_safe::NonEmptyVecDeque;

//==================================================================================================
// Suspended Process
//==================================================================================================

///
/// # Description
///
/// A type that represents a process that is waiting for a condition to be satisfied.
///
#[derive(Debug)]
pub struct SleepingProcess {
    state: Box<ProcessState>,
    sleeping_threads: NonEmptyVecDeque<SleepingThread>,
    zombie_threads: Option<NonEmptyVecDeque<ZombieThread>>,
}

impl SleepingProcess {
    pub(super) fn new(
        process: Box<ProcessState>,
        sleeping_threads: NonEmptyVecDeque<SleepingThread>,
        zombie_threads: Option<NonEmptyVecDeque<ZombieThread>>,
    ) -> Self {
        Self {
            state: process,
            sleeping_threads,
            zombie_threads,
        }
    }

    pub fn state(&self) -> &ProcessState {
        &self.state
    }

    pub fn state_mut(&mut self) -> &mut ProcessState {
        &mut self.state
    }

    ///
    /// # Description
    ///
    /// Returns the identifier of a candidate thread that can take delivery of signal `signum`, i.e.
    /// a sleeping thread that does not currently block it, or that waits for it in
    /// `sigtimedwait()`. A thread-directed signal must also be pending against that thread rather
    /// than a different thread.
    ///
    /// A blocked signal must remain pending rather than interrupt a blocking call, so a thread whose
    /// mask blocks `signum` is not a valid interruption candidate, unless it waits for the signal.
    ///
    /// # Parameters
    ///
    /// - `signum`: The signal number (1-based).
    ///
    /// # Returns
    ///
    /// The identifier of a sleeping thread that does not block `signum` or waits for it, or [`None`]
    /// if every sleeping thread blocks it without waiting for it.
    ///
    pub fn candidate_tid_for(&self, signum: usize) -> Option<ThreadIdentifier> {
        let bit: u64 = 1u64 << (signum - 1);
        let process_pending: bool = (self.state.signals().pending() & bit) != 0;
        self.sleeping_threads
            .iter()
            .find(|thread| {
                let state = thread.thread_state();
                ((state.blocked() & bit) == 0 || (state.awaited() & bit) != 0)
                    && (process_pending || (state.pending() & bit) != 0)
            })
            .map(|thread| thread.id())
    }

    /// Visits the sleeping threads, excluding zombies.
    pub(super) fn for_each_live_thread_mut(&mut self, mut visit: impl FnMut(ThreadRefMut<'_>)) {
        for thread in self.sleeping_threads.iter_mut() {
            visit(ThreadRefMut::Sleeping(thread));
        }
    }

    ///
    /// # Description
    ///
    /// Terminates a suspended process so that all of its threads exit once resumed.
    ///
    /// Every sleeping thread is interrupted with [`InterruptReason::Killed`] (see
    /// [`fold_killed`](super::interrupted::fold_killed)).
    ///
    /// # Returns
    ///
    /// The interrupted process with all of its threads marked for termination.
    ///
    pub fn terminate(self) -> InterruptedProcess {
        let interrupted_threads: NonEmptyVecDeque<InterruptedThread> =
            kill_sleeping(self.sleeping_threads);
        InterruptedProcess::new(self.state, interrupted_threads, self.zombie_threads)
    }

    pub fn wakeup(mut self, tid: ThreadIdentifier) -> Result<RunnableProcess, SleepingProcess> {
        let sleeping_threads: NonEmptyVecDeque<SleepingThread> = self.sleeping_threads;

        // Search for the sleeping thread.
        match sleeping_threads.remove_if(|thread| thread.id() == tid) {
            Ok((sleeping_threads, sleeping_thread)) => {
                let ready_thread: ReadyThread = sleeping_thread.wakeup();
                Ok(RunnableProcess::from_state(
                    self.state,
                    NonEmptyVecDeque::new(ready_thread),
                    None,
                    NonEmptyVecDeque::from(sleeping_threads),
                    self.zombie_threads.take(),
                ))
            },
            Err(sleeping_threads) => {
                self.sleeping_threads = sleeping_threads;
                Err(self)
            },
        }
    }

    ///
    /// # Description
    ///
    /// Interrupts a single sleeping thread of this suspended process with the given reason, leaving
    /// any remaining threads asleep.
    ///
    /// This is the signal-interruption counterpart of [`Self::wakeup`]: where `wakeup` resumes a
    /// thread so its blocking call re-evaluates, this resumes a thread so its blocking call reports
    /// the interruption (and, for [`InterruptReason::Signaled`], returns `EINTR` or transparently
    /// restarts at the return-to-user checkpoint).
    ///
    /// # Parameters
    ///
    /// - `tid`: Identifier of the thread to interrupt.
    /// - `reason`: Reason recorded for the interruption.
    ///
    /// # Returns
    ///
    /// On success, the process is returned as an [`InterruptedProcess`] carrying the interrupted
    /// thread. If no sleeping thread matches `tid`, the unchanged [`SleepingProcess`] is returned.
    ///
    pub fn interrupt_thread(
        mut self,
        tid: ThreadIdentifier,
        reason: InterruptReason,
    ) -> Result<InterruptedProcess, SleepingProcess> {
        let sleeping_threads: NonEmptyVecDeque<SleepingThread> = self.sleeping_threads;

        // Search for the sleeping thread.
        match sleeping_threads.remove_if(|thread| thread.id() == tid) {
            Ok((sleeping_threads, sleeping_thread)) => {
                let interrupted_thread: InterruptedThread = sleeping_thread.interrupt(reason);
                Ok(InterruptedProcess::from_sleeping(
                    self.state,
                    NonEmptyVecDeque::from(sleeping_threads),
                    NonEmptyVecDeque::new(interrupted_thread),
                    self.zombie_threads.take(),
                ))
            },
            Err(sleeping_threads) => {
                self.sleeping_threads = sleeping_threads;
                Err(self)
            },
        }
    }

    ///
    /// # Description
    ///
    /// Wakes the thread that waits for the notifications of the timers that notify a thread, once
    /// it must take one (see
    /// [`TimerTable::notified_waiter`](super::signal::TimerTable::notified_waiter)). The timers
    /// must have expired first (see [`Self::wakeup_alarm`]).
    ///
    /// # Returns
    ///
    /// The process, runnable, if the waiter was woken. Otherwise, the unchanged process.
    ///
    pub fn wakeup_timer_waiter(self) -> Result<RunnableProcess, SleepingProcess> {
        match self.state.signals().timers().notified_waiter() {
            Some(tid) => self.wakeup(tid),
            None => Err(self),
        }
    }

    /// Expires the due timers of the process (see [`ProcessRefMut::expire_timers`]), and wakes the
    /// threads that they concern: a sleeping thread that can take a pending timer signal is
    /// interrupted to take it, or else every thread whose own alarm has expired times out.
    pub fn wakeup_alarm(mut self, now: SystemTime) -> Result<InterruptedProcess, SleepingProcess> {
        ProcessRefMut::Sleeping(&mut self).expire_timers(now);
        let mut wake_signals: SigSet = self.state.signals().pending_timer_signals();
        while wake_signals != 0 {
            let signum: usize = (wake_signals.trailing_zeros() as usize) + 1;
            if let Some(tid) = self.candidate_tid_for(signum) {
                return self.interrupt_thread(tid, InterruptReason::Signaled);
            }
            wake_signals &= wake_signals - 1;
        }
        let (mut sleeping_threads_to_process, sleeping_thread) = self.sleeping_threads.pop_front();

        // Check if thread has an alarm set.
        if let Some(alarm) = sleeping_thread.alarm() {
            // Check if alarm has expired.
            if now >= alarm {
                let interrupt_thread: InterruptedThread =
                    sleeping_thread.interrupt(InterruptReason::TimedOut);
                let mut interrupted_threads: NonEmptyVecDeque<InterruptedThread> =
                    NonEmptyVecDeque::new(interrupt_thread);
                let mut sleeping_threads: VecDeque<SleepingThread> = VecDeque::new();

                // Process all sleeping threads.
                while let Some(sleeping_thread) = sleeping_threads_to_process.pop_front() {
                    if let Some(alarm) = sleeping_thread.alarm() {
                        if now >= alarm {
                            interrupted_threads
                                .push_back(sleeping_thread.interrupt(InterruptReason::TimedOut));
                        } else {
                            sleeping_threads.push_back(sleeping_thread);
                        }
                    } else {
                        sleeping_threads.push_back(sleeping_thread);
                    }
                }

                return Ok(InterruptedProcess::from_sleeping(
                    self.state,
                    NonEmptyVecDeque::from(sleeping_threads),
                    interrupted_threads,
                    self.zombie_threads.take(),
                ));
            } else {
                // Alarm has not expired, fallthrough.
            }
        } else {
            // Thread does not have an alarm set, fallthrough.
        }

        let mut interrupted_threads: VecDeque<InterruptedThread> = VecDeque::new();
        let mut sleeping_threads: NonEmptyVecDeque<SleepingThread> =
            NonEmptyVecDeque::new(sleeping_thread);

        // Process all sleeping threads.
        while let Some(sleeping_thread) = sleeping_threads_to_process.pop_front() {
            if let Some(alarm) = sleeping_thread.alarm() {
                if now >= alarm {
                    interrupted_threads
                        .push_back(sleeping_thread.interrupt(InterruptReason::TimedOut));
                } else {
                    sleeping_threads.push_back(sleeping_thread);
                }
            } else {
                sleeping_threads.push_back(sleeping_thread);
            }
        }

        if let Some(interrupted_threads) = NonEmptyVecDeque::from(interrupted_threads) {
            Ok(InterruptedProcess::from_sleeping(
                self.state,
                Some(sleeping_threads),
                interrupted_threads,
                self.zombie_threads.take(),
            ))
        } else {
            self.sleeping_threads = sleeping_threads;
            Err(self)
        }
    }

    ///
    /// # Description
    ///
    /// Finds a thread in the target process.
    ///
    /// # Arguments
    ///
    /// - `tid`: Identifier of the thread to find.
    ///
    /// # Returns
    ///
    /// If a thread that matches the specified thread identifier is found, then a reference to it is
    /// returned. Otherwise, empty is returned instead.
    ///
    pub fn find_thread(&self, tid: ThreadIdentifier) -> Option<ThreadRef<'_>> {
        if let Some(thread) = self
            .sleeping_threads
            .iter()
            .find(|thread| thread.id() == tid)
        {
            return Some(ThreadRef::Sleeping(thread));
        }

        if let Some(zombie_threads) = &self.zombie_threads {
            if let Some(thread) = zombie_threads.iter().find(|thread| thread.id() == tid) {
                return Some(ThreadRef::Zombie(thread));
            }
        }

        None
    }

    ///
    /// # Description
    ///
    /// Finds a thread in the target process.
    ///
    /// # Arguments
    ///
    /// - `tid`: Identifier of the thread to find.
    ///
    /// # Returns
    ///
    /// If a thread that matches the specified thread identifier is found, then a mutable reference
    /// to it is returned. Otherwise, empty is returned instead.
    ///
    pub fn find_thread_mut(&mut self, tid: ThreadIdentifier) -> Option<ThreadRefMut<'_>> {
        if let Some(thread) = self
            .sleeping_threads
            .iter_mut()
            .find(|thread| thread.id() == tid)
        {
            return Some(ThreadRefMut::Sleeping(thread));
        }

        if let Some(zombie_threads) = &mut self.zombie_threads {
            if let Some(thread) = zombie_threads.iter_mut().find(|thread| thread.id() == tid) {
                return Some(ThreadRefMut::Zombie(thread));
            }
        }

        None
    }
}
