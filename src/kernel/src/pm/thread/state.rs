// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    hal::arch::{
        x86::cpu::FpuState,
        ContextInformation,
    },
    mm::{
        kstack::KernelStack,
        ustack::UserStack,
    },
    pm::{
        process::ThreadLifecycleTerminationCredit,
        sync::{
            condvar::Condvar,
            mutex::MutexGuard,
        },
        InterruptReason,
    },
};
use ::alloc::{
    boxed::Box,
    collections::btree_map::BTreeMap,
    fmt,
};
use ::core::pin::Pin;
use ::sys::{
    error::Error,
    mm::VirtualAddress,
    pm::{
        MutexAddress,
        ThreadIdentifier,
        SIG_MAX,
    },
    time::SystemTime,
};

//==================================================================================================
// Structures
//==================================================================================================

///
/// # Description
///
/// Kernel-call number and raw arguments captured when a blocking kernel call is interrupted by a
/// deliverable, caught signal, with the deadline that bounds the call.
///
/// When the interrupting signal's handler is installed with `SA_RESTART`, the signal-delivery
/// checkpoint uses this record to rewind the interrupted thread to its kernel-call trap instruction
/// and reload the original argument registers, so the call is transparently restarted after the
/// handler returns (the kernel's analog of Linux's `ERESTARTSYS`).
///
/// A timed push or pull resolves its relative timeout to an absolute deadline when it starts, and
/// its restart keeps that deadline instead of resolving the timeout again, so that restarts do not
/// extend the wait. A snapshot keeps the deadline of its retries in the same way. The signal frame
/// of the handler records the restart, and `sigreturn()` arms it for the next kernel call of the
/// thread, which is the restarted call (the kernel's analog of the restart blocks of Linux).
///
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KcallRestart {
    /// Kernel-call number (the value the user left in the accumulator).
    pub number: u32,
    /// Raw kernel-call arguments, in argument-register order.
    pub args: [u32; 4],
    /// Absolute deadline that bounds the call, if any, which its restart keeps.
    pub deadline: Option<SystemTime>,
    /// Whether the call reports the restart instead of performing it: the checkpoint then makes the
    /// call fail with [`ErrorCode::RestartRequested`](::sys::error::ErrorCode::RestartRequested),
    /// so that its caller decides whether to make it again.
    pub reports: bool,
}

///
/// # Description
///
/// This structure represents the state of a thread.
///
pub struct ThreadState {
    /// Thread identifier.
    id: ThreadIdentifier,
    /// Capacity credit reserved for this thread's termination record.
    termination_credit: Option<ThreadLifecycleTerminationCredit>,
    /// Kernel stack.
    kernel_stack: Option<KernelStack>,
    /// User stack.
    user_stack: Option<UserStack>,
    /// Condition variable for join.
    join_cond: Condvar,
    /// Execution context.
    context: Pin<Box<ContextInformation>>,
    /// Optional base address for the user-space thread data area.
    user_tda: Option<VirtualAddress>,
    /// Lookup table of locked mutexes.
    locked_mutexes: BTreeMap<MutexAddress, MutexGuard>,
    /// Interrupt reason, if any.
    interrupt_reason: Option<InterruptReason>,
    /// FPU state.
    fpu_state: Pin<Box<FpuState>>,
    /// Whether the thread is detached (will be auto-harvested on exit).
    detached: bool,
    /// Signals currently blocked for this thread.
    ///
    /// Per-thread blocked-signal mask managed by `sigprocmask()`.
    blocked: u64,
    /// Signals pending specifically against this thread (e.g. synchronous faults).
    ///
    /// Synchronous CPU exceptions are directed at the faulting thread, so the exception path records
    /// the generated signal here and the delivery checkpoints union it with the process-directed
    /// pending set.
    pending: u64,
    /// Signals that the thread waits for while it sleeps in `sigtimedwait()`, so that generating one
    /// of them wakes it up to take it, even though it blocks it, or zero when it does not wait.
    awaited: u64,
    /// Wrapping count of caught signals committed for delivery to this thread.
    signal_epoch: u32,
    /// Original mask awaiting transfer to the frame that interrupts a pending `sigsuspend()`.
    ///
    /// Set by `sigsuspend()` to the mask in effect before it installed its temporary mask. When
    /// present, signal delivery saves it in the first successfully built frame and clears this
    /// slot. Each nested handler then restores its own frame's mask independently.
    saved_blocked: Option<u64>,
    /// Interrupted blocking kernel call awaiting an `SA_RESTART` decision, if any.
    ///
    /// Recorded when a caught signal interrupts a blocking call and consumed at the signal-delivery
    /// checkpoint to transparently restart the call when the handler requests it.
    restart: Option<KcallRestart>,
    /// Restart that the thread performs with its next kernel call, if the restart keeps a deadline.
    ///
    /// Armed by `sigreturn()` from the signal frame that saved the context of the restart, and taken
    /// by the next kernel call of the thread, or moved into the next signal frame, which saves that
    /// context again before the thread performs the restart.
    resumed_restart: Option<KcallRestart>,
    /// CPU time charged to the thread, in nanoseconds.
    cpu_time_ns: u64,
    /// Monotonic timestamp, in nanoseconds, up to which CPU time was charged while running.
    cpu_time_mark_ns: u64,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl KcallRestart {
    ///
    /// # Description
    ///
    /// Creates the record of a kernel call.
    ///
    /// # Parameters
    ///
    /// - `number`: Kernel-call number.
    /// - `args`: Raw kernel-call arguments, in argument-register order.
    /// - `deadline`: Absolute deadline that bounds the call, if any.
    ///
    /// # Returns
    ///
    /// The new record.
    ///
    pub const fn new(number: u32, args: [u32; 4], deadline: Option<SystemTime>) -> Self {
        Self {
            number,
            args,
            deadline,
            reports: false,
        }
    }

    ///
    /// # Description
    ///
    /// Returns the deadline that a kernel call keeps if it performs this restart.
    ///
    /// # Parameters
    ///
    /// - `number`: Number of the kernel call.
    /// - `args`: Raw arguments of the kernel call, in argument-register order.
    ///
    /// # Returns
    ///
    /// The deadline of this restart if the kernel call `number` with `args` performs it, or
    /// [`None`] otherwise.
    ///
    pub fn deadline_for(&self, number: u32, args: [u32; 4]) -> Option<SystemTime> {
        if self.number == number && self.args == args {
            self.deadline
        } else {
            None
        }
    }
}

impl ThreadState {
    ///
    /// # Description
    ///
    /// Creates a new thread state.
    ///
    /// # Parameters
    ///
    /// - `id`: Thread identifier.
    /// - `termination_credit`: Optional reserved capacity for this thread's termination record.
    /// - `kernel_stack`: Optional kernel stack.
    /// - `user_stack`: Optional user stack.
    /// - `user_tda`: Optional base address for the user-space thread data area.
    /// - `context`: Execution context.
    /// - `fpu_state`: Initial floating-point unit state.
    ///
    /// # Returns
    ///
    /// This function returns a new instance of a [`ThreadState`].
    ///
    pub(super) fn new(
        id: ThreadIdentifier,
        termination_credit: Option<ThreadLifecycleTerminationCredit>,
        kernel_stack: Option<KernelStack>,
        user_stack: Option<UserStack>,
        user_tda: Option<VirtualAddress>,
        context: ContextInformation,
        fpu_state: FpuState,
    ) -> Self {
        Self {
            id,
            termination_credit,
            context: Box::pin(context),
            kernel_stack,
            user_stack,
            user_tda,
            join_cond: Condvar::new(),
            locked_mutexes: BTreeMap::new(),
            interrupt_reason: None,
            fpu_state: Box::pin(fpu_state),
            detached: false,
            blocked: 0,
            pending: 0,
            awaited: 0,
            signal_epoch: 0,
            saved_blocked: None,
            restart: None,
            resumed_restart: None,
            cpu_time_ns: 0,
            cpu_time_mark_ns: 0,
        }
    }

    ///
    /// # Description
    ///
    /// Starts charging CPU time to the thread, which is about to run.
    ///
    /// # Parameters
    ///
    /// - `now_ns`: Current monotonic time in nanoseconds.
    ///
    pub(super) fn start_cpu_time(&mut self, now_ns: u64) {
        self.cpu_time_mark_ns = now_ns;
    }

    ///
    /// # Description
    ///
    /// Charges the running thread for the CPU time elapsed since it was last charged.
    ///
    /// # Parameters
    ///
    /// - `now_ns`: Current monotonic time in nanoseconds.
    ///
    /// # Returns
    ///
    /// The CPU time charged by this call, in nanoseconds.
    ///
    pub(super) fn charge_cpu_time(&mut self, now_ns: u64) -> u64 {
        let elapsed_ns: u64 = now_ns.saturating_sub(self.cpu_time_mark_ns);
        self.cpu_time_ns = self.cpu_time_ns.saturating_add(elapsed_ns);
        self.cpu_time_mark_ns = now_ns;
        elapsed_ns
    }

    ///
    /// # Description
    ///
    /// Returns the CPU time charged to the thread.
    ///
    /// # Returns
    ///
    /// The CPU time charged to the thread, in nanoseconds.
    ///
    pub fn cpu_time_ns(&self) -> u64 {
        self.cpu_time_ns
    }

    ///
    /// # Description
    ///
    /// Sets the CPU time charged to the thread.
    ///
    /// # Parameters
    ///
    /// - `cpu_time_ns`: CPU time in nanoseconds.
    ///
    pub fn set_cpu_time_ns(&mut self, cpu_time_ns: u64) {
        self.cpu_time_ns = cpu_time_ns;
    }

    ///
    /// # Description
    ///
    /// Returns a mutable pointer to the execution context of the thread.
    ///
    /// # Returns
    ///
    /// This function returns a mutable pointer to the execution context of the thread.
    ///
    pub(super) fn context_mut(&mut self) -> *mut ContextInformation {
        self.context.as_mut().get_mut() as *mut ContextInformation
    }

    ///
    /// # Description
    ///
    /// Returns a mutable pointer to the FPU state of the thread.
    ///
    /// # Returns
    ///
    /// This function returns a mutable pointer to the FPU state of the thread.
    ///
    pub fn fpu_state_mut(&mut self) -> *mut FpuState {
        self.fpu_state.as_mut().get_mut() as *mut FpuState
    }

    ///
    /// # Description
    ///
    /// Returns the identifier of the thread.
    ///
    /// # Returns
    ///
    /// This function returns the identifier of the thread.
    ///
    pub(super) fn id(&self) -> ThreadIdentifier {
        self.id
    }

    ///
    /// # Description
    ///
    /// Installs the lifecycle capacity reserved for this thread's termination record.
    ///
    /// # Parameters
    ///
    /// - `credit`: Thread-termination capacity credit to install.
    ///
    /// # Panics
    ///
    /// This function panics if the thread already owns a termination credit.
    ///
    pub(crate) fn install_termination_credit(&mut self, credit: ThreadLifecycleTerminationCredit) {
        assert!(self.termination_credit.is_none(), "thread termination credit installed twice");
        self.termination_credit = Some(credit);
    }

    ///
    /// # Description
    ///
    /// Takes the lifecycle capacity reserved for this thread's termination record.
    ///
    /// # Returns
    ///
    /// The thread-termination capacity credit owned by this thread.
    ///
    /// # Panics
    ///
    /// This function panics if the thread does not own a termination credit. Only the permanent
    /// bootstrap kernel thread may remain live without one.
    ///
    pub(super) fn take_termination_credit(&mut self) -> ThreadLifecycleTerminationCredit {
        match self.termination_credit.take() {
            Some(credit) => credit,
            None => unreachable!("only the permanent bootstrap kernel thread may lack a credit"),
        }
    }

    ///
    /// # Description
    ///
    /// Returns the join condition variable of the thread.
    ///
    /// # Returns
    ///
    /// This function returns the join condition variable of the thread.
    ///
    pub(super) fn join_cond(&self) -> Condvar {
        self.join_cond.clone()
    }

    ///
    /// # Description
    ///
    /// Stores a mutex guard in the thread state.
    ///
    /// # Parameters
    ///
    /// - `address`: The address of the mutex.
    /// - `guard`: The mutex guard to store.
    ///
    pub(super) fn store_mutex_guard(&mut self, address: MutexAddress, guard: MutexGuard) {
        self.locked_mutexes.insert(address, guard);
    }

    ///
    /// # Description
    ///
    /// Returns the mutex guard associated with the thread.
    ///
    /// # Parameters
    ///
    /// - `address`: The address of the mutex.
    ///
    /// # Returns
    ///
    /// This function returns the mutex guard associated with the thread, if any.
    ///
    pub(super) fn take_mutex_guard(&mut self, address: MutexAddress) -> Option<MutexGuard> {
        self.locked_mutexes.remove(&address)
    }

    ///
    /// # Description
    ///
    /// Sets reason why a thread was interrupted.
    ///
    /// # Parameters
    ///
    /// - `reason`: The reason for the interruption.
    ///
    pub(super) fn set_interrupt_reason(&mut self, reason: InterruptReason) {
        self.interrupt_reason = Some(reason);
    }

    ///
    /// # Description
    ///
    /// Returns the interrupt reason, if any.
    ///
    /// # Returns
    ///
    /// This function returns the interrupt reason, if any.
    ///
    pub(super) fn take_interrupt_reason(&mut self) -> Option<InterruptReason> {
        self.interrupt_reason.take()
    }

    ///
    /// # Description
    ///
    /// Returns whether the thread is detached.
    ///
    pub(super) fn is_detached(&self) -> bool {
        self.detached
    }

    ///
    /// # Description
    ///
    /// Marks the thread as detached. A detached thread is auto-harvested when it exits.
    ///
    pub(super) fn set_detached(&mut self) {
        self.detached = true;
    }

    ///
    /// # Description
    ///
    /// Returns the kernel stack of the thread, if any.
    ///
    /// # Returns
    ///
    /// This function returns the kernel stack of the thread, if any.
    ///
    pub(super) fn take_kernel_stack(&mut self) -> Option<KernelStack> {
        self.kernel_stack.take()
    }

    ///
    /// # Description
    ///
    /// Checks the guard watermark of the kernel stack for corruption.
    ///
    /// # Returns
    ///
    /// Upon success (watermark intact or no kernel stack), `Ok(())` is returned. Upon failure
    /// (watermark corrupted), an error is returned.
    ///
    pub(super) fn check_guard_watermark(&self) -> Result<(), Error> {
        if let Some(ref kstack) = self.kernel_stack {
            kstack.check_guard_watermark()
        } else {
            Ok(())
        }
    }

    ///
    /// # Description
    ///
    /// Returns the guard threshold of the kernel stack, if any.
    ///
    /// # Returns
    ///
    /// The guard threshold value, or `None` if this thread has no kernel stack.
    ///
    #[cfg(feature = "exception-stack-guard")]
    pub(super) fn guard_threshold(&self) -> Option<u32> {
        self.kernel_stack.as_ref().map(|ks| ks.guard_threshold())
    }

    ///
    /// # Description
    ///
    /// Returns the user stack of the thread, if any.
    ///
    /// # Returns
    ///
    /// This function returns the user stack of the thread, if any.
    ///
    pub(super) fn take_user_stack(&mut self) -> Option<UserStack> {
        self.user_stack.take()
    }

    ///
    /// # Description
    ///
    /// Sets the base address for the user-space thread data area in the target thread state.
    ///
    /// # Parameters
    ///
    /// - `user_tda`: Optional thread data area pointer to set.
    ///
    pub(super) fn store_thread_data_area(&mut self, user_tda: Option<VirtualAddress>) {
        self.user_tda = user_tda;
    }

    ///
    /// # Description
    ///
    /// Returns the base address for the user-space thread data area stored in the target thread
    /// state.
    ///
    /// # Returns
    ///
    /// This function returns the base address for the user-space thread data area stored in the
    /// target thread state.
    ///
    pub(super) fn get_thread_data_area(&self) -> Option<VirtualAddress> {
        self.user_tda
    }

    ///
    /// # Description
    ///
    /// Returns the set of signals currently blocked for this thread.
    ///
    /// # Returns
    ///
    /// The per-thread blocked-signal mask.
    ///
    pub(crate) fn blocked(&self) -> u64 {
        self.blocked
    }

    ///
    /// # Description
    ///
    /// Replaces the set of signals currently blocked for this thread.
    ///
    /// # Parameters
    ///
    /// - `mask`: The new per-thread blocked-signal mask.
    ///
    pub(crate) fn set_blocked(&mut self, mask: u64) {
        self.blocked = mask;
    }

    ///
    /// # Description
    ///
    /// Returns the set of signals pending specifically against this thread.
    ///
    /// # Returns
    ///
    /// The per-thread pending-signal set.
    ///
    pub(crate) fn pending(&self) -> u64 {
        self.pending
    }

    /// Returns this thread's caught-signal delivery epoch, modulo 2^32.
    pub(crate) fn signal_epoch(&self) -> u32 {
        self.signal_epoch
    }

    /// Advances the epoch after a caught signal's frame has been installed.
    pub(crate) fn record_signal_delivery(&mut self) {
        self.signal_epoch = self.signal_epoch.wrapping_add(1);
    }

    ///
    /// # Description
    ///
    /// Replaces the set of signals pending specifically against this thread.
    ///
    /// # Parameters
    ///
    /// - `set`: The new per-thread pending-signal set.
    ///
    pub(crate) fn set_pending(&mut self, set: u64) {
        self.pending = set;
    }

    ///
    /// # Description
    ///
    /// Adds `signum` to the thread-directed pending set.
    ///
    /// # Parameters
    ///
    /// - `signum`: The signal number (1-based).
    ///
    pub(crate) fn post_pending(&mut self, signum: usize) {
        if signum != 0 && signum <= SIG_MAX {
            self.pending |= 1u64 << (signum - 1);
        }
    }

    ///
    /// # Description
    ///
    /// Removes `signum` from the thread-directed pending set.
    ///
    /// # Parameters
    ///
    /// - `signum`: The signal number (1-based).
    ///
    pub(crate) fn clear_pending(&mut self, signum: usize) {
        if signum != 0 && signum <= SIG_MAX {
            self.pending &= !(1u64 << (signum - 1));
        }
    }

    ///
    /// # Description
    ///
    /// Returns the signals that the thread waits for in `sigtimedwait()`.
    ///
    /// # Returns
    ///
    /// The set of signals, which is empty when the thread does not wait.
    ///
    pub(crate) fn awaited(&self) -> u64 {
        self.awaited
    }

    ///
    /// # Description
    ///
    /// Replaces the signals that the thread waits for in `sigtimedwait()`.
    ///
    /// # Parameters
    ///
    /// - `set`: The signals that the thread waits for, or zero when it stops waiting.
    ///
    pub(crate) fn set_awaited(&mut self, set: u64) {
        self.awaited = set;
    }

    ///
    /// # Description
    ///
    /// Returns the original mask awaiting a pending `sigsuspend()`'s interrupting signal frame.
    ///
    pub(crate) fn saved_blocked(&self) -> Option<u64> {
        self.saved_blocked
    }

    ///
    /// # Description
    ///
    /// Takes the original mask after a signal frame is built or a pending `sigsuspend()` fails.
    ///
    /// # Returns
    ///
    /// The saved mask, or [`None`] if no suspension is awaiting delivery.
    ///
    pub(crate) fn take_saved_blocked(&mut self) -> Option<u64> {
        self.saved_blocked.take()
    }

    ///
    /// # Description
    ///
    /// Records the mask to restore once a pending `sigsuspend()` completes.
    ///
    /// # Parameters
    ///
    /// - `mask`: The mask to restore, or [`None`] to clear any pending restoration.
    ///
    pub(crate) fn set_saved_blocked(&mut self, mask: Option<u64>) {
        self.saved_blocked = mask;
    }

    ///
    /// # Description
    ///
    /// Records the kernel call to restart should the interrupting signal request `SA_RESTART`.
    ///
    /// # Parameters
    ///
    /// - `restart`: The kernel-call number and arguments of the interrupted blocking call.
    ///
    pub(crate) fn set_restart(&mut self, restart: KcallRestart) {
        self.restart = Some(restart);
    }

    ///
    /// # Description
    ///
    /// Takes the recorded restart information, clearing it.
    ///
    /// # Returns
    ///
    /// The recorded [`KcallRestart`], or [`None`] if no blocking call was interrupted by a caught
    /// signal at this kernel-call boundary.
    ///
    pub(crate) fn take_restart(&mut self) -> Option<KcallRestart> {
        self.restart.take()
    }

    ///
    /// # Description
    ///
    /// Arms the restart that the thread performs with its next kernel call.
    ///
    /// # Parameters
    ///
    /// - `restart`: The restart, or [`None`] to disarm it.
    ///
    pub(crate) fn set_resumed_restart(&mut self, restart: Option<KcallRestart>) {
        self.resumed_restart = restart;
    }

    ///
    /// # Description
    ///
    /// Returns the restart that the thread performs with its next kernel call, if any.
    ///
    pub(crate) fn resumed_restart(&self) -> Option<KcallRestart> {
        self.resumed_restart
    }

    ///
    /// # Description
    ///
    /// Takes the restart that the thread performs with its next kernel call, disarming it.
    ///
    /// # Returns
    ///
    /// The armed [`KcallRestart`], or [`None`] if no restart is armed.
    ///
    pub(crate) fn take_resumed_restart(&mut self) -> Option<KcallRestart> {
        self.resumed_restart.take()
    }

    ///
    /// # Description
    ///
    /// Returns the top (highest address) of this thread's kernel stack.
    ///
    /// When the thread enters the kernel from user mode, the processor switches to this stack and
    /// the hardware-saved trap frame (and the registers preserved by the kernel-call entry stub)
    /// lie at fixed offsets below this address. The signal-delivery machinery uses this to locate
    /// and rewrite the interrupted user context.
    ///
    /// # Returns
    ///
    /// The virtual address of the top of the kernel stack, or [`None`] if this thread has no
    /// kernel stack.
    ///
    pub(crate) fn kernel_stack_top(&self) -> Option<VirtualAddress> {
        self.kernel_stack
            .as_ref()
            .map(|kstack| kstack.top().into_inner())
    }
}

impl fmt::Debug for ThreadState {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "Thread {{ id: {:?} }}", self.id)
    }
}

impl Drop for ThreadState {
    fn drop(&mut self) {
        if !self.locked_mutexes.is_empty() {
            error!(
                "drop(): dropping thread state with locked mutexes (self.id={:?}, \
                 self.locked_mutexes={:?})",
                self.id, self.locked_mutexes
            );
        }
    }
}
