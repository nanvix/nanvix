// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//!
//! # Signal Waits
//!
//! A thread waits for the signals of a set in `sigtimedwait()`: it takes the lowest-numbered one
//! that is pending against it or against its process, or sleeps until one is generated. The thread
//! normally blocks these signals, so that they are taken rather than delivered. While it sleeps,
//! generating one of them wakes it up to take it, whatever the action of the signal (see
//! [`ProcessRefMut::signal_waiter`] and [`ProcessRefMut::kept_signals`]).
//!

//==================================================================================================
// Imports
//==================================================================================================

use super::ProcessManager;
use crate::pm::{
    process::state::{
        signal::{
            SignalDisposition,
            UNBLOCKABLE,
        },
        ProcessRefMut,
    },
    thread::ThreadRefMut,
};
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    pm::{
        ProcessIdentifier,
        SigInfo,
        SigSet,
        ThreadIdentifier,
        SI_TIMER,
        SI_USER,
    },
    time::SystemTime,
};

//==================================================================================================
// Implementations
//==================================================================================================

impl ProcessManager {
    ///
    /// # Description
    ///
    /// Takes the lowest-numbered pending signal of a set for a thread, whether it is pending against
    /// the thread or against its process, and whether or not the thread blocks it. The instance
    /// pending against the thread is taken first, as for a delivery. An instance pending against the
    /// process may be the notification of a POSIX timer, which reports the value of its timer. The
    /// thread may have been woken up for another signal, which then goes to another thread.
    ///
    /// # Parameters
    ///
    /// - `pid`: Identifier of the process of the thread.
    /// - `tid`: Identifier of the thread.
    /// - `set`: Signals to take. `SIGKILL` and `SIGSTOP` are never taken.
    ///
    /// # Returns
    ///
    /// Upon success, the information about the signal taken is returned, or [`None`] if no signal
    /// of `set` is pending. Upon failure, an error is returned instead.
    ///
    /// # Errors
    ///
    /// This function returns an error if the process does not exist, or if the thread is not one of
    /// its live threads.
    ///
    pub fn take_awaited_signal(
        &mut self,
        pid: ProcessIdentifier,
        tid: ThreadIdentifier,
        set: SigSet,
    ) -> Result<Option<SigInfo>, Error> {
        let mut process: ProcessRefMut = self.find_process_mut(pid)?;
        let thread_pending: SigSet = match process.find_thread_mut(tid) {
            Some(ThreadRefMut::Zombie(_)) | None => {
                let reason: &str = "no such live thread in the process";
                error!("{reason} (pid={pid:?}, tid={tid:?})");
                return Err(Error::new(ErrorCode::NoSuchEntry, reason));
            },
            Some(mut thread) => thread.thread_state_mut().pending(),
        };
        let process_pending: SigSet = process.state_mut().signals().pending();
        let candidates: SigSet = (thread_pending | process_pending) & set & !UNBLOCKABLE;
        if candidates == 0 {
            return Ok(None);
        }
        let signum: usize = (candidates.trailing_zeros() as usize) + 1;
        let value: Option<usize> = if (thread_pending & (1u64 << (signum - 1))) != 0 {
            if let Some(mut thread) = process.find_thread_mut(tid) {
                thread.thread_state_mut().clear_pending(signum);
            }
            None
        } else {
            process.state_mut().signals_mut().take_pending(signum)
        };
        self.retarget_pending_signals(pid)?;
        Ok(Some(SigInfo {
            signo: signum as u32,
            code: if value.is_some() { SI_TIMER } else { SI_USER },
            value: value.map_or(0, |value| value as u64),
        }))
    }

    ///
    /// # Description
    ///
    /// Records the signals that a thread waits for in `sigtimedwait()` while it sleeps there, so
    /// that generating one of them wakes it up.
    ///
    /// # Parameters
    ///
    /// - `tid`: Identifier of the thread.
    /// - `set`: Signals that the thread waits for, or zero once it stops waiting.
    ///
    /// # Returns
    ///
    /// Upon success, empty is returned. Upon failure, an error is returned instead.
    ///
    /// # Errors
    ///
    /// This function returns an error if the thread does not exist.
    ///
    pub fn set_awaited_signals(&mut self, tid: ThreadIdentifier, set: SigSet) -> Result<(), Error> {
        self.find_thread_mut(tid)?
            .thread_state_mut()
            .set_awaited(set & !UNBLOCKABLE);
        Ok(())
    }

    /// Hands each signal pending against a process to a sleeping thread that waits for it, or else,
    /// for a caught signal, to a thread that does not block it, as on Linux. A default action is
    /// taken once the running thread returns to user space (see
    /// [`ProcessManager::deliver_pending_default_signal`]).
    fn retarget_pending_signals(&mut self, pid: ProcessIdentifier) -> Result<(), Error> {
        let mut pending: SigSet =
            self.find_process_mut(pid)?.state_mut().signals().pending() & !UNBLOCKABLE;
        while pending != 0 {
            let signum: usize = (pending.trailing_zeros() as usize) + 1;
            pending &= pending - 1;
            let mut process: ProcessRefMut = self.find_process_mut(pid)?;
            let caught: bool = matches!(
                process.state_mut().signals().disposition(signum),
                Some(SignalDisposition::Handler(_))
            );
            match process.signal_waiter(None, signum) {
                Some(waiter) => _ = self.try_wakeup_thread(waiter),
                None if caught => self.interrupt_signal_candidate(pid, signum),
                None => {},
            }
        }
        Ok(())
    }

    ///
    /// # Description
    ///
    /// Reports whether the wait of a thread in `sigtimedwait()` times out once no signal of its set
    /// can be taken: its deadline passed, and no caught signal that it does not block ended its last
    /// sleep, which interrupts the wait instead, even if the thread runs once the deadline passed.
    ///
    /// # Parameters
    ///
    /// - `pid`: Identifier of the process of the thread.
    /// - `tid`: Identifier of the thread.
    /// - `deadline`: Deadline of the wait, if any.
    /// - `now`: Current time.
    /// - `signaled`: Whether a signal ended the last sleep of the thread.
    ///
    /// # Returns
    ///
    /// Upon success, whether the wait times out is returned. Upon failure, an error is returned
    /// instead.
    ///
    /// # Errors
    ///
    /// This function returns an error if the process or the thread does not exist.
    ///
    pub fn awaited_signal_timed_out(
        &mut self,
        pid: ProcessIdentifier,
        tid: ThreadIdentifier,
        deadline: Option<SystemTime>,
        now: SystemTime,
        signaled: bool,
    ) -> Result<bool, Error> {
        if deadline.is_none_or(|deadline| now < deadline) {
            return Ok(false);
        }
        Ok(!signaled || !self.has_pending_caught_signal(pid, tid)?)
    }
}
