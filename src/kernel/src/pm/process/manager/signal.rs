// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//!
//! # Asynchronous Signal Delivery
//!
//! Glue between the process manager and the architecture-neutral [`sigframe`] logic. At every
//! return-to-user boundary — the end of a kernel call, and the return from a hardware interrupt or
//! a CPU exception — the kernel reconciles pending default actions with the live threads' masks.
//! Ignored signals are discarded once they are deliverable, as blocked signals stay pending whatever
//! their actions; deliverable default actions terminate or stop the process without requiring a
//! user-space restorer. A caught signal redirects the interrupted thread through its user-space
//! handler by:
//!
//! 1. reading the interrupted user context, either off the top of the thread's kernel stack (the
//!    hardware trap frame plus the registers preserved by the kernel-call entry stub) or from the
//!    full context saved by the interrupt and exception entry hooks,
//! 2. building a signal frame on the thread's user stack that saves that context, the FPU state,
//!    and the blocked mask, and
//! 3. rewriting the interrupted context so the return path resumes in the handler.
//!
//! The interrupt return path matters for threads that never make kernel calls: a compute-bound
//! thread is still preempted by the timer interrupt, so a signal posted while it was descheduled is
//! delivered as soon as it is rescheduled and returns from that interrupt.
//!
//! `sigreturn()` reverses the process: it validates the on-stack frame, restores the saved context,
//! FPU state, and mask, and resumes the interrupted instruction stream.
//!
//! A pending `sigsuspend()` transfers its original mask into the first successfully built signal
//! frame, leaving the temporary mask in effect for the handler. Nested frames then save their own
//! entry masks, so each return restores only its interrupted context's mask. If no restorer is
//! registered, delivery retains the pending signal and undoes any pending suspension's mask.
//!
//! A frame also records the restart of an interrupted call that its context performs once it
//! resumes, if the restart keeps a deadline: the call that delivery restarts for an `SA_RESTART`
//! handler, or the restart that `sigreturn()` armed and that the thread has not performed yet.
//! `sigreturn()` arms that restart for the next kernel call of the thread, so that a timed push or
//! pull keeps the deadline that it resolved when it started, however many times it restarts.
//!
//! [`sigframe`]: crate::pm::process::state::sigframe
//!

//==================================================================================================
// Imports
//==================================================================================================

use super::{
    r#unsafe::FPU_OWNER_TID,
    ProcessManager,
};
use crate::{
    hal::{
        arch::{
            capture_fpu,
            install_fpu,
            join_kcall_result,
            prepare_kcall_restart,
            read_trap_context,
            read_user_sp,
            redirect_to_handler,
            restore_trap_context,
            returning_to_user,
            ContextInformation,
        },
        mem::{
            Address,
            PageAligned,
        },
    },
    kcall::KcallError,
    mm::{
        VirtMemoryManager,
        Vmem,
    },
    pm::{
        clock,
        process::state::{
            sigframe::{
                self,
                build_frame,
                frame_layout,
                next_blocked,
                save_area_offset_from_sigreturn_sp,
                validate_and_restore,
                FrameLayout,
                SigFrame,
                SigFrameRestart,
                SignalCpuContext,
                FPU_AREA_SIZE,
                RETADDR_SIZE,
            },
            signal::{
                default_action,
                user_signal_info,
                DefaultAction,
                SignalControl,
                SignalDisposition,
                TimerNow,
                UNBLOCKABLE,
            },
            ProcessRef,
            ProcessRefMut,
        },
        KcallRestart,
        ORDER,
    },
};
use ::arch::mem::PAGE_SIZE;
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    event::ProcessRole,
    mm::VirtualAddress,
    pm::{
        ProcessIdentifier,
        SigInfo,
        ThreadIdentifier,
        SA_NODEFER,
        SA_RESETHAND,
        SA_RESTART,
        SA_SIGINFO,
        SIG_MAX,
    },
    time::SystemTime,
    ExitStatus,
};

//==================================================================================================
// Constants
//==================================================================================================

/// Base of the exit status of a process that the kernel spawned, other than a system daemon, that
/// the default action of a signal terminates: the signal number is added to it, as shells report a
/// process that a signal terminated (see [`ProcessManager::note_signal_termination`]).
const SIGNAL_EXIT_STATUS_BASE: u32 = 128;

//==================================================================================================
// Structures
//==================================================================================================

///
/// # Description
///
/// Outcome of evaluating signal delivery at a return-to-user checkpoint.
///
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignalDeliveryOutcome {
    /// No signal was delivered; the thread resumes normally.
    None,
    /// A signal frame was built and the thread was redirected to its handler.
    Delivered,
    /// A pending signal stopped the process; the caller must yield and retry after it is continued.
    Stopped,
    /// A pending signal has a fatal default action, or its frame could not be built safely.
    /// The caller must terminate the process.
    Escalate,
}

///
/// # Description
///
/// Outcome of evaluating a synchronous signal generated by a CPU exception on the faulting thread.
///
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncSignalOutcome {
    /// A signal frame was built; the caller must redirect the faulting context to `entry` with the
    /// stack pointer set to `frame_top`.
    Delivered {
        /// Address of the user-space signal handler to enter.
        entry: usize,
        /// Stack pointer the handler is entered with (top of the signal frame).
        frame_top: usize,
        /// User address of the embedded `siginfo` image for an `SA_SIGINFO` handler (the handler's
        /// second argument), or `0` when the handler is not `SA_SIGINFO`. Consumed by the caller to
        /// populate the handler's argument register on register-argument ABIs (x86-64); ignored on
        /// stack-argument ABIs (x86), where it is already written to the frame.
        info_ptr: usize,
        /// User address of the embedded context image for an `SA_SIGINFO` handler (the handler's
        /// third argument), or `0` when the handler is not `SA_SIGINFO`. Consumed as for `info_ptr`.
        ctx_ptr: usize,
    },
    /// No catchable handler ran; the caller must take the signal's default action and terminate the
    /// process.
    Terminate,
}

///
/// # Description
///
/// Reason a `sigreturn()` request failed.
///
// `Unsupported` is returned only on architectures without a delivery path (whose trap-frame
// accessors are inert placeholders); `Forged` only where a real frame is built and then fails
// validation. The `sigreturn()` handler matches both.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SigReturnFailure {
    /// The on-stack frame was corrupt or forged; the process must be terminated.
    Forged,
    /// `sigreturn()` is not implemented on this architecture.
    Unsupported,
}

///
/// # Description
///
/// User context interrupted at a return-to-user checkpoint, which the asynchronous-delivery path
/// snapshots into a signal frame and redirects into the handler.
///
enum InterruptedContext<'a> {
    /// Trap frame that the kernel-call entry stub leaves on top of the running thread's kernel
    /// stack.
    KernelCall {
        /// Top of the running thread's kernel stack, which holds the trap frame of the kernel call
        /// being returned from.
        esp0: usize,
        /// Value the kernel call returns to user space, saved as the interrupted accumulator so it
        /// survives the handler.
        result: i64,
    },
    /// Full context that the hardware-interrupt or exception entry hooks saved on the running
    /// thread's kernel stack.
    Trap(&'a mut ContextInformation),
}

//==================================================================================================
// Implementations
//==================================================================================================

impl InterruptedContext<'_> {
    ///
    /// # Description
    ///
    /// Snapshots the interrupted user context to save into a signal frame.
    ///
    /// # Returns
    ///
    /// The [`SignalCpuContext`] of the interrupted thread.
    ///
    fn snapshot(&self) -> SignalCpuContext {
        match self {
            // SAFETY: `esp0` is the top of the running thread's kernel stack, which holds the trap
            // frame of the kernel call being returned from.
            Self::KernelCall { esp0, result } => unsafe { read_trap_context(*esp0, *result) },
            Self::Trap(ctx) => ctx.to_signal_context(),
        }
    }

    ///
    /// # Description
    ///
    /// Replaces the value that the interrupted kernel call returns, if the context is that of a
    /// kernel call.
    ///
    /// # Parameters
    ///
    /// - `value`: Value that the kernel call returns instead.
    ///
    fn set_result(&mut self, value: i64) {
        if let Self::KernelCall { result, .. } = self {
            *result = value;
        }
    }

    ///
    /// # Description
    ///
    /// Redirects the interrupted context so that the return path resumes in a signal handler.
    ///
    /// # Parameters
    ///
    /// - `entry`: Address of the user-space signal handler.
    /// - `frame_top`: Stack pointer the handler is entered with (top of the signal frame).
    /// - `signum`: The signal number delivered to the handler.
    /// - `info_ptr`: User address of the embedded `siginfo` image (`SA_SIGINFO`), or `0`.
    /// - `ctx_ptr`: User address of the embedded context image (`SA_SIGINFO`), or `0`.
    ///
    fn redirect(
        &mut self,
        entry: usize,
        frame_top: usize,
        signum: usize,
        info_ptr: usize,
        ctx_ptr: usize,
    ) {
        match self {
            // SAFETY: as for `snapshot()`.
            Self::KernelCall { esp0, .. } => unsafe {
                redirect_to_handler(*esp0, entry, frame_top, signum, info_ptr, ctx_ptr)
            },
            Self::Trap(ctx) => {
                ctx.redirect_to_signal_handler(entry, frame_top, signum, info_ptr, ctx_ptr)
            },
        }
    }
}

impl ProcessManager {
    ///
    /// # Description
    ///
    /// Replaces a process's one-shot SIGALRM timer.
    ///
    /// # Parameters
    ///
    /// - `pid`: Calling process.
    /// - `seconds`: Delay in seconds, or zero to cancel.
    ///
    /// # Returns
    ///
    /// The previous timer's remaining seconds, rounded up, or an error on failure.
    ///
    pub fn alarm(&mut self, pid: ProcessIdentifier, seconds: u32) -> Result<u32, Error> {
        let now: SystemTime = clock::now();
        let mut process: ProcessRefMut = self.find_process_mut(pid)?;
        // A due alarm expires first, as at a scheduling point, so that SIGALRM stays pending if it
        // is kept, even if it is ignored.
        process.expire_alarm(now);
        process.state_mut().signals_mut().set_alarm(seconds, now)
    }

    ///
    /// # Description
    ///
    /// Runs an operation on the timers of a process. The timers that are due expire before and
    /// after the operation, so that it sees and leaves no expired timer. Each expiration applies
    /// the effects of the signals that it generates, in turn (see
    /// [`ProcessRefMut::expire_posix_timers`]). A running process is first charged for the CPU
    /// time of its running thread, so that its CPU-time clock is exact (see
    /// [`ProcessRefMut::timer_now`]).
    ///
    /// # Parameters
    ///
    /// - `pid`: Identifier of the process.
    /// - `operation`: Operation to run, given the signal control block of the process, which holds
    ///   its timers, and the current times of the timer clocks.
    ///
    /// # Returns
    ///
    /// The result of `operation`, or an error if the process does not exist.
    ///
    pub fn with_timers<T>(
        &mut self,
        pid: ProcessIdentifier,
        operation: impl FnOnce(&mut SignalControl, &TimerNow) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let mut process: ProcessRefMut = self.find_process_mut(pid)?;
        let now: TimerNow = process.timer_now(clock::now());
        process.expire_posix_timers(&now);
        let result: Result<T, Error> = operation(process.state_mut().signals_mut(), &now);
        process.expire_posix_timers(&now);
        result
    }

    ///
    /// # Description
    ///
    /// Ends the wait of a process for the notifications of its POSIX timers that notify a thread:
    /// the thread that waits for them is woken, to stop waiting, or else the next thread that waits
    /// stops at once (see
    /// [`TimerTable::end_wait`](crate::pm::process::state::signal::TimerTable::end_wait)).
    ///
    /// # Parameters
    ///
    /// - `pid`: Identifier of the process.
    ///
    /// # Returns
    ///
    /// Upon success, empty is returned. Otherwise, an error is returned instead.
    ///
    /// # Errors
    ///
    /// This function returns an error if the process does not exist.
    ///
    pub fn end_timer_wait(&mut self, pid: ProcessIdentifier) -> Result<(), Error> {
        let waiter: Option<ThreadIdentifier> = self
            .find_process_mut(pid)?
            .state_mut()
            .signals_mut()
            .timers_mut()
            .end_wait();
        // The waiter may not sleep yet, or not anymore, which leaves nothing to wake: it stops
        // before it sleeps again.
        if let Some(tid) = waiter {
            self.try_wakeup_thread(tid);
        }
        Ok(())
    }

    ///
    /// # Description
    ///
    /// Wakes up the wait of a process for the notifications of its POSIX timers that notify a
    /// thread: the thread that waits for them is woken, or else the next thread that waits reports
    /// the wake-up, in its turn with these notifications (see
    /// [`TimerTable::wake_wait`](crate::pm::process::state::signal::TimerTable::wake_wait)). The
    /// timers expire first, so that the wake-up comes after the notifications that they queue by
    /// now.
    ///
    /// # Parameters
    ///
    /// - `pid`: Identifier of the process.
    ///
    /// # Returns
    ///
    /// Upon success, empty is returned. Otherwise, an error is returned instead.
    ///
    /// # Errors
    ///
    /// This function returns an error if the process does not exist.
    ///
    pub fn wake_timer_wait(&mut self, pid: ProcessIdentifier) -> Result<(), Error> {
        let waiter: Option<ThreadIdentifier> =
            self.with_timers(pid, |signals, _| Ok(signals.timers_mut().wake_wait()))?;
        // As for the end of the wait, a waiter that does not sleep reports the wake-up before it
        // sleeps again.
        if let Some(tid) = waiter {
            self.try_wakeup_thread(tid);
        }
        Ok(())
    }

    ///
    /// # Description
    ///
    /// Delivers a signal that the host asks for to the initial process, as `kill()` does when the
    /// kernel posts it: the disposition and masks of the process decide whether the signal is
    /// caught, ignored, left pending, or takes its default action (see [`Self::kill`]). If the
    /// initial process runs, as when the kernel serves the host within one of its kernel calls, a
    /// default action that terminates it takes effect at the return-to-user checkpoint of the call.
    ///
    /// # Parameters
    ///
    /// - `signum`: Number of the signal to deliver.
    ///
    /// # Returns
    ///
    /// Upon success, empty is returned. Otherwise, an error is returned instead.
    ///
    /// # Errors
    ///
    /// This function returns an [`ErrorCode::NoSuchProcess`] error if the kernel spawned no initial
    /// process, or if it terminated, and an [`ErrorCode::InvalidArgument`] error if `signum` is not
    /// a signal number.
    ///
    pub fn signal_initial_process(&mut self, signum: usize) -> Result<(), Error> {
        // A zombie initial process, which awaits its harvest, takes no more signals.
        let Some(pid) = self
            .initial_process
            .filter(|pid| !matches!(self.find_process(*pid), Ok(ProcessRef::Zombie(_))))
        else {
            let reason: &str = "no initial process";
            error!("{reason} (signum={signum})");
            return Err(Error::new(ErrorCode::NoSuchProcess, reason));
        };
        // The kernel, which posts the signal, is never the initial process, so the outcome never
        // asks the caller to terminate itself. A signal of the host has no sender in the guest.
        self.post_signal(ProcessIdentifier::KERNEL, pid, None, signum, None, false)
            .map(|_| ())
    }

    ///
    /// # Description
    ///
    /// Records that the default action of a signal terminates a process. A process that the kernel
    /// spawned, other than a system daemon, then exits with 128 + the signal number, as shells
    /// report a process that a signal terminated: no process waits for it, and its exit status
    /// becomes the exit status of the system. Any other process keeps the exit status of its
    /// termination path, as `waitpid()` reports no signal terminations.
    ///
    /// The status is recorded as the pending exit status of the process, so it does not replace
    /// one that a thread of the process already chose by exiting.
    ///
    /// # Parameters
    ///
    /// - `pid`: Identifier of the process that the signal terminates.
    /// - `signum`: Number of the signal.
    ///
    pub(crate) fn note_signal_termination(&mut self, pid: ProcessIdentifier, signum: usize) {
        if !(1..=SIG_MAX).contains(&signum) {
            return;
        }
        let Ok(signal) = u32::try_from(signum) else {
            return;
        };
        let parent: ProcessIdentifier = match self.find_process(pid) {
            Ok(process) => process.state().ppid(),
            Err(_) => return,
        };
        if self.classify_role(pid, parent) != ProcessRole::Init {
            return;
        }
        if let Ok(mut process) = self.find_process_mut(pid) {
            process
                .state_mut()
                .set_pending_exit_status(ExitStatus::from(SIGNAL_EXIT_STATUS_BASE + signal));
        }
    }

    ///
    /// # Description
    ///
    /// Discards deliverable ignored signals and consumes deliverable default actions for the
    /// running process. Process-directed signals may act when any live thread unblocks them;
    /// thread-directed signals must be unblocked by the running target thread.
    ///
    /// # Returns
    ///
    /// The terminating or stopping default action, or [`None`] when none remains. A stop marks the
    /// process stopped; the caller must yield outside the process-manager borrow.
    ///
    pub fn deliver_pending_default_signal(&mut self) -> Option<DefaultAction> {
        let pid: ProcessIdentifier = self.get_pid();
        let tid: ThreadIdentifier = self.get_tid();
        let (blocked, mut thread_pending): (u64, u64) = {
            let state = self.get_running_mut().running_mut().thread_state_mut();
            (state.blocked(), state.pending())
        };
        let mut process: ProcessRefMut = ProcessRefMut::Running(self.get_running_mut());
        let mut stopped: bool = false;
        let mut fatal: Option<(usize, DefaultAction)> = None;
        while let Some((signum, action)) =
            process.next_pending_default(tid, blocked, thread_pending)
        {
            thread_pending &= !(1u64 << (signum - 1));
            process.state_mut().signals_mut().clear_pending(signum);
            if let Some(mut thread) = process.find_thread_mut(tid) {
                thread.thread_state_mut().clear_pending(signum);
            }
            match action {
                DefaultAction::Stop => {
                    process.state_mut().set_stopped(true);
                    trace!("stopped by pending signal (pid={pid:?}, signum={signum})");
                    stopped = true;
                },
                DefaultAction::Terminate | DefaultAction::Core => {
                    if action == DefaultAction::Core {
                        info!(
                            "terminated by signal default core action (target={pid:?}, \
                             signum={signum})"
                        );
                    }
                    // As in `terminate()`, the threads of a stopped process must run to exit.
                    process.state_mut().set_stopped(false);
                    fatal = Some((signum, action));
                    break;
                },
                DefaultAction::Ignore | DefaultAction::Continue => {},
            }
        }
        if let Some((signum, action)) = fatal {
            self.note_signal_termination(pid, signum);
            return Some(action);
        }
        stopped.then_some(DefaultAction::Stop)
    }

    ///
    /// # Description
    ///
    /// Records the user-space signal-return trampoline (restorer) for a process.
    ///
    /// # Parameters
    ///
    /// - `pid`: Identifier of the process.
    /// - `restorer`: Address of the restorer trampoline in the process's address space.
    ///
    /// # Returns
    ///
    /// Upon success, empty is returned. Upon failure, an error is returned instead.
    ///
    pub fn set_signal_restorer(
        &mut self,
        pid: ProcessIdentifier,
        restorer: VirtualAddress,
    ) -> Result<(), Error> {
        self.find_process_mut(pid)?
            .state_mut()
            .signals_mut()
            .set_restorer(Some(restorer));
        Ok(())
    }

    ///
    /// # Description
    ///
    /// Records, on the running thread, a blocking kernel call that a deliverable caught signal just
    /// interrupted. The asynchronous-delivery checkpoint consumes this record to transparently
    /// restart the call when the interrupting handler is installed with `SA_RESTART`.
    ///
    /// # Parameters
    ///
    /// - `restart`: The interrupted call's number and arguments.
    ///
    pub fn set_running_thread_restart(&mut self, restart: KcallRestart) {
        let tid: ThreadIdentifier = self.get_tid();
        if let Some(mut thread) = self.get_running_mut().find_thread_mut(tid) {
            thread.thread_state_mut().set_restart(restart);
        }
    }

    ///
    /// # Description
    ///
    /// Takes the restart that `sigreturn()` armed on the running thread, and returns the deadline
    /// that the restart keeps if the kernel call that the thread is making performs it. Any other
    /// call discards the restart, so that its deadline bounds no later call.
    ///
    /// # Parameters
    ///
    /// - `number`: Number of the kernel call that the running thread is making.
    /// - `args`: Raw arguments of that call, in argument-register order.
    ///
    /// # Returns
    ///
    /// The deadline of the interrupted call that this call restarts, or [`None`] if this call
    /// restarts none.
    ///
    pub fn take_running_thread_restart_deadline(
        &mut self,
        number: u32,
        args: [u32; 4],
    ) -> Option<SystemTime> {
        let tid: ThreadIdentifier = self.get_tid();
        let mut thread = self.get_running_mut().find_thread_mut(tid)?;
        thread
            .thread_state_mut()
            .take_resumed_restart()?
            .deadline_for(number, args)
    }

    ///
    /// # Description
    ///
    /// Evaluates and, if warranted, performs delivery of a pending signal to the running
    /// thread at the kernel-call return-to-user boundary.
    ///
    /// # Parameters
    ///
    /// - `result`: The return value the interrupted kernel call will deliver to user space (saved
    ///   as the interrupted accumulator so it survives the handler).
    ///
    /// # Returns
    ///
    /// A [`SignalDeliveryOutcome`] describing what happened.
    ///
    pub fn try_deliver_signal(&mut self, result: i64) -> SignalDeliveryOutcome {
        let tid: ThreadIdentifier = self.get_tid();

        // Locate the running thread's kernel stack and read its blocked and pending sets.
        let (esp0, blocked, thread_pending, restart): (usize, u64, u64, Option<KcallRestart>) = {
            let mut thread = match self.get_running_mut().find_thread_mut(tid) {
                Some(thread) => thread,
                None => return SignalDeliveryOutcome::None,
            };
            let state = thread.thread_state_mut();
            // Consume any restart record now so it never lingers past this kernel-call boundary,
            // even if no signal turns out to be deliverable below.
            let restart: Option<KcallRestart> = state.take_restart();
            let blocked: u64 = state.blocked();
            let thread_pending: u64 = state.pending();
            match state.kernel_stack_top() {
                Some(esp0) => (esp0.into_raw_value(), blocked, thread_pending, restart),
                None => return SignalDeliveryOutcome::None,
            }
        };

        // Deliver only when the kernel-call return resumes in user mode.
        // SAFETY: `esp0` is the top of the running thread's kernel stack, which holds the trap frame
        // of the kernel call being returned from.
        if !unsafe { returning_to_user(esp0) } {
            return SignalDeliveryOutcome::None;
        }

        let outcome: SignalDeliveryOutcome = self.deliver_async_signal(
            InterruptedContext::KernelCall { esp0, result },
            blocked,
            thread_pending,
            restart,
        );
        if outcome == SignalDeliveryOutcome::Stopped {
            // A stop defers this boundary, so preserve SA_RESTART until delivery is retried.
            if let Some(restart) = restart {
                self.set_running_thread_restart(restart);
            }
        }
        outcome
    }

    ///
    /// # Description
    ///
    /// Evaluates and, if warranted, performs delivery of a pending signal to the running
    /// thread at a hardware-interrupt or exception return-to-user boundary.
    ///
    /// This is what delivers a signal to a thread that makes no kernel calls: the timer interrupt
    /// that preempts such a thread is also the path through which it resumes once rescheduled, so
    /// a signal posted while it was descheduled is delivered on that return. The handler resumes
    /// the interrupted instruction stream exactly, because the saved context covers the whole
    /// register file.
    ///
    /// # Parameters
    ///
    /// - `ctx`: Context of the running thread saved by the interrupt or exception entry hook, which
    ///   is rewritten to enter the handler when a signal is delivered.
    ///
    /// # Returns
    ///
    /// A [`SignalDeliveryOutcome`] describing what happened.
    ///
    pub fn try_deliver_signal_on_return(
        &mut self,
        ctx: &mut ContextInformation,
    ) -> SignalDeliveryOutcome {
        // Deliver only when the interrupted context resumes in user mode. A trap taken in kernel
        // mode (for example, while the kernel idles) resumes the interrupted kernel code untouched.
        if !ctx.returns_to_user() {
            return SignalDeliveryOutcome::None;
        }

        // Read the running thread's blocked and pending sets. No restart record is consumed here:
        // the kernel-call checkpoint always consumes it before the call returns to user mode.
        let tid: ThreadIdentifier = self.get_tid();
        let (blocked, thread_pending): (u64, u64) =
            match self.get_running_mut().find_thread_mut(tid) {
                Some(mut thread) => {
                    let state = thread.thread_state_mut();
                    (state.blocked(), state.pending())
                },
                None => return SignalDeliveryOutcome::None,
            };

        self.deliver_async_signal(InterruptedContext::Trap(ctx), blocked, thread_pending, None)
    }

    ///
    /// # Description
    ///
    /// Delivers the lowest-numbered deliverable caught signal, if any, to the running thread, whose
    /// interrupted context resumes in user mode.
    ///
    /// # Parameters
    ///
    /// - `ctx`: The interrupted user context.
    /// - `blocked`: The running thread's blocked mask.
    /// - `thread_pending`: The running thread's thread-directed pending set.
    /// - `restart`: The blocking kernel call that the signal interrupted, if any.
    ///
    /// # Returns
    ///
    /// A [`SignalDeliveryOutcome`] describing what happened.
    ///
    fn deliver_async_signal(
        &mut self,
        mut ctx: InterruptedContext<'_>,
        blocked: u64,
        thread_pending: u64,
        restart: Option<KcallRestart>,
    ) -> SignalDeliveryOutcome {
        if (self.get_running().state().signals().pending() | thread_pending) == 0
            && !self.get_running().state().is_stopped()
        {
            return SignalDeliveryOutcome::None;
        }
        match self.deliver_pending_default_signal() {
            Some(DefaultAction::Terminate | DefaultAction::Core) => {
                return SignalDeliveryOutcome::Escalate;
            },
            Some(DefaultAction::Stop) => return SignalDeliveryOutcome::Stopped,
            Some(DefaultAction::Ignore | DefaultAction::Continue) | None => {},
        }
        if self.get_running().state().is_stopped() {
            return SignalDeliveryOutcome::Stopped;
        }
        let pid: ProcessIdentifier = self.get_pid();
        let tid: ThreadIdentifier = self.get_tid();
        let owner_tid: ThreadIdentifier = ThreadIdentifier::from(FPU_OWNER_TID.load(ORDER));

        // Select the lowest-numbered deliverable signal and capture its handler. The
        // deliverable set unions the process-directed pending set with the faulting thread's
        // thread-directed pending set (synchronous faults target the thread). Fatal default actions
        // are evaluated only after applying the thread's mask. Other non-handler dispositions are
        // skipped so they cannot mask a higher-numbered caught signal in the same set. A signal
        // whose default action is fatal is returned as an error.
        let selected: Result<(usize, usize, u64, i32), usize> = {
            let signals = self.get_running_mut().state_mut().signals_mut();
            let mut deliverable: u64 = (signals.pending() | thread_pending) & !blocked;
            loop {
                if deliverable == 0 {
                    return SignalDeliveryOutcome::None;
                }
                let signum: usize = (deliverable.trailing_zeros() as usize) + 1;
                if let Some(SignalDisposition::Handler(handler)) = signals.disposition(signum) {
                    break Ok((
                        signum,
                        handler.entry.into_raw_value(),
                        handler.mask,
                        handler.flags,
                    ));
                }
                if matches!(signals.disposition(signum), Some(SignalDisposition::Default))
                    && matches!(
                        default_action(signum),
                        DefaultAction::Terminate | DefaultAction::Core
                    )
                {
                    break Err(signum);
                }
                // Not a caught signal: leave it pending for its own phase and consider the next.
                deliverable &= deliverable - 1;
            }
        };
        let (signum, entry, sa_mask, sa_flags): (usize, usize, u64, i32) = match selected {
            Ok(selected) => selected,
            Err(signum) => {
                self.note_signal_termination(pid, signum);
                return SignalDeliveryOutcome::Escalate;
            },
        };

        // The handler return address must be a registered restorer trampoline.
        let restorer: usize = match self.get_running_mut().state_mut().signals_mut().restorer() {
            Some(restorer) => restorer.into_raw_value(),
            None => {
                error!("no signal restorer registered (pid={pid:?}, signum={signum})");
                if let Err(error) = self.restore_sigsuspend_mask(tid) {
                    error!("failed to restore suspended mask (tid={tid:?}, error={error:?})");
                    return SignalDeliveryOutcome::Escalate;
                }
                return SignalDeliveryOutcome::None;
            },
        };

        // If a blocking call was interrupted by this signal and the handler that is about to run is
        // installed with SA_RESTART, rewind the saved context to the kernel-call trap and reload the
        // original argument registers, so the call transparently re-executes after the handler
        // returns, unless the call reports restarts: it then fails with ERESTARTSYS instead, so that
        // its caller decides whether to make it again. Without SA_RESTART the recorded EINTR result
        // (already in the saved accumulator) stands and the record is simply discarded.
        let restart: Option<KcallRestart> = match restart {
            Some(restart) if (sa_flags & SA_RESTART) != 0 && restart.reports => {
                ctx.set_result(KcallError::from(ErrorCode::RestartRequested).into());
                None
            },
            restart => restart.filter(|_| (sa_flags & SA_RESTART) != 0),
        };

        // Snapshot the interrupted CPU context and place the frame on the user stack.
        let mut cpu: SignalCpuContext = ctx.snapshot();
        if let Some(restart) = restart {
            prepare_kcall_restart(&mut cpu, restart.number, restart.args);
        }

        // One delivery consumes one pending instance: the thread-directed one first, which a thread
        // of the process sent, else the process-directed one, which reports its origin, value and
        // sender. An instance pending in both sets runs the handler again on a later delivery.
        let thread_directed: bool = (thread_pending & (1u64 << (signum - 1))) != 0;
        let origin: SigInfo = if thread_directed {
            user_signal_info(signum, Some(pid))
        } else {
            self.get_running_mut()
                .state_mut()
                .signals_mut()
                .take_pending(signum)
        };

        // Build the signal frame on the interrupted thread's user stack.
        let (frame_top, info_ptr, ctx_ptr): (usize, usize, usize) = match self.build_signal_frame(
            pid,
            tid,
            owner_tid,
            cpu,
            blocked,
            signum,
            sa_flags,
            restorer,
            Some(&origin),
            restart,
        ) {
            Some(frame) => frame,
            None => {
                self.note_signal_termination(pid, signum);
                return SignalDeliveryOutcome::Escalate;
            },
        };

        // Commit the signal-state changes now that the frame is in place.
        let nodefer: bool = (sa_flags & SA_NODEFER) != 0;
        let new_blocked: u64 = next_blocked(blocked, sa_mask, signum, nodefer) & !UNBLOCKABLE;
        {
            if let Some(mut thread) = self.get_running_mut().find_thread_mut(tid) {
                let state = thread.thread_state_mut();
                state.set_blocked(new_blocked);
                if thread_directed {
                    state.clear_pending(signum);
                }
                state.record_signal_delivery();
            }
        }
        {
            let signals = self.get_running_mut().state_mut().signals_mut();
            if (sa_flags & SA_RESETHAND) != 0 {
                signals.set_disposition(signum, SignalDisposition::Default);
            }
        }
        if (sa_flags & SA_RESETHAND) != 0 && default_action(signum) == DefaultAction::Ignore {
            ProcessRefMut::Running(self.get_running_mut()).discard_pending(signum);
        }
        self.retarget_after_delivery(pid);

        // Redirect the interrupted thread into its handler. The signal number is placed in the
        // handler's first argument register and, for `SA_SIGINFO` handlers, `info_ptr`/`ctx_ptr` in
        // the second and third (register-argument ABIs); on stack-argument ABIs they were already
        // written to the frame and these values are ignored.
        ctx.redirect(entry, frame_top, signum, info_ptr, ctx_ptr);

        SignalDeliveryOutcome::Delivered
    }

    /// Hands the signals pending against a process to other threads once the mask of a handler that
    /// the running thread runs blocks them, such as the further instances of its signal, which the
    /// thread would otherwise keep until the handler returns, as Linux does.
    fn retarget_after_delivery(&mut self, pid: ProcessIdentifier) {
        if let Err(error) = self.retarget_pending_signals(pid) {
            error!("failed to retarget pending signals (pid={pid:?}, error={error:?})");
        }
    }

    ///
    /// # Description
    ///
    /// Evaluates and, if warranted, performs delivery of a synchronous signal generated by a CPU
    /// exception to the faulting (running) thread.
    ///
    /// Called from the exception path once a fault has proved unresolved and unclaimed by an
    /// exception owner. The signal is recorded against the faulting thread (the thread-directed
    /// pending bit) and then evaluated: a caught (handler) disposition that is not blocked is
    /// delivered by building a signal frame on the thread's user stack, and the caller redirects the
    /// faulting context into the handler. Any other disposition — default, ignore, a blocked signal
    /// (which would otherwise re-fault in a loop), a missing restorer, or an unbuildable frame —
    /// reports [`SyncSignalOutcome::Terminate`] so the caller runs the signal's default action.
    ///
    /// # Parameters
    ///
    /// - `signum`: The signal number (1-based) generated by the fault.
    /// - `cpu`: Snapshot of the faulting thread's interrupted CPU context (read from the exception
    ///   frame), saved into the signal frame so `sigreturn()` can resume the faulting instruction.
    ///
    /// # Returns
    ///
    /// A [`SyncSignalOutcome`] describing what the caller must do.
    ///
    pub fn try_deliver_synchronous_signal(
        &mut self,
        signum: usize,
        cpu: SignalCpuContext,
    ) -> SyncSignalOutcome {
        // Guard the valid signal range up front: every bitset operation below shifts by
        // `signum - 1`, which would underflow for `signum == 0` and overflow for `signum > SIG_MAX`
        // and panic the kernel. An out-of-range vector cannot name a deliverable signal, so force
        // the default action.
        if signum == 0 || signum > SIG_MAX {
            return SyncSignalOutcome::Terminate;
        }

        let pid: ProcessIdentifier = self.get_pid();
        let tid: ThreadIdentifier = self.get_tid();
        let owner_tid: ThreadIdentifier = ThreadIdentifier::from(FPU_OWNER_TID.load(ORDER));

        // Record the synchronous signal against the faulting thread and read its blocked mask.
        let blocked: u64 = {
            let mut thread = match self.get_running_mut().find_thread_mut(tid) {
                Some(thread) => thread,
                None => return SyncSignalOutcome::Terminate,
            };
            let state = thread.thread_state_mut();
            state.post_pending(signum);
            state.blocked()
        };

        // A blocked synchronous signal cannot run its handler without immediately re-faulting in a
        // loop, so force the default action instead.
        if (blocked & (1u64 << (signum - 1))) != 0 {
            return SyncSignalOutcome::Terminate;
        }

        // Resolve the disposition: only a caught (handler) signal is delivered in-process. Default
        // and ignore both run the default action (terminate for the synchronous `Core` signals);
        // ignoring a hardware fault would otherwise loop forever.
        let (sa_mask, sa_flags): (u64, i32) = {
            let signals = self.get_running_mut().state_mut().signals_mut();
            match signals.disposition(signum) {
                Some(SignalDisposition::Handler(handler)) => (handler.mask, handler.flags),
                _ => return SyncSignalOutcome::Terminate,
            }
        };

        // The handler return address must be a registered restorer trampoline.
        let restorer: usize = match self.get_running_mut().state_mut().signals_mut().restorer() {
            Some(restorer) => restorer.into_raw_value(),
            None => {
                error!("no signal restorer registered (pid={pid:?}, signum={signum})");
                return SyncSignalOutcome::Terminate;
            },
        };

        // Build the signal frame on the faulting thread's user stack. An unbuildable frame (for
        // example, a smashed user stack) escalates to the default action.
        let (frame_top, info_ptr, ctx_ptr): (usize, usize, usize) = match self.build_signal_frame(
            pid, tid, owner_tid, cpu, blocked, signum, sa_flags, restorer, None, None,
        ) {
            Some(frame) => frame,
            None => return SyncSignalOutcome::Terminate,
        };

        // Re-resolve the handler entry now that the frame is in place. (It is read again rather than
        // held across the frame build so the borrow of the process manager is not extended.)
        let entry: usize = match self
            .get_running_mut()
            .state_mut()
            .signals_mut()
            .disposition(signum)
        {
            Some(SignalDisposition::Handler(handler)) => handler.entry.into_raw_value(),
            _ => return SyncSignalOutcome::Terminate,
        };

        // Commit the signal-state changes now that the frame is in place. The fault posted a
        // thread-directed instance; consume only that one and leave any process-directed instance
        // pending for its own delivery.
        let nodefer: bool = (sa_flags & SA_NODEFER) != 0;
        let new_blocked: u64 = next_blocked(blocked, sa_mask, signum, nodefer) & !UNBLOCKABLE;
        {
            if let Some(mut thread) = self.get_running_mut().find_thread_mut(tid) {
                let state = thread.thread_state_mut();
                state.set_blocked(new_blocked);
                state.clear_pending(signum);
                state.record_signal_delivery();
            }
        }
        {
            let signals = self.get_running_mut().state_mut().signals_mut();
            if (sa_flags & SA_RESETHAND) != 0 {
                signals.set_disposition(signum, SignalDisposition::Default);
            }
        }
        if (sa_flags & SA_RESETHAND) != 0 && default_action(signum) == DefaultAction::Ignore {
            ProcessRefMut::Running(self.get_running_mut()).discard_pending(signum);
        }
        self.retarget_after_delivery(pid);

        SyncSignalOutcome::Delivered {
            entry,
            frame_top,
            info_ptr,
            ctx_ptr,
        }
    }

    ///
    /// # Description
    ///
    /// Builds the save area and on-stack arguments of a signal frame on the running thread's user
    /// stack, shared by the asynchronous and synchronous-exception delivery paths.
    ///
    /// The caller is responsible for snapshotting the interrupted context into `cpu`, redirecting
    /// the interrupted thread into the handler, and committing the blocked-mask and pending-set
    /// changes. A pending suspension's saved mask, and the restart that `sigreturn()` armed, are
    /// transferred to the frame only after every write succeeds, so nested handlers cannot consume
    /// or overwrite them.
    ///
    /// # Parameters
    ///
    /// - `pid`: Identifier of the running process.
    /// - `tid`: Identifier of the running (target) thread.
    /// - `owner_tid`: Identifier of the thread that currently owns the live FPU.
    /// - `cpu`: Snapshot of the interrupted CPU context saved into the frame.
    /// - `blocked`: The blocked mask in effect before delivery, saved into the frame unless a
    ///   pending `sigsuspend()` supplies its original mask.
    /// - `signum`: The signal being delivered (1-based).
    /// - `sa_flags`: The handler flags (consulted for `SA_SIGINFO`).
    /// - `restorer`: Address of the user-space restorer trampoline used as the handler's return
    ///   address.
    /// - `origin`: Information about where the signal comes from, or [`None`] for a synchronous
    ///   signal, which reports none.
    /// - `restart`: The interrupted call that `cpu` restarts once it resumes, or [`None`] if this
    ///   delivery restarts none, in which case the frame records the restart that `sigreturn()`
    ///   armed, if any.
    ///
    /// # Returns
    ///
    /// A tuple `(frame_top, info_ptr, ctx_ptr)`, or [`None`] if the frame could not be placed or
    /// written safely. `frame_top` is the stack pointer the handler is entered with (the top of the
    /// frame). `info_ptr` and `ctx_ptr` are the user addresses of the embedded `siginfo` and context
    /// images for an `SA_SIGINFO` handler (both `0` when the handler is not `SA_SIGINFO`); on
    /// register-argument ABIs (x86-64) the caller loads them into the handler's second and third
    /// argument registers, while on stack-argument ABIs (x86) they are already written to the frame.
    ///
    #[allow(clippy::too_many_arguments)]
    fn build_signal_frame(
        &mut self,
        pid: ProcessIdentifier,
        tid: ThreadIdentifier,
        owner_tid: ThreadIdentifier,
        cpu: SignalCpuContext,
        blocked: u64,
        signum: usize,
        sa_flags: i32,
        restorer: usize,
        origin: Option<&SigInfo>,
        restart: Option<KcallRestart>,
    ) -> Option<(usize, usize, usize)> {
        let user_sp: usize = cpu.sp as usize;
        let layout: FrameLayout = frame_layout(user_sp)?;
        let frame_size: usize =
            RETADDR_SIZE + save_area_offset_from_sigreturn_sp() + core::mem::size_of::<SigFrame>();
        // A thread interrupted at an arbitrary point may sit right above the lowest page of its
        // stack mapped so far. Demand-allocate the stack pages the frame needs, as a user write to
        // them would through the stack page-fault handler.
        self.map_missing_stack_pages(layout.frame_top, frame_size);
        // The target stack address derives from user-controlled state, so confirm the whole frame
        // region is mapped and writable before capturing any state or writing any part of the
        // frame, which takes two copies. An unmapped or read-only page escalates to the signal's
        // default action.
        let vmem: &Vmem = self.get_running().state().vmem();
        if !vmem.is_user_region_writable(VirtualAddress::new(layout.frame_top), frame_size) {
            return None;
        }

        // Capture the FPU state of the interrupted thread.
        let fpu: [u8; FPU_AREA_SIZE] = self.snapshot_thread_fpu(tid, owner_tid == tid);

        // The frame owns restoration; the handler still runs under the temporary suspension mask.
        let restore_mask: u64 = self
            .get_running()
            .find_thread(tid)?
            .thread_state()
            .saved_blocked()
            .unwrap_or(blocked);
        let has_siginfo: bool = (sa_flags & SA_SIGINFO) != 0;
        let mut frame: SigFrame = build_frame(cpu, restore_mask, fpu, signum, has_siginfo);
        if let Some(origin) = origin {
            sigframe::set_origin(&mut frame, origin);
        }
        // The frame records the restart that its context performs once it resumes, so that the
        // restart keeps its deadline: the call that this delivery restarts, or else the restart
        // that `sigreturn()` armed and that the thread has not performed yet.
        let resumed: Option<KcallRestart> = self
            .get_running()
            .find_thread(tid)?
            .thread_state()
            .resumed_restart();
        if let Some(restart) = restart.or(resumed) {
            sigframe::set_restart(&mut frame, restart);
        }

        // Copy the save area to user space.
        if self
            .vmcopy_to_user(
                pid,
                VirtualAddress::new(layout.save_area_base),
                VirtualAddress::new(&frame as *const SigFrame as usize),
                core::mem::size_of::<SigFrame>(),
            )
            .is_err()
        {
            return None;
        }

        // Copy the return address and the on-stack handler arguments below the save area. Only the
        // bytes the ABI actually passes on the stack are written: the return address plus, on
        // architectures that pass handler arguments on the stack, the argument words. On x86-64 the
        // System V ABI passes the arguments in registers, so only the return address is written here
        // (the signal number is placed in a register by `redirect_to_signal_handler`), and writing
        // the full argument array would overrun into the save area that was just copied.
        let (info_ptr, ctx_ptr): (usize, usize) = if has_siginfo {
            (
                layout.save_area_base + sigframe::siginfo_offset(),
                layout.save_area_base + sigframe::ctx_offset(),
            )
        } else {
            (0, 0)
        };
        let args: [usize; 4] = [restorer, signum, info_ptr, ctx_ptr];
        let args_bytes: usize = RETADDR_SIZE + save_area_offset_from_sigreturn_sp();
        if self
            .vmcopy_to_user(
                pid,
                VirtualAddress::new(layout.frame_top),
                VirtualAddress::new(args.as_ptr() as usize),
                args_bytes,
            )
            .is_err()
        {
            return None;
        }

        {
            let mut thread = self.get_running_mut().find_thread_mut(tid)?;
            let state = thread.thread_state_mut();
            state.take_saved_blocked();
            state.take_resumed_restart();
        }

        Some((layout.frame_top, info_ptr, ctx_ptr))
    }

    ///
    /// # Description
    ///
    /// Demand-allocates the pages of the stacks of the running process that the user region
    /// `[start, start + size)` covers but that are not mapped yet, following the same growth policy
    /// as user stack page faults.
    ///
    /// This is best effort: pages that lie on no stack are left alone, and a failed allocation is
    /// logged and ends the scan. Either way, the caller's writability check rejects the region.
    ///
    /// # Parameters
    ///
    /// - `start`: Start address of the user region.
    /// - `size`: Size of the user region in bytes.
    ///
    fn map_missing_stack_pages(&mut self, start: usize, size: usize) {
        let end: usize = match start.checked_add(size) {
            Some(end) => end,
            None => return,
        };

        // SAFETY: the virtual memory manager is initialized and access to it is synchronized, as
        // this is a single-core system and the kernel runs with interrupts disabled. The signal
        // delivery paths that build frames hold no other reference to it.
        let mm: &mut VirtMemoryManager = unsafe { VirtMemoryManager::get_mut() };
        let mut page: usize = start & !(PAGE_SIZE - 1);
        while page < end {
            let vaddr: PageAligned<VirtualAddress> = match PageAligned::from_raw_value(page) {
                Ok(vaddr) => vaddr,
                Err(_) => return,
            };
            let mapped: bool = matches!(
                self.get_running().state().vmem().try_find_user_pte(vaddr),
                Ok(Some(pte)) if pte.is_present()
            );
            if !mapped {
                // The lookup uses an address of the region on the page, which lies on the stack
                // even if the stack starts in the middle of the page.
                if let Err(error) = self.grow_user_stack(mm, page.max(start)) {
                    error!(
                        "failed to map stack page for signal frame (vaddr={vaddr:?}, {error:?})"
                    );
                    return;
                }
            }
            page = match page.checked_add(PAGE_SIZE) {
                Some(next) => next,
                None => return,
            };
        }
    }

    ///
    /// # Description
    ///
    /// Restores the interrupted context saved in the signal frame on the running thread's user
    /// stack, completing a `sigreturn()` kernel call.
    ///
    /// # Returns
    ///
    /// On success, the value to leave in the return register (the interrupted accumulator). On
    /// failure, a [`SigReturnFailure`].
    ///
    pub fn sigreturn_restore(&mut self) -> Result<i64, SigReturnFailure> {
        // Architectures without a delivery path ship inert trap-frame placeholders, so a frame can
        // never have been built; treat `sigreturn()` there as an unsupported kernel call instead of
        // running the placeholder restore path and terminating the process as if the frame were
        // forged.
        if !cfg!(any(target_arch = "x86", target_arch = "x86_64")) {
            return Err(SigReturnFailure::Unsupported);
        }

        let pid: ProcessIdentifier = self.get_pid();
        let tid: ThreadIdentifier = self.get_tid();

        let owner_tid: ThreadIdentifier = ThreadIdentifier::from(FPU_OWNER_TID.load(ORDER));
        let esp0: usize = {
            let mut thread = match self.get_running_mut().find_thread_mut(tid) {
                Some(thread) => thread,
                None => return Err(SigReturnFailure::Forged),
            };
            match thread.thread_state_mut().kernel_stack_top() {
                Some(esp0) => esp0.into_raw_value(),
                None => return Err(SigReturnFailure::Forged),
            }
        };

        // The restorer issues `sigreturn()` without adjusting the stack pointer, so the save area
        // sits just above the on-stack arguments.
        let user_sp: usize = unsafe { read_user_sp(esp0) };
        let save_area: usize = user_sp + save_area_offset_from_sigreturn_sp();

        // Copy the frame in and validate it.
        let mut frame: SigFrame = SigFrame {
            magic: 0,
            has_siginfo: 0,
            blocked: 0,
            siginfo: [0u32; 8],
            cpu: SignalCpuContext::default(),
            fpu: [0u8; FPU_AREA_SIZE],
            restart: SigFrameRestart::default(),
        };
        if self
            .vmcopy_from_user(
                pid,
                VirtualAddress::new(&mut frame as *mut SigFrame as usize),
                VirtualAddress::new(save_area),
                core::mem::size_of::<SigFrame>(),
            )
            .is_err()
        {
            return Err(SigReturnFailure::Forged);
        }
        let cpu: SignalCpuContext = match validate_and_restore(&frame) {
            Ok(cpu) => cpu,
            Err(_) => return Err(SigReturnFailure::Forged),
        };

        // Each frame owns its restoration, including the mask from an interrupted sigsuspend(), and
        // the restart that the restored context performs with its next kernel call, which keeps the
        // deadline of the interrupted call.
        {
            if let Some(mut thread) = self.get_running_mut().find_thread_mut(tid) {
                let state = thread.thread_state_mut();
                state.set_blocked(frame.blocked & !UNBLOCKABLE);
                state.set_resumed_restart(sigframe::recorded_restart(&frame));
            }
        }
        self.restore_thread_fpu(tid, owner_tid == tid, &frame.fpu);
        unsafe { restore_trap_context(esp0, &cpu) };

        Ok(join_kcall_result(cpu.ax, cpu.dx))
    }

    ///
    /// # Description
    ///
    /// Returns the FPU image of the running thread `tid`, refreshing the kernel-side copy from the
    /// live FPU first when the thread currently owns it.
    ///
    fn snapshot_thread_fpu(
        &mut self,
        tid: ThreadIdentifier,
        is_owner: bool,
    ) -> [u8; FPU_AREA_SIZE] {
        let mut image: [u8; FPU_AREA_SIZE] = [0u8; FPU_AREA_SIZE];
        if let Some(mut thread) = self.get_running_mut().find_thread_mut(tid) {
            let fpu_ptr = thread.thread_state_mut().fpu_state_mut();
            // SAFETY: `fpu_ptr` is the FPU save area of `tid`, which callers pass as the running
            // thread, so it is the thread that owns the live FPU whenever `is_owner` is set.
            image = unsafe { capture_fpu(fpu_ptr, is_owner) };
        }
        image
    }

    ///
    /// # Description
    ///
    /// Writes `image` into the running thread `tid`'s FPU state, and reloads the live FPU when the
    /// thread currently owns it so the restored state takes effect immediately.
    ///
    fn restore_thread_fpu(
        &mut self,
        tid: ThreadIdentifier,
        is_owner: bool,
        image: &[u8; FPU_AREA_SIZE],
    ) {
        if let Some(mut thread) = self.get_running_mut().find_thread_mut(tid) {
            let fpu_ptr = thread.thread_state_mut().fpu_state_mut();
            // SAFETY: as for `snapshot_thread_fpu()`.
            unsafe { install_fpu(fpu_ptr, is_owner, image) };
        }
    }
}

//==================================================================================================
// Tests
//==================================================================================================

#[cfg(feature = "test")]
#[path = "signal_test.rs"]
mod signal_test;

#[cfg(feature = "test")]
pub(super) use signal_test::test;
