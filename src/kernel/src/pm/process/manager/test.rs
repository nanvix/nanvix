// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use super::{
    delivery::{
        DeliveryBroker,
        DeliverySequence,
    },
    PreparedProcess,
};
#[cfg(target_arch = "x86")]
use crate::hal::arch::{
    join_kcall_result,
    split_kcall_result,
};
use crate::{
    hal::{
        arch::{
            x86::cpu::FpuState,
            ContextInformation,
        },
        io::{
            IoMemoryAllocator,
            IoMemoryRegion,
            MmioTag,
        },
        mem::{
            AccessPermission,
            Address,
            FrameAddress,
            MmioCachePolicy,
            PageAligned,
            PageRange,
            TruncatedMemoryRegion,
        },
        platform::region_tags::PVCLOCK_MMIO_TAG,
        Hal,
    },
    ipc::Mailbox,
    mm::{
        elf::Elf32Fhdr,
        kstack::KernelStack,
        VirtMemoryManager,
        Vmem,
    },
    pm::{
        process::{
            new_test_process_termination_credit,
            new_test_thread_termination_credit,
            state::{
                signal::{
                    default_action,
                    DefaultAction,
                    KillOutcome,
                    SignalControl,
                    SignalDisposition,
                    SignalHandler,
                    TimerClock,
                    TimerNow,
                    TimerTable,
                    WaitStep,
                },
                InterruptedProcess,
                PendingProcessTermination,
                ProcessRefMut,
                RunnableProcess,
                RunningProcess,
                SleepingProcess,
                ZombieProcess,
            },
            LifecycleCreationReservation,
            LifecycleTerminationCredit,
            ThreadLifecycleReservation,
            ThreadLifecycleTerminationCredit,
        },
        thread::{
            InterruptReason,
            ReadyThread,
            ThreadManager,
        },
        ProcessManager,
    },
};
use ::alloc::boxed::Box;
use ::config::{
    kernel::{
        COND_OPEN_MAX,
        MUTEX_OPEN_MAX,
        SCHEDULER_FREQ,
    },
    memory_layout::{
        USER_MMIO_BASE_RAW,
        USER_MMIO_SIZE,
    },
};
use ::core::cell::Cell;
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    event::{
        ProcessCreationInfo,
        ProcessRole,
        ProcessTerminationInfo,
        ThreadTerminationInfo,
    },
    ipc::{
        Message,
        MessageReceiver,
        MessageSender,
        MessageType,
    },
    mm::VirtualAddress,
    pm::{
        Capability,
        ConditionAddress,
        MutexAddress,
        ProcessIdentifier,
        SigInfo,
        SigQueueRequest,
        SigSet,
        ThreadCreateArgs,
        ThreadIdentifier,
        TimerEvent,
        TimerSpec,
        SIGALRM,
        SIGCHLD,
        SIGCONT,
        SIGEV_SIGNAL,
        SIGEV_THREAD,
        SIGKILL,
        SIGQUEUE_MAX,
        SIGQUIT,
        SIGRTMIN,
        SIGSTOP,
        SIGTERM,
        SIGTSTP,
        SIGTTIN,
        SIGUSR1,
        SIGUSR2,
        SIGWINCH,
        SIG_BLOCK,
        SIG_UNBLOCK,
        SI_QUEUE,
        SI_TIMER,
        SI_USER,
    },
    time::SystemTime,
    ExitStatus,
};

//==================================================================================================
// Process Manager Test Helpers
//==================================================================================================

impl ProcessManager {
    ///
    /// # Description
    ///
    /// Injects one failure into the next standalone thread or `execv()` thread preparation.
    ///
    fn inject_thread_lifecycle_creation_failure(&mut self) {
        self.fail_next_thread_lifecycle_creation = true;
    }

    ///
    /// # Description
    ///
    /// Injects one failure into the next process creation, after it reserves lifecycle capacity.
    ///
    fn inject_lifecycle_creation_failure(&mut self) {
        self.fail_next_lifecycle_creation = true;
    }

    ///
    /// # Description
    ///
    /// Reports whether the currently running process owns any "special" resources, as
    /// defined by [`crate::pm::process::state::ProcessState::has_special_resources`].
    ///
    /// Thin test-only accessor used by in-kernel tests; it avoids widening the visibility of
    /// [`Self::get_running`]. The `duplicate()` kernel call checks the narrower
    /// [`crate::pm::process::state::ProcessState::has_special_resources_for`] directly through
    /// its internal `get_running()` view.
    ///
    pub fn current_has_special_resources(&self) -> bool {
        self.get_running().state().has_special_resources()
    }

    ///
    /// # Description
    ///
    /// Returns a shared reference to the currently running process's virtual address space.
    ///
    /// Thin test-only accessor used by in-kernel tests that need a reference [`Vmem`] to clone
    /// from (e.g. via [`crate::mm::VirtMemoryManager::new_vmem`]). Production code paths reach
    /// this through the internal [`Self::get_running`] view instead.
    ///
    pub fn current_vmem(&self) -> &Vmem {
        self.get_running().state().vmem()
    }

    /// Queues a synthetic creation record without retaining a future termination credit.
    pub(crate) fn queue_test_process_creation(
        &mut self,
        info: ProcessCreationInfo,
    ) -> Result<(), Error> {
        let reservation: LifecycleCreationReservation = self.delivery.try_reserve_creation()?;
        let credit: LifecycleTerminationCredit = self.delivery.commit_creation(reservation, info);
        self.delivery.release_termination(credit);
        Ok(())
    }

    ///
    /// # Description
    ///
    /// Queues a thread-termination record through the same reservation, creation commit, and
    /// termination commit steps that a production thread follows.
    ///
    /// # Parameters
    ///
    /// - `info`: Thread-termination record to queue.
    ///
    /// # Returns
    ///
    /// Upon success, empty is returned. Otherwise, an error is returned instead.
    ///
    /// # Errors
    ///
    /// This function returns an error if thread lifecycle capacity is exhausted.
    ///
    pub(crate) fn queue_test_thread_termination(
        &mut self,
        info: ThreadTerminationInfo,
    ) -> Result<(), Error> {
        let reservation: ThreadLifecycleReservation =
            self.delivery.try_reserve_thread_creation()?;
        let credit: ThreadLifecycleTerminationCredit =
            self.delivery.commit_thread_creation(reservation);
        self.delivery.commit_thread_termination(credit, info);
        Ok(())
    }

    ///
    /// # Description
    ///
    /// Reports the lifecycle capacity that is reserved or held by undelivered records.
    ///
    /// # Returns
    ///
    /// The number of lifecycle slots in use, or [`None`] if accounting overflows.
    ///
    pub(crate) fn lifecycle_capacity_in_use(&self) -> Option<usize> {
        self.delivery.capacity_in_use()
    }

    ///
    /// # Description
    ///
    /// Receives the oldest lifecycle record, as the owner of the lifecycle event class does.
    ///
    /// # Returns
    ///
    /// The lifecycle message, or [`None`] if no lifecycle record is buffered.
    ///
    pub(crate) fn receive_test_lifecycle(&mut self) -> Option<Message> {
        receive_lifecycle(&mut self.delivery)
    }

    ///
    /// # Description
    ///
    /// Runs the kernel stack guard check of the running thread, as the scheduler does before it
    /// switches away from that thread.
    ///
    /// # Returns
    ///
    /// `true` if the stack guard watermark was checked, or `false` if the check was skipped.
    ///
    pub(crate) fn run_stack_guard_check(&self) -> bool {
        self.check_running_stack_guard()
    }

    ///
    /// # Description
    ///
    /// Creates a process whose only thread runs a kernel function, through the lifecycle
    /// reservation and commit steps of process creation, and makes it ready to run. The thread runs
    /// `entry` on its own kernel stack, with interrupts disabled, once the scheduler switches to it.
    ///
    /// # Parameters
    ///
    /// - `mm`: Virtual memory manager that provides the address space and the kernel stack.
    /// - `pid`: Identifier of the process. It is not taken from the identifier sequence, so the
    ///   processes that are created afterwards keep their identifiers.
    /// - `entry`: Kernel function that the thread runs. It cannot return, so it must terminate the
    ///   process.
    ///
    /// # Returns
    ///
    /// Upon success, the identifier of the thread is returned. Otherwise, an error is returned
    /// instead.
    ///
    /// # Errors
    ///
    /// This function returns an error if lifecycle capacity, a thread identifier, the address space,
    /// or the kernel stack cannot be obtained.
    ///
    pub(crate) fn spawn_kernel_test_process(
        &mut self,
        mm: &mut VirtMemoryManager,
        pid: ProcessIdentifier,
        entry: extern "C" fn() -> !,
    ) -> Result<ThreadIdentifier, Error> {
        let parent: ProcessIdentifier = ProcessIdentifier::KERNEL;
        let (reservation, thread_reservation, (tid, next_tid, mut prepared)): (
            LifecycleCreationReservation,
            ThreadLifecycleReservation,
            (ThreadIdentifier, ThreadIdentifier, PreparedProcess),
        ) = self.prepare_lifecycle_creation(|manager| {
            let (tid, next_tid): (ThreadIdentifier, ThreadIdentifier) =
                manager.tm.try_next_tid()?;
            let vmem: Vmem = mm.new_vmem(manager.get_running().state().vmem())?;
            let kernel_stack: KernelStack = KernelStack::new(mm)?;
            let context: ContextInformation = forge_kernel_context(&vmem, &kernel_stack, entry)?;
            let thread: ReadyThread =
                manager
                    .tm
                    .create_thread(tid, Some(kernel_stack), None, None, context);
            let process: RunnableProcess =
                RunnableProcess::new_uncommitted(pid, parent, thread, vmem);
            Ok((tid, next_tid, PreparedProcess::new(process)))
        })?;

        self.tm.commit_next_tid(next_tid);
        self.live_count += 1;
        let role: ProcessRole = self.classify_role(pid, parent);
        let termination_credit: LifecycleTerminationCredit = self
            .delivery
            .commit_creation(reservation, ProcessCreationInfo::new(pid, parent, role));
        let thread_termination_credit: ThreadLifecycleTerminationCredit =
            self.delivery.commit_thread_creation(thread_reservation);
        prepared.install_termination_credit(termination_credit);
        prepared.install_thread_termination_credit(thread_termination_credit);
        prepared.enqueue(&mut self.ready);
        Ok(tid)
    }
}

///
/// # Description
///
/// Forges the execution context of a kernel thread that starts at `entry`. The context switch
/// returns into `entry` from the top of the kernel stack, where a null return address lies above
/// the entry address as if `entry` had been called. The stack pointer that `entry` starts with is
/// then aligned as a function entry expects on both x86 and x86_64.
///
/// # Parameters
///
/// - `vmem`: Address space of the thread.
/// - `kernel_stack`: Kernel stack of the thread, which no thread uses yet.
/// - `entry`: Kernel function that the thread runs.
///
/// # Returns
///
/// Upon success, the execution context of the thread is returned. Otherwise, an error is returned
/// instead.
///
/// # Errors
///
/// This function returns an error if the page directory of `vmem` cannot be resolved.
///
fn forge_kernel_context(
    vmem: &Vmem,
    kernel_stack: &KernelStack,
    entry: extern "C" fn() -> !,
) -> Result<ContextInformation, Error> {
    let top: usize = kernel_stack.top().into_raw_value();
    let frame: *mut usize = (top - 2 * ::core::mem::size_of::<usize>()) as *mut usize;
    // SAFETY: the frame lies in the two topmost words of a kernel stack that no thread uses yet.
    unsafe {
        frame.write(entry as *const () as usize);
        frame.add(1).write(0);
    }
    Ok(ContextInformation::new(vmem.cr3_value()?, frame as usize, top))
}

//==================================================================================================
// Test Helpers
//==================================================================================================

fn test_pid() -> ProcessIdentifier {
    ProcessIdentifier::from(1000)
}

fn test_tid() -> ThreadIdentifier {
    ThreadIdentifier::from(1000)
}

/// Returns the bit for signal `signum` (1-based) in a signal set.
fn signal_bit(signum: usize) -> SigSet {
    1u64 << (signum - 1)
}

/// Creates a credited ready thread with signal state for a local process-manager fixture.
fn signal_thread(tid: ThreadIdentifier, blocked: SigSet, pending: SigSet) -> ReadyThread {
    let mut thread: ReadyThread = ReadyThread::new(
        tid,
        Some(new_test_thread_termination_credit()),
        None,
        None,
        None,
        ContextInformation::default(),
        // SAFETY: the in-kernel test runner serializes FPU initialization.
        unsafe { FpuState::new() },
    );
    thread.thread_state_mut().set_blocked(blocked);
    thread.thread_state_mut().set_pending(pending);
    thread
}

///
/// # Description
///
/// Creates a lifecycle broker fixture for an in-kernel test.
///
/// # Returns
///
/// The broker fixture, or [`None`] if it could not be created.
///
fn new_broker() -> Option<DeliveryBroker> {
    match DeliveryBroker::new() {
        Ok(broker) => Some(broker),
        Err(error) => {
            error!("failed to create lifecycle broker fixture (error={error:?})");
            None
        },
    }
}

fn creation_info() -> ProcessCreationInfo {
    ProcessCreationInfo::new(test_pid(), ProcessIdentifier::KERNEL, ProcessRole::User)
}

fn termination_info() -> ProcessTerminationInfo {
    ProcessTerminationInfo::new(
        test_pid(),
        ExitStatus::ok(),
        ProcessIdentifier::KERNEL,
        ProcessRole::User,
    )
}

fn ipc_message(receiver: MessageReceiver) -> Message {
    Message {
        source: MessageSender::KERNEL,
        destination: receiver,
        message_type: MessageType::Ipc,
        ..Message::default()
    }
}

fn commit_creation(broker: &mut DeliveryBroker) -> Option<LifecycleTerminationCredit> {
    let reservation: LifecycleCreationReservation = match broker.try_reserve_creation() {
        Ok(reservation) => reservation,
        Err(error) => {
            error!("failed to reserve lifecycle creation capacity (error={error:?})");
            return None;
        },
    };
    Some(broker.commit_creation(reservation, creation_info()))
}

///
/// # Description
///
/// Selects and commits the lifecycle record at the head of a delivery broker.
///
/// # Parameters
///
/// - `broker`: Delivery broker from which to receive a lifecycle record.
///
/// # Returns
///
/// The committed lifecycle message, or [`None`] if no lifecycle record is buffered.
///
fn receive_lifecycle(broker: &mut DeliveryBroker) -> Option<Message> {
    let (sequence, message): (DeliverySequence, Message) = broker.peek_lifecycle(test_pid())?;
    broker.commit_lifecycle(sequence);
    Some(message)
}

///
/// # Description
///
/// Receives one lifecycle message and verifies its type and serialized payload.
///
/// # Parameters
///
/// - `broker`: Delivery broker from which to receive the lifecycle record.
/// - `message_type`: Expected message type.
/// - `expected_payload`: Expected serialized payload prefix.
///
/// # Returns
///
/// `true` if the next lifecycle message matches the expected type and payload, otherwise `false`.
///
/// # Panics
///
/// This function panics if `expected_payload` is larger than [`Message::PAYLOAD_SIZE`].
///
fn receive_expected_lifecycle(
    broker: &mut DeliveryBroker,
    message_type: MessageType,
    expected_payload: &[u8],
) -> bool {
    let message: Message = match receive_lifecycle(broker) {
        Some(message) => message,
        None => {
            error!("expected lifecycle record was not queued (type={message_type:?})");
            return false;
        },
    };
    if message.message_type != message_type
        || message.payload[..expected_payload.len()] != *expected_payload
    {
        error!("lifecycle record did not match expected type or payload");
        return false;
    }
    true
}

///
/// # Description
///
/// Creates a local process manager whose running process is a single credited user thread.
///
/// # Returns
///
/// The local process-manager fixture, or [`None`] if its resources could not be prepared.
///
pub(super) fn new_user_process_manager() -> Option<ProcessManager> {
    new_process_manager_running(ProcessIdentifier::from(1), ProcessIdentifier::KERNEL)
}

///
/// # Description
///
/// Creates a local process manager whose running process is a single credited user thread with a
/// given identity.
///
/// # Parameters
///
/// - `pid`: Identifier of the running process.
/// - `parent`: Identifier of the parent of the running process.
///
/// # Returns
///
/// The local process-manager fixture, or [`None`] if its resources could not be prepared.
///
fn new_process_manager_running(
    pid: ProcessIdentifier,
    parent: ProcessIdentifier,
) -> Option<ProcessManager> {
    // SAFETY: process-manager tests run on one core with interrupts disabled and hold no other
    // reference to either global manager.
    let global_pm: &ProcessManager = unsafe { ProcessManager::get() };
    let mm: &VirtMemoryManager = unsafe { VirtMemoryManager::get() };
    let root: Vmem = match mm.new_vmem(global_pm.current_vmem()) {
        Ok(vmem) => vmem,
        Err(error) => {
            error!("failed to create local process-manager root vmem (error={error:?})");
            return None;
        },
    };
    let user_vmem: Vmem = match mm.new_vmem(global_pm.current_vmem()) {
        Ok(vmem) => vmem,
        Err(error) => {
            error!("failed to create local user-process vmem (error={error:?})");
            return None;
        },
    };
    let (kernel, tm): (ReadyThread, ThreadManager) = crate::pm::thread::init();
    let mut manager: ProcessManager = match ProcessManager::new(false, kernel, root, tm) {
        Ok(manager) => manager,
        Err(error) => {
            error!("failed to create local process manager (error={error:?})");
            return None;
        },
    };
    let (tid, next_tid): (ThreadIdentifier, ThreadIdentifier) = match manager.tm.try_next_tid() {
        Ok(ids) => ids,
        Err(error) => {
            error!("failed to reserve local user thread identifier (error={error:?})");
            return None;
        },
    };
    let thread: ReadyThread = ReadyThread::new(
        tid,
        Some(new_test_thread_termination_credit()),
        None,
        None,
        None,
        ContextInformation::default(),
        // SAFETY: calls to FpuState::new are synchronized by the single-threaded test runner.
        unsafe { FpuState::new() },
    );
    let mut process: RunnableProcess =
        RunnableProcess::new_uncommitted(pid, parent, thread, user_vmem);
    process.install_termination_credit(new_test_process_termination_credit());
    let (running, reason, _ctx, _user_tda): (
        RunningProcess,
        Option<crate::pm::thread::InterruptReason>,
        *mut ContextInformation,
        Option<VirtualAddress>,
    ) = process.run();
    if reason.is_some() {
        error!("local user process was unexpectedly interrupted");
        return None;
    }
    manager.tm.commit_next_tid(next_tid);
    manager.running = Some(running);
    Some(manager)
}

///
/// # Description
///
/// Snapshots state that must remain unchanged after failed standalone thread preparation.
///
/// # Parameters
///
/// - `pm`: Process manager to snapshot.
///
/// # Returns
///
/// A tuple containing the next thread identifiers, lifecycle capacity in use, running process and
/// thread identifiers, and ready-queue length.
///
/// # Panics
///
/// This function panics if `pm` does not contain a running process.
///
fn thread_creation_state(
    pm: &ProcessManager,
) -> (
    Option<(ThreadIdentifier, ThreadIdentifier)>,
    Option<usize>,
    ProcessIdentifier,
    ThreadIdentifier,
    usize,
) {
    (
        pm.tm.try_next_tid().ok(),
        pm.delivery.capacity_in_use(),
        pm.get_running().state().pid(),
        pm.get_running().get_tid(),
        pm.ready.len(),
    )
}

///
/// # Description
///
/// Disarms and reports whether the standalone thread-preparation injection was consumed.
///
/// # Parameters
///
/// - `pm`: Process manager whose injection flag is disarmed.
///
/// # Returns
///
/// `true` if the injection was consumed by the call under test, otherwise `false`.
///
fn thread_injection_was_consumed(pm: &mut ProcessManager) -> bool {
    !::core::mem::take(&mut pm.fail_next_thread_lifecycle_creation)
}

///
/// # Description
///
/// Builds arguments that create a user thread in a local process-manager fixture.
///
/// # Returns
///
/// Thread-creation arguments whose entry point and stack lie in the user address space.
///
fn test_thread_create_args() -> ThreadCreateArgs {
    ThreadCreateArgs {
        user_fn: VirtualAddress::from_raw_value(::config::memory_layout::USER_BASE_RAW),
        user_fn_arg0: 0,
        user_fn_arg1: 0,
        user_stack_base: VirtualAddress::from_raw_value(
            ::config::memory_layout::USER_STACK_TOP_RAW - ::arch::mem::PAGE_SIZE,
        ),
        user_stack_size: ::arch::mem::PAGE_SIZE,
        user_tda: None,
    }
}

///
/// # Description
///
/// Creates a thread in the running process through the production creation path.
///
/// # Parameters
///
/// - `pm`: Process manager whose running process receives the thread.
///
/// # Returns
///
/// Upon success, the identifier of the new thread is returned. Otherwise, the creation error is
/// returned instead.
///
fn create_test_thread(pm: &mut ProcessManager) -> Result<ThreadIdentifier, Error> {
    let pid: ProcessIdentifier = pm.get_running().state().pid();
    // SAFETY: the local process manager is not aliased and tests run with interrupts disabled.
    let mm: &mut VirtMemoryManager = unsafe { VirtMemoryManager::get_mut() };
    pm.create_thread(mm, pid, &test_thread_create_args())
}

///
/// # Description
///
/// Detaches a ready thread of the running process, runs it, terminates it through the production
/// thread-exit transition, switches back to the calling thread, and reaps the zombie through the
/// production reaper that thread admission drains. Termination alone keeps the thread's execution
/// capacity and only the reap releases it, while the termination record of the thread stays queued
/// in the delivery broker until a consumer receives it.
///
/// # Parameters
///
/// - `pm`: Process manager whose running process owns the thread.
/// - `tid`: Identifier of the ready thread to terminate.
/// - `status`: Exit status of the thread.
///
/// # Returns
///
/// `true` if the thread terminated and the reaper reaped it, otherwise `false`.
///
fn exit_and_reap_thread(
    pm: &mut ProcessManager,
    tid: ThreadIdentifier,
    status: ExitStatus,
) -> bool {
    let pid: ProcessIdentifier = pm.get_running().state().pid();
    if !matches!(pm.do_detach_thread(pid, tid), Ok(None)) {
        error!("failed to detach a live thread (tid={tid:?})");
        return false;
    }
    let live_before_exit: usize = pm.tm.live_count();

    let caller: RunningProcess = pm.take_running();
    let caller_tid: ThreadIdentifier = caller.get_tid();
    let (runnable, _ctx) = caller.schedule();
    // A freshly created thread was admitted before the caller was rescheduled, so it runs first.
    let (running, reason, _ctx, _user_tda) = runnable.run();
    if reason.is_some() || running.get_tid() != tid {
        error!("expected thread {tid:?} to run (running={:?})", running.get_tid());
        return false;
    }

    let delivery: &mut DeliveryBroker = &mut pm.delivery;
    let (transition, deferred) = running.exit_thread(status, &mut |pending| {
        ProcessManager::commit_thread_termination(delivery, pending);
    });
    // As in the production thread-exit path, the zombie of a detached thread waits for the reaper
    // until the switch away from its context completes.
    let runnable: RunnableProcess = match (transition, deferred) {
        (Ok((_join_cond, runnable, _ctx)), Some(zombie)) => {
            pm.deferred_reap.push((pid, zombie));
            runnable
        },
        _ => {
            error!("detached thread exit left an unexpected process state (tid={tid:?})");
            return false;
        },
    };
    let (running, reason, _ctx, _user_tda) = runnable.run();
    if reason.is_some() || running.get_tid() != caller_tid {
        error!("calling thread did not resume after thread exit (tid={tid:?})");
        return false;
    }
    pm.running = Some(running);

    if pm.tm.live_count() != live_before_exit {
        error!("thread termination released execution capacity before the reap (tid={tid:?})");
        return false;
    }
    // SAFETY: the local process manager is not aliased and tests run with interrupts disabled.
    let mm: &mut VirtMemoryManager = unsafe { VirtMemoryManager::get_mut() };
    if pm.reap_pending_zombies(mm) != 1 {
        error!("thread admission reaper did not reap the terminated thread (tid={tid:?})");
        return false;
    }
    true
}

//==================================================================================================
// Tests
//==================================================================================================

///
/// # Description
///
/// Verifies that an intra-process context switch that follows the exhaustion of the outgoing
/// thread's quantum resets the quantum for the incoming thread.
///
/// This is a regression test for the quantum-inheritance starvation bug (issue #1695): when a
/// thread is preempted because its quantum reached zero and the scheduler selects another thread of
/// the same process, the incoming thread must not inherit the exhausted quantum. Otherwise it is
/// immediately preempted on the next tick and is permanently starved by its sibling threads.
///
fn test_intra_process_switch_resets_exhausted_quantum() -> bool {
    let pid: ProcessIdentifier = ProcessIdentifier::from(1);

    // The outgoing thread exhausted its quantum (remaining == 0) and the scheduler selected another
    // thread of the same process. The incoming thread must start with a fresh quantum.
    let quantum: usize = ProcessManager::next_thread_quantum(pid, pid, 0);
    if quantum != SCHEDULER_FREQ {
        error!(
            "intra-process switch after quantum exhaustion did not reset the quantum (got {}, \
             expected {})",
            quantum, SCHEDULER_FREQ
        );
        return false;
    }

    true
}

///
/// # Description
///
/// Verifies that an intra-process context switch that follows a voluntary yield (the outgoing
/// thread still had quantum left) preserves the remaining quantum for the incoming thread.
///
/// This ensures the fix for issue #1695 does not regress into unconditionally resetting the quantum
/// on every thread switch (the naive fix), which would let a process whose threads frequently yield
/// accumulate more than its fair share of CPU time and starve other processes.
///
fn test_intra_process_switch_preserves_remaining_quantum() -> bool {
    let pid: ProcessIdentifier = ProcessIdentifier::from(1);

    // Pick a remaining quantum that is strictly between zero and a full quantum.
    let remaining: usize = SCHEDULER_FREQ / 2;
    let quantum: usize = ProcessManager::next_thread_quantum(pid, pid, remaining);
    if quantum != remaining {
        error!(
            "intra-process voluntary yield did not preserve the remaining quantum (got {}, \
             expected {})",
            quantum, remaining
        );
        return false;
    }

    true
}

///
/// # Description
///
/// Verifies that a cross-process context switch always starts the incoming process with a fresh
/// quantum, regardless of how much quantum the outgoing thread had left.
///
fn test_cross_process_switch_resets_quantum() -> bool {
    let previous_pid: ProcessIdentifier = ProcessIdentifier::from(1);
    let next_pid: ProcessIdentifier = ProcessIdentifier::from(2);

    // A cross-process switch must reset the quantum whether or not the outgoing thread had quantum
    // left.
    for remaining in [0, SCHEDULER_FREQ / 2, SCHEDULER_FREQ] {
        let quantum: usize = ProcessManager::next_thread_quantum(next_pid, previous_pid, remaining);
        if quantum != SCHEDULER_FREQ {
            error!(
                "cross-process switch did not reset the quantum (remaining={}, got {}, expected \
                 {})",
                remaining, quantum, SCHEDULER_FREQ
            );
            return false;
        }
    }

    true
}

///
/// # Description
///
/// Snapshots process-creation state that must not change when lifecycle reservation preparation
/// fails.
///
/// # Parameters
///
/// - `pm`: Process manager to snapshot.
///
/// # Returns
///
/// A tuple of the next process identifier, live count, ready-queue length, and lifecycle capacity
/// in use.
///
fn process_creation_state(pm: &ProcessManager) -> (ProcessIdentifier, usize, usize, Option<usize>) {
    (pm.next_pid, pm.live_count, pm.ready.len(), pm.delivery.capacity_in_use())
}

///
/// # Description
///
/// Disarms the injected creation failure and reports whether the call under test consumed it. An
/// unconsumed injection means the entry point returned before reserving lifecycle capacity, which
/// would leave the injection armed and break the next real process creation.
///
/// # Parameters
///
/// - `pm`: Process manager whose injection flag is disarmed.
///
/// # Returns
///
/// `true` if the injection was consumed by the call under test, otherwise `false`.
///
fn injection_was_consumed(pm: &mut ProcessManager) -> bool {
    !::core::mem::take(&mut pm.fail_next_lifecycle_creation)
}

/// Verifies `create_process()` rolls back both lifecycle reservations on an injected failure.
fn test_create_process_reservation_failure_rolls_back() -> bool {
    let elf: Elf32Fhdr = Elf32Fhdr {
        e_ident: [0u8; 16],
        e_type: 0,
        e_machine: 0,
        e_version: 0,
        e_entry: 0,
        e_phoff: 0,
        e_shoff: 0,
        e_flags: 0,
        e_ehsize: 0,
        e_phentsize: 0,
        e_phnum: 0,
        e_shentsize: 0,
        e_shnum: 0,
        e_shstrndx: 0,
    };
    // SAFETY: process-manager tests run on one core with interrupts disabled and hold no other
    // reference to either global manager.
    let pm: &mut ProcessManager = unsafe { ProcessManager::get_mut() };
    let mm: &mut VirtMemoryManager = unsafe { VirtMemoryManager::get_mut() };
    let before = process_creation_state(pm);
    pm.inject_lifecycle_creation_failure();

    match pm.create_process(mm, &elf, "", "") {
        Err(error) if error.code == ::sys::error::ErrorCode::OutOfMemory => {},
        Err(error) => {
            error!("injected create-process failure returned wrong error (error={error:?})");
            return false;
        },
        Ok(pid) => {
            error!("create_process() ignored injected reservation failure (pid={pid:?})");
            return false;
        },
    }
    if !injection_was_consumed(pm) {
        error!("create_process() failed before reserving lifecycle capacity");
        return false;
    }
    if process_creation_state(pm) != before {
        error!("create_process() changed state after reservation rollback");
        return false;
    }
    true
}

/// Verifies `duplicate_process()` rolls back both lifecycle reservations on an injected failure.
fn test_duplicate_process_reservation_failure_rolls_back() -> bool {
    let args: ThreadCreateArgs = ThreadCreateArgs {
        user_fn: VirtualAddress::from_raw_value(::config::memory_layout::USER_BASE_RAW),
        user_fn_arg0: 0,
        user_fn_arg1: 0,
        user_stack_base: VirtualAddress::from_raw_value(
            ::config::memory_layout::USER_STACK_TOP_RAW,
        ),
        user_stack_size: ::arch::mem::PAGE_SIZE,
        user_tda: None,
    };
    // SAFETY: process-manager tests run on one core with interrupts disabled and hold no other
    // reference to either global manager.
    let pm: &mut ProcessManager = unsafe { ProcessManager::get_mut() };
    let mm: &mut VirtMemoryManager = unsafe { VirtMemoryManager::get_mut() };
    let before = process_creation_state(pm);
    pm.inject_lifecycle_creation_failure();

    match pm.duplicate_process(mm, ProcessIdentifier::KERNEL, &args) {
        Err(error) if error.code == ::sys::error::ErrorCode::OutOfMemory => {},
        Err(error) => {
            error!("injected duplicate failure returned wrong error (error={error:?})");
            return false;
        },
        Ok(pid) => {
            error!("duplicate_process() ignored injected reservation failure (pid={pid:?})");
            return false;
        },
    }
    if !injection_was_consumed(pm) {
        error!("duplicate_process() failed before reserving lifecycle capacity");
        return false;
    }
    if process_creation_state(pm) != before {
        error!("duplicate_process() changed state after reservation rollback");
        return false;
    }
    true
}

///
/// # Description
///
/// Verifies that `duplicate_process()` is refused while a message that the calling thread could
/// receive is buffered, that is, one addressed to that thread or to its process, but not because of
/// a message addressed to another thread of the caller. In every case, the message stays buffered
/// in the mailbox of the caller. A failure is injected right after the check, so that an accepted
/// duplication fails without creating a child.
///
/// # Returns
///
/// `true` if only the messages that the calling thread could receive refuse the duplication and
/// every message stays buffered, otherwise `false`.
///
fn test_duplicate_process_ignores_messages_for_other_threads() -> bool {
    let Some(mut pm) = new_user_process_manager() else {
        return false;
    };
    let pid: ProcessIdentifier = pm.get_pid();
    let tid: ThreadIdentifier = pm.get_tid();
    let other_tid: ThreadIdentifier = match create_test_thread(&mut pm) {
        Ok(other_tid) => other_tid,
        Err(error) => {
            error!("failed to create a sibling of the calling thread (error={error:?})");
            return false;
        },
    };
    // SAFETY: the local process manager is not aliased and tests run with interrupts disabled.
    let mm: &mut VirtMemoryManager = unsafe { VirtMemoryManager::get_mut() };

    // Each case pairs the receiver of a buffered message with whether it refuses the duplication.
    let cases: [(ThreadIdentifier, bool); 3] = [
        (other_tid, false),
        (tid, true),
        (ThreadIdentifier::NONE, true),
    ];
    for (receiver_tid, refused) in cases {
        let receiver: MessageReceiver = MessageReceiver::new(pid, receiver_tid);
        if let Err(error) = pm.post_message(receiver, ipc_message(receiver)) {
            error!("failed to post a test message (receiver={receiver:?}, error={error:?})");
            return false;
        }
        pm.inject_lifecycle_creation_failure();
        let result: Result<ProcessIdentifier, Error> =
            pm.duplicate_process(mm, pid, &test_thread_create_args());
        let consumed: bool = injection_was_consumed(&mut pm);
        let purged: usize = pm.get_running_mut().state_mut().purge_messages();
        pm.note_messages_purged(purged);

        let expected: ErrorCode = if refused {
            ErrorCode::OperationNotPermitted
        } else {
            ErrorCode::OutOfMemory
        };
        if !matches!(&result, Err(error) if error.code == expected)
            || consumed == refused
            || purged != 1
        {
            error!(
                "duplicate_process() mishandled a buffered message (receiver={receiver:?}, \
                 result={result:?}, consumed={consumed}, purged={purged})"
            );
            return false;
        }
    }

    true
}

///
/// # Description
///
/// Verifies ordinary thread preparation releases its reservation on failure.
///
/// # Returns
///
/// `true` if failed preparation leaves identifiers, process state, and lifecycle capacity
/// unchanged, otherwise `false`.
///
fn test_create_thread_reservation_failure_rolls_back() -> bool {
    let Some(mut pm) = new_user_process_manager() else {
        return false;
    };
    let pid: ProcessIdentifier = pm.get_running().state().pid();
    let args: ThreadCreateArgs = ThreadCreateArgs {
        user_fn: VirtualAddress::from_raw_value(::config::memory_layout::USER_BASE_RAW),
        user_fn_arg0: 0,
        user_fn_arg1: 0,
        user_stack_base: VirtualAddress::from_raw_value(
            ::config::memory_layout::USER_STACK_TOP_RAW - ::arch::mem::PAGE_SIZE,
        ),
        user_stack_size: ::arch::mem::PAGE_SIZE,
        user_tda: None,
    };
    let before = thread_creation_state(&pm);
    pm.inject_thread_lifecycle_creation_failure();
    // SAFETY: the local process manager is not aliased and tests run with interrupts disabled.
    let mm: &mut VirtMemoryManager = unsafe { VirtMemoryManager::get_mut() };
    match pm.create_thread(mm, pid, &args) {
        Err(error) if error.code == ::sys::error::ErrorCode::OutOfMemory => {},
        Err(error) => {
            error!("injected create-thread failure returned wrong error (error={error:?})");
            return false;
        },
        Ok(tid) => {
            error!("create_thread() ignored injected reservation failure (tid={tid:?})");
            return false;
        },
    }
    if !thread_injection_was_consumed(&mut pm) || thread_creation_state(&pm) != before {
        error!("create_thread() changed state or leaked capacity after reservation rollback");
        return false;
    }
    true
}

///
/// # Description
///
/// Verifies `execv()` replacement-thread preparation releases its reservation on failure.
///
/// # Returns
///
/// `true` if failed replacement preparation leaves the process and lifecycle capacity unchanged,
/// otherwise `false`.
///
fn test_execv_thread_reservation_failure_rolls_back() -> bool {
    let Some(mut pm) = new_user_process_manager() else {
        return false;
    };
    let pid: ProcessIdentifier = pm.get_running().state().pid();
    let before = thread_creation_state(&pm);
    pm.inject_thread_lifecycle_creation_failure();
    // SAFETY: the local process manager is not aliased and tests run with interrupts disabled.
    let mm: &mut VirtMemoryManager = unsafe { VirtMemoryManager::get_mut() };
    match pm.do_execv(
        mm,
        pid,
        VirtualAddress::from_raw_value(::config::memory_layout::USER_BASE_RAW),
        1,
        "",
        "",
    ) {
        Err(error) if error.code == ::sys::error::ErrorCode::OutOfMemory => {},
        Err(error) => {
            error!("injected execv preparation failure returned wrong error (error={error:?})");
            return false;
        },
        Ok(_) => {
            error!("execv() ignored injected thread reservation failure");
            return false;
        },
    }
    if !thread_injection_was_consumed(&mut pm) || thread_creation_state(&pm) != before {
        error!("execv() changed state or leaked capacity after thread reservation rollback");
        return false;
    }
    true
}

///
/// # Description
///
/// Verifies that reaping a terminated thread releases its execution capacity while its lifecycle
/// reservation stays held by the undelivered termination record until a consumer receives it.
///
/// # Returns
///
/// `true` if reap and delivery release execution and lifecycle capacity independently, otherwise
/// `false`.
///
fn test_reap_releases_execution_capacity_before_delivery() -> bool {
    let Some(mut pm) = new_user_process_manager() else {
        return false;
    };
    let pid: ProcessIdentifier = pm.get_running().state().pid();
    let status: ExitStatus = ExitStatus::from(0x0305_5000_u32);
    let live_before: usize = pm.tm.live_count();
    let lifecycle_before: Option<usize> = pm.delivery.capacity_in_use();

    let tid: ThreadIdentifier = match create_test_thread(&mut pm) {
        Ok(tid) => tid,
        Err(error) => {
            error!("failed to create lifecycle capacity fixture thread (error={error:?})");
            return false;
        },
    };
    if pm.tm.live_count() != live_before + 1
        || pm.delivery.capacity_in_use() != lifecycle_before.map(|in_use| in_use + 1)
        || pm.delivery.has_lifecycle()
    {
        error!("thread creation did not reserve execution and lifecycle capacity");
        return false;
    }

    if !exit_and_reap_thread(&mut pm, tid, status) {
        return false;
    }
    if pm.tm.live_count() != live_before {
        error!("reaping a terminated thread did not release its execution capacity");
        return false;
    }
    if pm.delivery.capacity_in_use() != lifecycle_before.map(|in_use| in_use + 1)
        || !pm.delivery.has_lifecycle()
    {
        error!("reaping released lifecycle capacity before its record was delivered");
        return false;
    }

    let expected: ThreadTerminationInfo = ThreadTerminationInfo::new(pid, tid, status);
    if !receive_expected_lifecycle(
        &mut pm.delivery,
        MessageType::ThreadTerminationEvent,
        &expected.to_ne_bytes(),
    ) {
        return false;
    }
    if pm.delivery.capacity_in_use() != lifecycle_before || pm.delivery.has_lifecycle() {
        error!("delivering the termination record did not release its lifecycle capacity");
        return false;
    }

    true
}

///
/// # Description
///
/// Verifies that a stalled lifecycle consumer backpressures thread creation deterministically and
/// without losing records. Each cycle creates, terminates, and reaps a thread, so execution
/// capacity stays available while undelivered termination records accumulate. Once every thread
/// lifecycle reservation is held by a record, creation fails without side effects until a delivery
/// releases one, and then every record is delivered exactly once in production order.
///
/// # Returns
///
/// `true` if backpressure is deterministic, creation resumes after delivery, and no record is lost,
/// otherwise `false`.
///
fn test_stalled_consumer_backpressures_thread_creation_without_loss() -> bool {
    let Some(mut pm) = new_user_process_manager() else {
        return false;
    };
    let pid: ProcessIdentifier = pm.get_running().state().pid();
    // Kernel-heap allocations are bounded by the slab size, so records are tracked on the stack.
    let mut produced: [Option<ThreadTerminationInfo>; ::config::kernel::MAX_THREADS] =
        [None; ::config::kernel::MAX_THREADS];
    let mut count: usize = 0;

    loop {
        let tid: ThreadIdentifier = match create_test_thread(&mut pm) {
            Ok(tid) => tid,
            Err(error) if error.code == ErrorCode::OutOfMemory => break,
            Err(error) => {
                error!("thread creation failed with an unexpected error (error={error:?})");
                return false;
            },
        };
        if count == produced.len() {
            error!("thread creation was never backpressured by a stalled consumer");
            return false;
        }
        let status: ExitStatus = match u32::try_from(count + 1) {
            Ok(cycle) => ExitStatus::from(cycle),
            Err(_) => {
                error!("thread lifecycle cycle count does not fit an exit status");
                return false;
            },
        };
        if !exit_and_reap_thread(&mut pm, tid, status) {
            return false;
        }
        produced[count] = Some(ThreadTerminationInfo::new(pid, tid, status));
        count += 1;
    }

    // Only the permanent bootstrap kernel thread lacks a termination reservation.
    if count != ::config::kernel::MAX_THREADS - 1 {
        error!("backpressure did not engage at thread lifecycle capacity (cycles={count})");
        return false;
    }
    if pm.tm.try_next_tid().is_err() {
        error!("reaped threads did not leave execution capacity available");
        return false;
    }

    // Backpressure is deterministic: further attempts fail the same way and change nothing.
    let before = thread_creation_state(&pm);
    match create_test_thread(&mut pm) {
        Err(error) if error.code == ErrorCode::OutOfMemory => {},
        Err(error) => {
            error!("backpressured thread creation returned the wrong error (error={error:?})");
            return false;
        },
        Ok(tid) => {
            error!("thread creation exceeded lifecycle capacity (tid={tid:?})");
            return false;
        },
    }
    if thread_creation_state(&pm) != before {
        error!("backpressured thread creation changed process-manager state");
        return false;
    }

    // Delivering the oldest record releases exactly one reservation, so creation resumes.
    let Some(oldest) = produced[0] else {
        error!("oldest thread termination record was not tracked");
        return false;
    };
    if !receive_expected_lifecycle(
        &mut pm.delivery,
        MessageType::ThreadTerminationEvent,
        &oldest.to_ne_bytes(),
    ) {
        return false;
    }
    let resumed_tid: ThreadIdentifier = match create_test_thread(&mut pm) {
        Ok(tid) => tid,
        Err(error) => {
            error!("thread creation did not resume after a delivery (error={error:?})");
            return false;
        },
    };
    let resumed_status: ExitStatus = ExitStatus::from(0x0305_5001_u32);
    if !exit_and_reap_thread(&mut pm, resumed_tid, resumed_status) {
        return false;
    }
    produced[count] = Some(ThreadTerminationInfo::new(pid, resumed_tid, resumed_status));
    count += 1;

    for info in produced[1..count].iter().flatten() {
        if !receive_expected_lifecycle(
            &mut pm.delivery,
            MessageType::ThreadTerminationEvent,
            &info.to_ne_bytes(),
        ) {
            error!("thread termination record was lost or reordered (tid={:?})", info.tid);
            return false;
        }
    }
    if pm.delivery.has_lifecycle() || pm.delivery.capacity_in_use() != Some(0) {
        error!("draining the stalled consumer left lifecycle state behind");
        return false;
    }

    true
}

///
/// # Description
///
/// Verifies that the kernel keeps the lifecycle records for procd once it spawned procd, and that
/// otherwise it releases the records queued for the boot image and refuses a lifecycle owner, even
/// if it spawned other daemons.
///
/// # Returns
///
/// `true` if the lifecycle owner is settled from the daemons that the kernel spawned, otherwise
/// `false`.
///
fn test_lifecycle_owner_is_settled_by_procd_spawn() -> bool {
    let daemons: [(&'static str, ProcessIdentifier, bool); 2] = [
        (::config::daemons::PROCD_NAME, ProcessIdentifier::PROCD, false),
        (::config::daemons::VFSD_NAME, ProcessIdentifier::VFSD, true),
    ];
    for (daemon_name, daemon_pid, ownerless) in daemons {
        let Some(mut pm) = new_user_process_manager() else {
            return false;
        };
        pm.daemon_pids.push((daemon_name, daemon_pid));
        if let Err(error) = pm.queue_test_process_creation(creation_info()) {
            error!("failed to queue a boot creation record (error={error:?})");
            return false;
        }
        pm.settle_lifecycle_owner();
        let queued: usize = if ownerless { 0 } else { 1 };
        if pm.lifecycle_is_ownerless() != ownerless
            || pm.has_pending_lifecycle() == ownerless
            || pm.delivery.capacity_in_use() != Some(queued)
        {
            error!("lifecycle owner was settled incorrectly (daemon={daemon_name})");
            return false;
        }
    }

    true
}

///
/// # Description
///
/// Verifies that thread creation is not backpressured by lifecycle records once the kernel settled
/// that procd was not spawned: twice as many threads as the system may run at once are created and
/// reaped, one after another, and no record is retained.
///
/// # Returns
///
/// `true` if every thread creation succeeds and no lifecycle state is retained, otherwise `false`.
///
fn test_thread_creation_without_procd_is_not_backpressured() -> bool {
    let Some(mut pm) = new_user_process_manager() else {
        return false;
    };
    pm.settle_lifecycle_owner();

    for cycle in 0..2 * ::config::kernel::MAX_THREADS {
        let tid: ThreadIdentifier = match create_test_thread(&mut pm) {
            Ok(tid) => tid,
            Err(error) => {
                error!("thread creation failed without procd (cycle={cycle}, error={error:?})");
                return false;
            },
        };
        if !exit_and_reap_thread(&mut pm, tid, ExitStatus::ok()) {
            return false;
        }
    }
    if pm.delivery.has_lifecycle() || pm.delivery.capacity_in_use() != Some(0) {
        error!("thread lifecycle state was retained without procd");
        return false;
    }

    true
}

///
/// # Description
///
/// Verifies creation, exact thread termination, and process termination production order.
///
/// # Returns
///
/// `true` if lifecycle records carry exact metadata, preserve ordering, and release all capacity,
/// otherwise `false`.
///
fn test_zombie_transitions_produce_ordered_lifecycle_records() -> bool {
    let Some(mut broker) = new_broker() else {
        return false;
    };
    let pid: ProcessIdentifier = test_pid();
    let parent: ProcessIdentifier = ProcessIdentifier::from(99);
    let tid: ThreadIdentifier = test_tid();
    let ready_tid: ThreadIdentifier = ThreadIdentifier::from(1001);
    let status: ExitStatus = ExitStatus::from(0x1020_3040_u32);
    let creation: ProcessCreationInfo = ProcessCreationInfo::new(pid, parent, ProcessRole::User);

    let process_reservation: LifecycleCreationReservation = match broker.try_reserve_creation() {
        Ok(reservation) => reservation,
        Err(error) => {
            error!("failed to reserve process lifecycle capacity (error={error:?})");
            return false;
        },
    };
    let thread_reservation: ThreadLifecycleReservation = match broker.try_reserve_thread_creation()
    {
        Ok(reservation) => reservation,
        Err(error) => {
            broker.cancel_creation(process_reservation);
            error!("failed to reserve thread lifecycle capacity (error={error:?})");
            return false;
        },
    };
    let ready_thread_reservation: ThreadLifecycleReservation =
        match broker.try_reserve_thread_creation() {
            Ok(reservation) => reservation,
            Err(error) => {
                broker.cancel_thread_creation(thread_reservation);
                broker.cancel_creation(process_reservation);
                error!("failed to reserve ready-thread lifecycle capacity (error={error:?})");
                return false;
            },
        };
    let process_credit: LifecycleTerminationCredit =
        broker.commit_creation(process_reservation, creation);
    let thread_credit: ThreadLifecycleTerminationCredit =
        broker.commit_thread_creation(thread_reservation);
    let ready_thread_credit: ThreadLifecycleTerminationCredit =
        broker.commit_thread_creation(ready_thread_reservation);

    // SAFETY: process-manager tests run on one core with interrupts disabled and hold no other
    // reference to either global manager.
    let pm: &ProcessManager = unsafe { ProcessManager::get() };
    let mm: &VirtMemoryManager = unsafe { VirtMemoryManager::get() };
    let vmem: Vmem = match mm.new_vmem(pm.current_vmem()) {
        Ok(vmem) => vmem,
        Err(error) => {
            error!("failed to create lifecycle transition vmem (error={error:?})");
            return false;
        },
    };
    let thread: ReadyThread = ReadyThread::new(
        tid,
        Some(thread_credit),
        None,
        None,
        None,
        ContextInformation::default(),
        // SAFETY: calls to FpuState::new are synchronized by the single-threaded test runner.
        unsafe { FpuState::new() },
    );
    let mut process: RunnableProcess = RunnableProcess::new_uncommitted(pid, parent, thread, vmem);
    process.install_termination_credit(process_credit);
    let (mut running, reason, _ctx, _user_tda) = process.run();
    if reason.is_some() {
        error!("new lifecycle transition fixture was unexpectedly interrupted");
        return false;
    }
    running.add_thread(ReadyThread::new(
        ready_tid,
        Some(ready_thread_credit),
        None,
        None,
        None,
        ContextInformation::default(),
        // SAFETY: calls to FpuState::new are synchronized by the single-threaded test runner.
        unsafe { FpuState::new() },
    ));

    let (transition, _ctx) = match running.exit(status, &mut |pending| {
        ProcessManager::commit_thread_termination(&mut broker, pending);
    }) {
        Err(transition) => transition,
        Ok(_) => {
            error!("process with a ready sibling did not transition to zombie state");
            return false;
        },
    };
    let (zombie, pending): (ZombieProcess, PendingProcessTermination) = transition.into_parts();
    let (actual_pid, actual_parent, actual_status, process_credit) = pending.into_parts();
    if actual_pid != pid || actual_parent != parent || actual_status != status {
        error!("zombie process transition changed authoritative termination metadata");
        return false;
    }
    let process_termination: ProcessTerminationInfo =
        ProcessTerminationInfo::new(pid, status, parent, ProcessRole::User);
    broker.commit_termination(process_credit, process_termination);

    let thread_termination: ThreadTerminationInfo = ThreadTerminationInfo::new(pid, tid, status);
    let ready_thread_termination: ThreadTerminationInfo =
        ThreadTerminationInfo::new(pid, ready_tid, ::sys::error::ErrorCode::Interrupted.into());
    if !receive_expected_lifecycle(
        &mut broker,
        MessageType::ProcessCreationEvent,
        &creation.to_ne_bytes(),
    ) || !receive_expected_lifecycle(
        &mut broker,
        MessageType::ThreadTerminationEvent,
        &thread_termination.to_ne_bytes(),
    ) || !receive_expected_lifecycle(
        &mut broker,
        MessageType::ThreadTerminationEvent,
        &ready_thread_termination.to_ne_bytes(),
    ) || !receive_expected_lifecycle(
        &mut broker,
        MessageType::ProcessTerminationEvent,
        &process_termination.to_ne_bytes(),
    ) {
        return false;
    }

    let (zombie_threads, _state, buried_status) = zombie.bury();
    let (mut remaining, first) = zombie_threads.pop_front();
    let _ = first.harvest();
    while let Some(thread) = remaining.pop_front() {
        let _ = thread.harvest();
    }
    if buried_status != status || broker.has_lifecycle() || broker.capacity_in_use() != Some(0) {
        error!("zombie reclamation produced a duplicate or retained lifecycle capacity");
        return false;
    }

    true
}

///
/// # Description
///
/// Verifies `execv()` retirement emits one zero-status thread record and keeps the process live.
///
/// # Returns
///
/// `true` if image replacement emits only the outgoing thread record and preserves the process,
/// otherwise `false`.
///
fn test_exec_replacement_produces_thread_termination_only() -> bool {
    let Some(mut broker) = new_broker() else {
        return false;
    };
    let reservation: ThreadLifecycleReservation = match broker.try_reserve_thread_creation() {
        Ok(reservation) => reservation,
        Err(error) => {
            error!("failed to reserve exec retirement capacity (error={error:?})");
            return false;
        },
    };
    let old_credit: ThreadLifecycleTerminationCredit = broker.commit_thread_creation(reservation);
    let pid: ProcessIdentifier = test_pid();
    let old_tid: ThreadIdentifier = test_tid();
    let new_tid: ThreadIdentifier = ThreadIdentifier::from(1001);

    // SAFETY: process-manager tests run on one core with interrupts disabled and hold no other
    // reference to either global manager.
    let pm: &ProcessManager = unsafe { ProcessManager::get() };
    let mm: &VirtMemoryManager = unsafe { VirtMemoryManager::get() };
    let old_vmem: Vmem = match mm.new_vmem(pm.current_vmem()) {
        Ok(vmem) => vmem,
        Err(error) => {
            error!("failed to create outgoing exec vmem (error={error:?})");
            return false;
        },
    };
    let new_vmem: Vmem = match mm.new_vmem(pm.current_vmem()) {
        Ok(vmem) => vmem,
        Err(error) => {
            error!("failed to create replacement exec vmem (error={error:?})");
            return false;
        },
    };
    let old_thread: ReadyThread = ReadyThread::new(
        old_tid,
        Some(old_credit),
        None,
        None,
        None,
        ContextInformation::default(),
        // SAFETY: calls to FpuState::new are synchronized by the single-threaded test runner.
        unsafe { FpuState::new() },
    );
    let mut process: RunnableProcess =
        RunnableProcess::new_uncommitted(pid, ProcessIdentifier::from(99), old_thread, old_vmem);
    process.install_termination_credit(new_test_process_termination_credit());
    let (mut running, reason, _ctx, _user_tda) = process.run();
    if reason.is_some() {
        error!("outgoing exec fixture was unexpectedly interrupted");
        return false;
    }
    let new_thread: ReadyThread = ReadyThread::new(
        new_tid,
        Some(new_test_thread_termination_credit()),
        None,
        None,
        None,
        ContextInformation::default(),
        // SAFETY: calls to FpuState::new are synchronized by the single-threaded test runner.
        unsafe { FpuState::new() },
    );
    let (old_vmem, old_zombie, pending, _from_ctx, _to_ctx, _user_tda) =
        running.replace_image(new_vmem, new_thread);
    let (info, credit) = pending.into_parts();
    let expected: ThreadTerminationInfo =
        ThreadTerminationInfo::new(pid, old_tid, ExitStatus::ok());
    if info != expected || old_zombie.status() != ExitStatus::ok() || running.get_tid() != new_tid {
        error!("exec replacement changed retirement metadata or replacement identity");
        return false;
    }
    broker.commit_thread_termination(credit, info);
    if !receive_expected_lifecycle(
        &mut broker,
        MessageType::ThreadTerminationEvent,
        &expected.to_ne_bytes(),
    ) || broker.has_lifecycle()
        || broker.capacity_in_use() != Some(0)
    {
        error!("exec replacement produced extra lifecycle state");
        return false;
    }
    let _ = old_zombie.harvest();
    drop(old_vmem);
    true
}

///
/// # Description
///
/// Builds a single-threaded running process, lets `seed` prepare its outgoing image, replaces that
/// image as `execv()` does, and lets `check` inspect the resulting process.
///
/// # Parameters
///
/// - `seed`: Prepares the outgoing image (for example, its signal state) before the replacement.
/// - `check`: Inspects the process after the replacement.
///
/// # Returns
///
/// `true` if the fixture was built and `check` passes, otherwise `false`.
///
fn check_exec_replacement(
    seed: impl FnOnce(&mut RunningProcess),
    check: impl FnOnce(&mut RunningProcess) -> bool,
) -> bool {
    // SAFETY: process-manager tests run on one core with interrupts disabled and hold no other
    // reference to either global manager.
    let pm: &ProcessManager = unsafe { ProcessManager::get() };
    let mm: &VirtMemoryManager = unsafe { VirtMemoryManager::get() };
    let old_vmem: Vmem = match mm.new_vmem(pm.current_vmem()) {
        Ok(vmem) => vmem,
        Err(error) => {
            error!("failed to create outgoing exec vmem (error={error:?})");
            return false;
        },
    };
    let new_vmem: Vmem = match mm.new_vmem(pm.current_vmem()) {
        Ok(vmem) => vmem,
        Err(error) => {
            error!("failed to create replacement exec vmem (error={error:?})");
            return false;
        },
    };
    let old_thread: ReadyThread = ReadyThread::new(
        test_tid(),
        Some(new_test_thread_termination_credit()),
        None,
        None,
        None,
        ContextInformation::default(),
        // SAFETY: calls to FpuState::new are synchronized by the single-threaded test runner.
        unsafe { FpuState::new() },
    );
    let mut process: RunnableProcess = RunnableProcess::new_uncommitted(
        test_pid(),
        ProcessIdentifier::from(99),
        old_thread,
        old_vmem,
    );
    process.install_termination_credit(new_test_process_termination_credit());
    let (mut running, reason, _ctx, _user_tda) = process.run();
    if reason.is_some() {
        error!("outgoing exec fixture was unexpectedly interrupted");
        return false;
    }
    seed(&mut running);

    let new_thread: ReadyThread = ReadyThread::new(
        ThreadIdentifier::from(1001),
        Some(new_test_thread_termination_credit()),
        None,
        None,
        None,
        ContextInformation::default(),
        // SAFETY: calls to FpuState::new are synchronized by the single-threaded test runner.
        unsafe { FpuState::new() },
    );
    let (old_vmem, old_zombie, pending, _from_ctx, _to_ctx, _user_tda) =
        running.replace_image(new_vmem, new_thread);
    let passed: bool = check(&mut running);

    let _ = pending.into_parts();
    let _ = old_zombie.harvest();
    drop(old_vmem);
    passed
}

///
/// # Description
///
/// Verifies that `execv()` hands the blocked-signal mask of the calling thread to the initial
/// thread of the new image.
///
/// # Returns
///
/// `true` if the new image's initial thread inherits the outgoing thread's mask, otherwise `false`.
///
fn test_exec_replacement_inherits_signal_mask() -> bool {
    let mask: SigSet = signal_bit(SIGUSR1) | signal_bit(SIGTERM);
    check_exec_replacement(
        |running| running.running_mut().thread_state_mut().set_blocked(mask),
        |running| {
            let blocked: SigSet = running.running_mut().thread_state().blocked();
            if blocked != mask {
                error!(
                    "new image did not inherit the signal mask (blocked={blocked:#x}, \
                     expected={mask:#x})"
                );
                return false;
            }
            true
        },
    )
}

///
/// # Description
///
/// Returns a caught disposition whose handler lives in the outgoing image.
///
fn caught_disposition() -> SignalDisposition {
    SignalDisposition::Handler(Box::new(SignalHandler {
        entry: VirtualAddress::new(0x1000),
        mask: 0,
        flags: 0,
        sigaction: 0,
    }))
}

#[derive(Clone, Copy, Debug)]
enum SleeperLocation {
    Running,
    Ready,
    Suspended,
    Interrupted,
}

/// Parks the main thread alongside a sibling in each process state that can contain sleepers.
fn sleeping_sibling_manager(
    location: SleeperLocation,
    blocked: SigSet,
    sibling_blocked: SigSet,
) -> Option<(ProcessManager, ProcessIdentifier, ThreadIdentifier)> {
    let mut manager: ProcessManager = new_user_process_manager()?;
    let pid: ProcessIdentifier = manager.get_pid();
    let tid: ThreadIdentifier = manager.get_tid();
    manager
        .get_running_mut()
        .running_mut()
        .thread_state_mut()
        .set_blocked(blocked);
    manager
        .get_running_mut()
        .add_thread(signal_thread(test_tid(), sibling_blocked, 0));
    manager
        .get_running_mut()
        .state_mut()
        .signals_mut()
        .set_disposition(SIGUSR1, caught_disposition());
    let runnable: RunnableProcess = match manager.take_running().sleep(None) {
        Ok((process, _)) => process,
        Err(_) => {
            error!("fixture lost its ready sibling");
            return None;
        },
    };
    // SAFETY: the in-kernel test runner serializes access to both global managers.
    let vmem: Vmem = match unsafe { VirtMemoryManager::get() }
        .new_vmem(unsafe { ProcessManager::get() }.current_vmem())
    {
        Ok(vmem) => vmem,
        Err(error) => {
            error!("failed to allocate notifier address space (error={error:?})");
            return None;
        },
    };
    manager.running = Some(
        RunnableProcess::new_uncommitted(
            ProcessIdentifier::from(2),
            ProcessIdentifier::KERNEL,
            signal_thread(ThreadIdentifier::from(2000), 0, 0),
            vmem,
        )
        .run()
        .0,
    );
    match location {
        SleeperLocation::Running => manager.running = Some(runnable.run().0),
        SleeperLocation::Ready => manager.ready.push_back(runnable),
        SleeperLocation::Suspended | SleeperLocation::Interrupted => {
            let sleeping: SleepingProcess = match runnable.run().0.sleep(None) {
                Err((process, _)) => process,
                Ok(_) => {
                    error!("fixture did not fully suspend");
                    return None;
                },
            };
            if matches!(location, SleeperLocation::Suspended) {
                manager.suspended.push_back(sleeping);
            } else {
                match sleeping.interrupt_thread(test_tid(), InterruptReason::TimedOut) {
                    Ok(process) => manager.interrupted.push_back(process),
                    Err(_) => {
                        error!("failed to interrupt the fixture sibling");
                        return None;
                    },
                }
            }
        },
    }
    Some((manager, pid, tid))
}

/// Runs the fixture's woken thread and checks the reason observed by its blocking call.
fn check_sleeper_resumption(
    manager: &mut ProcessManager,
    pid: ProcessIdentifier,
    tid: ThreadIdentifier,
    expected: Option<InterruptReason>,
    interrupted_sibling: bool,
) -> bool {
    let mut process: RunnableProcess = if manager.get_pid() == pid {
        manager.take_running().schedule().0
    } else if let Some(index) = manager.ready.iter().position(|p| p.state().pid() == pid) {
        manager.ready.remove(index)
    } else if let Some(index) = manager
        .interrupted
        .iter()
        .position(|p| p.state().pid() == pid)
    {
        manager.interrupted.remove(index).resume()
    } else {
        error!("woken fixture is not schedulable");
        return false;
    };
    // Both threads must be schedulable without requiring either one to block again.
    for _ in 0..2 {
        let (running, reason, _, _) = process.run();
        if running.get_tid() == tid {
            if reason != expected {
                error!(
                    "sleeper resumed with wrong reason (reason={reason:?}, expected={expected:?})"
                );
                return false;
            }
            return true;
        }
        let sibling_reason: Option<InterruptReason> = if interrupted_sibling {
            Some(InterruptReason::TimedOut)
        } else {
            None
        };
        if reason != sibling_reason {
            error!("resuming the sleeper lost the sibling's interruption reason");
            return false;
        }
        process = running.schedule().0;
    }
    error!("notified recipient did not run");
    false
}

/// A one-shot notification must wake sleepers even when a sibling was already interrupted.
fn test_wakeup_searches_all_process_states() -> bool {
    for location in [
        SleeperLocation::Running,
        SleeperLocation::Ready,
        SleeperLocation::Suspended,
        SleeperLocation::Interrupted,
    ] {
        let Some((mut manager, pid, tid)) = sleeping_sibling_manager(location, 0, 0) else {
            return false;
        };
        if !manager.is_thread_sleeping(tid) || !manager.try_wakeup_thread(tid) {
            error!("one-shot wakeup missed a sleeping thread (location={location:?})");
            return false;
        }
        if manager.try_wakeup_thread(tid)
            || manager.try_wakeup_thread(ThreadIdentifier::from(9999))
            || !check_sleeper_resumption(
                &mut manager,
                pid,
                tid,
                None,
                matches!(location, SleeperLocation::Interrupted),
            )
        {
            error!("wakeup did not preserve stale-waiter semantics (location={location:?})");
            return false;
        }
    }
    true
}

/// A caught signal must reach the only unmasked recipient, regardless of its process's state.
fn test_caught_signal_finds_sleeping_recipient() -> bool {
    for location in [
        SleeperLocation::Ready,
        SleeperLocation::Running,
        SleeperLocation::Suspended,
        SleeperLocation::Interrupted,
    ] {
        let Some((mut manager, pid, tid)) =
            sleeping_sibling_manager(location, 0, signal_bit(SIGUSR1))
        else {
            return false;
        };
        if let Err(error) = manager.kill(pid, pid, SIGUSR1) {
            error!("failed to post caught signal (error={error:?})");
            return false;
        }
        if manager.is_thread_sleeping(tid) {
            error!("caught signal missed sleeping recipient (location={location:?})");
            return false;
        }
        if !check_sleeper_resumption(
            &mut manager,
            pid,
            tid,
            Some(InterruptReason::Signaled),
            matches!(location, SleeperLocation::Interrupted),
        ) {
            return false;
        }
    }
    true
}

/// Do not interrupt a masked sleeper or one whose runnable sibling can handle the signal.
fn test_caught_signal_preserves_ineligible_sleepers() -> bool {
    for location in [
        SleeperLocation::Running,
        SleeperLocation::Ready,
        SleeperLocation::Suspended,
        SleeperLocation::Interrupted,
    ] {
        for (blocked, sibling_blocked) in [(signal_bit(SIGUSR1), signal_bit(SIGUSR1)), (0, 0)] {
            let Some((mut manager, pid, tid)) =
                sleeping_sibling_manager(location, blocked, sibling_blocked)
            else {
                return false;
            };
            if let Err(error) = manager.kill(pid, pid, SIGUSR1) {
                error!("failed to post caught signal (error={error:?})");
                return false;
            }
            let should_sleep: bool =
                blocked != 0 || !matches!(location, SleeperLocation::Suspended);
            if manager.is_thread_sleeping(tid) != should_sleep {
                error!("caught signal ignored recipient eligibility (location={location:?})");
                return false;
            }
        }
    }
    true
}

/// Thread-directed pending state must not qualify another unmasked sibling.
fn test_caught_signal_respects_pending_thread_target() -> bool {
    for target_sleeper in [false, true] {
        let Some((mut manager, pid, tid)) = sleeping_sibling_manager(SleeperLocation::Ready, 0, 0)
        else {
            return false;
        };
        let target: ThreadIdentifier = if target_sleeper { tid } else { test_tid() };
        let mut thread = match manager.find_thread_mut(target) {
            Ok(thread) => thread,
            Err(_) => return false,
        };
        thread.thread_state_mut().post_pending(SIGUSR1);
        if let Err(error) = manager.sigaction(pid, SIGUSR1, Some(caught_disposition())) {
            error!("failed to reevaluate directed pending signal (error={error:?})");
            return false;
        }
        if manager.is_thread_sleeping(tid) == target_sleeper {
            error!("caught signal interrupted the wrong thread-directed recipient");
            return false;
        }
        if target_sleeper
            && !check_sleeper_resumption(
                &mut manager,
                pid,
                tid,
                Some(InterruptReason::Signaled),
                false,
            )
        {
            return false;
        }
    }
    true
}

/// Thread signals reject foreign targets and wake only the named, unmasked sleeper.
fn test_thread_kill_targets_live_sibling() -> bool {
    let Some((mut foreign, _, foreign_tid)) =
        sleeping_sibling_manager(SleeperLocation::Ready, 0, 0)
    else {
        return false;
    };
    for signum in [0, SIGUSR1] {
        if !matches!(foreign.kill_thread(foreign_tid, signum),
            Err(error) if error.code == ErrorCode::NoSuchProcess)
        {
            error!("thread signal accepted a target in another process");
            return false;
        }
    }
    for blocked in [0, signal_bit(SIGUSR1)] {
        let Some((mut manager, pid, tid)) =
            sleeping_sibling_manager(SleeperLocation::Running, blocked, 0)
        else {
            return false;
        };
        if !matches!(manager.kill_thread(tid, 0), Ok(KillOutcome::Done))
            || !manager.is_thread_sleeping(tid)
        {
            error!("null thread signal changed the target's scheduling state");
            return false;
        }
        if !matches!(manager.kill_thread(tid, SIGUSR1), Ok(KillOutcome::Done)) {
            error!("failed to post thread-directed signal");
            return false;
        }
        let Some(thread) = manager.get_running().find_thread(tid) else {
            return false;
        };
        if thread.thread_state().pending() != signal_bit(SIGUSR1)
            || manager.get_running().state().signals().pending() != 0
            || manager
                .get_running_mut()
                .running_mut()
                .thread_state()
                .pending()
                != 0
            || manager.is_thread_sleeping(tid) != (blocked != 0)
        {
            error!("thread signal ignored target ownership or its mask");
            return false;
        }
        if !matches!(manager.sigpending(pid, tid),
            Ok(pending) if pending == (signal_bit(SIGUSR1) & blocked))
        {
            error!("sigpending did not report the target's blocked thread-directed signal");
            return false;
        }
        if blocked == 0
            && !check_sleeper_resumption(
                &mut manager,
                pid,
                tid,
                Some(InterruptReason::Signaled),
                false,
            )
        {
            return false;
        }
    }
    true
}

/// A retained interrupted target must run even while its unmasked sibling stays runnable.
fn test_thread_kill_resumes_interrupted_target() -> bool {
    let Some((mut manager, _, _)) = sleeping_sibling_manager(SleeperLocation::Ready, 0, 0) else {
        return false;
    };
    let Some(process) = manager.ready.pop_front() else {
        return false;
    };
    let tid: ThreadIdentifier = ThreadIdentifier::from(1001);
    let mut running: RunningProcess = process.run().0;
    running.add_thread(signal_thread(tid, 0, 0));
    let now: SystemTime = crate::pm::clock::now();
    let runnable: RunnableProcess = match running.sleep(Some(now)) {
        Ok((process, _)) => process,
        Err(_) => return false,
    };
    let sleeping: SleepingProcess = match runnable.run().0.sleep(Some(now)) {
        Err((process, _)) => process,
        Ok(_) => return false,
    };
    let interrupted: InterruptedProcess = match sleeping.wakeup_alarm(now) {
        Ok(process) => process,
        Err(_) => return false,
    };
    manager.running = Some(interrupted.resume().run().0);
    if manager.get_tid() == tid {
        error!("fixture did not retain its target as interrupted");
        return false;
    }
    if !matches!(manager.kill_thread(tid, SIGUSR1), Ok(KillOutcome::Done)) {
        error!("failed to signal retained interrupted target");
        return false;
    }
    let mut process: RunnableProcess = manager.take_running().schedule().0;
    for _ in 0..2 {
        let (mut running, reason, _, _) = process.run();
        if running.get_tid() == tid {
            if reason != Some(InterruptReason::TimedOut)
                || running.running_mut().thread_state().pending() != signal_bit(SIGUSR1)
            {
                error!("resuming the target lost its signal or original interruption reason");
                return false;
            }
            return true;
        }
        process = running.schedule().0;
    }
    error!("thread-directed signal left its interrupted target unschedulable");
    false
}

/// Only the named thread's mask may defer a default action, which still affects the process.
fn test_thread_kill_default_actions() -> bool {
    for signum in [SIGTERM, SIGTSTP, SIGKILL, SIGSTOP] {
        let Some(mut manager) = new_user_process_manager() else {
            return false;
        };
        let tid: ThreadIdentifier = manager.get_tid();
        let bit: SigSet = signal_bit(signum);
        manager
            .get_running_mut()
            .running_mut()
            .thread_state_mut()
            .set_blocked(bit);
        manager
            .get_running_mut()
            .add_thread(signal_thread(test_tid(), 0, 0));
        let outcome: Result<KillOutcome, Error> = manager.kill_thread(tid, signum);
        if signum == SIGKILL {
            if !matches!(outcome, Ok(KillOutcome::TerminateSelf)) {
                error!("thread-directed SIGKILL did not terminate the process");
                return false;
            }
        } else if signum == SIGSTOP {
            if !matches!(outcome, Ok(KillOutcome::Done))
                || !manager.get_running().state().is_stopped()
            {
                error!("thread-directed SIGSTOP did not stop the process");
                return false;
            }
        } else {
            if !matches!(outcome, Ok(KillOutcome::Done))
                || manager.deliver_pending_default_signal().is_some()
                || manager.get_running().state().signals().pending() != 0
                || manager
                    .get_running_mut()
                    .running_mut()
                    .thread_state()
                    .pending()
                    != bit
            {
                error!("an unmasked sibling permitted a blocked thread-directed default");
                return false;
            }
            if manager.sigprocmask(tid, SIG_UNBLOCK, Some(bit)).is_err()
                || manager.deliver_pending_default_signal() != Some(default_action(signum))
            {
                error!("unblocking the target did not apply the process-wide default");
                return false;
            }
        }
    }
    true
}

/// An interrupted thread retained behind masked ready threads must not suppress a sleeper wakeup.
fn test_retained_interruption_does_not_hide_signal_recipient() -> bool {
    for location in [
        SleeperLocation::Ready,
        SleeperLocation::Running,
        SleeperLocation::Interrupted,
    ] {
        let Some((mut manager, pid, tid)) =
            sleeping_sibling_manager(SleeperLocation::Ready, 0, signal_bit(SIGUSR1))
        else {
            return false;
        };
        let Some(process) = manager.ready.pop_front() else {
            error!("missing runnable signal fixture");
            return false;
        };
        let mut running: RunningProcess = process.run().0;
        running.add_thread(signal_thread(ThreadIdentifier::from(1001), 0, 0));
        let now: SystemTime = crate::pm::clock::now();
        let process: RunnableProcess = match running.sleep(Some(now)) {
            Ok((process, _)) => process,
            Err(_) => {
                error!("signal fixture lost its third thread");
                return false;
            },
        };
        let sleeping: SleepingProcess = match process.run().0.sleep(Some(now)) {
            Err((process, _)) => process,
            Ok(_) => {
                error!("signal fixture did not fully suspend");
                return false;
            },
        };
        let interrupted: InterruptedProcess = match sleeping.wakeup_alarm(now) {
            Ok(process) => process,
            Err(_) => {
                error!("signal fixture did not interrupt timed-out siblings");
                return false;
            },
        };
        match location {
            SleeperLocation::Ready => manager.ready.push_back(interrupted.resume()),
            SleeperLocation::Running => manager.running = Some(interrupted.resume().run().0),
            SleeperLocation::Interrupted => manager.interrupted.push_back(interrupted),
            SleeperLocation::Suspended => unreachable!("fixture must retain interrupted siblings"),
        }
        if let Err(error) = manager.kill(pid, pid, SIGUSR1) {
            error!("failed to signal fixture with retained interruption (error={error:?})");
            return false;
        }
        if manager.is_thread_sleeping(tid) {
            error!(
                "unschedulable interrupted sibling hid signal recipient (location={location:?})"
            );
            return false;
        }
        if !check_sleeper_resumption(
            &mut manager,
            pid,
            tid,
            Some(InterruptReason::Signaled),
            !matches!(location, SleeperLocation::Running),
        ) {
            return false;
        }
    }
    true
}

/// Rendezvous cleanup must use the same complete lookup and retain its timeout reason.
fn test_rendezvous_interrupts_sleeping_sibling() -> bool {
    let Some((mut manager, pid, tid)) =
        sleeping_sibling_manager(SleeperLocation::Interrupted, 0, 0)
    else {
        return false;
    };
    if !manager.interrupt_rendezvous_thread(tid) || manager.interrupt_rendezvous_thread(tid) {
        error!("rendezvous interruption missed sleeper or accepted stale target");
        return false;
    }
    check_sleeper_resumption(&mut manager, pid, tid, Some(InterruptReason::TimedOut), true)
}

/// Verifies that blocked default terminate, core, and stop signals remain pending.
fn test_blocked_default_signals_stay_pending() -> bool {
    for signum in [SIGTERM, SIGQUIT, SIGTSTP] {
        let Some(mut manager) = new_user_process_manager() else {
            return false;
        };
        let pid: ProcessIdentifier = manager.get_pid();
        let tid: ThreadIdentifier = manager.get_tid();
        let bit: SigSet = signal_bit(signum);
        if let Err(error) = manager.sigprocmask(tid, SIG_BLOCK, Some(bit)) {
            error!("failed to block default signal (error={error:?})");
            return false;
        }
        let outcome: KillOutcome = match manager.kill(pid, pid, signum) {
            Ok(outcome) => outcome,
            Err(error) => {
                error!("failed to post blocked default signal (error={error:?})");
                return false;
            },
        };
        let pending: SigSet = manager.get_running().state().signals().pending();
        let stopped: bool = manager.get_running().state().is_stopped();
        if outcome != KillOutcome::Done || pending != bit || stopped {
            error!(
                "blocked default signal was not retained (signum={signum}, outcome={outcome:?}, \
                 pending={pending:#x}, stopped={stopped})"
            );
            return false;
        }
        if manager.deliver_pending_default_signal().is_some() {
            error!("a blocked default action was delivered (signum={signum})");
            return false;
        }
        if let Err(error) = manager.sigprocmask(tid, SIG_UNBLOCK, Some(bit)) {
            error!("failed to unblock default signal (error={error:?})");
            return false;
        }
        let action: Option<DefaultAction> = manager.deliver_pending_default_signal();
        if action != Some(default_action(signum))
            || manager.get_running().state().signals().pending() != 0
        {
            error!(
                "unblocking did not consume the default action (signum={signum}, \
                 action={action:?})"
            );
            return false;
        }
    }
    true
}

/// Verifies that ignored dispositions discard process- and thread-directed pending signals.
fn test_sigaction_discards_pending_ignored_signals() -> bool {
    for (signum, disposition) in [
        (SIGTERM, SignalDisposition::Ignore),
        (SIGCHLD, SignalDisposition::Default),
    ] {
        let Some(mut manager) = new_user_process_manager() else {
            return false;
        };
        let pid: ProcessIdentifier = manager.get_pid();
        let tid: ThreadIdentifier = manager.get_tid();
        let other_tid: ThreadIdentifier = test_tid();
        let queued: SigSet = signal_bit(signum) | signal_bit(SIGUSR2);
        manager
            .get_running_mut()
            .add_thread(signal_thread(other_tid, queued, queued));
        if let Err(error) =
            manager.sigprocmask(tid, SIG_BLOCK, Some(signal_bit(signum) | signal_bit(SIGUSR2)))
        {
            error!("failed to block caught signal (error={error:?})");
            return false;
        }
        if let Err(error) = manager.sigaction(pid, signum, Some(caught_disposition())) {
            error!("failed to install caught disposition (error={error:?})");
            return false;
        }
        if let Err(error) = manager.kill(pid, pid, signum) {
            error!("failed to queue caught signal (error={error:?})");
            return false;
        }
        manager
            .get_running_mut()
            .state_mut()
            .signals_mut()
            .post(SIGUSR2);
        {
            let state = manager.get_running_mut().running_mut().thread_state_mut();
            state.post_pending(signum);
            state.post_pending(SIGUSR2);
        }
        if let Err(error) = manager.sigaction(pid, signum, Some(disposition)) {
            error!("failed to change pending signal disposition (error={error:?})");
            return false;
        }
        let process_pending: SigSet = manager.get_running().state().signals().pending();
        let thread_pending: SigSet = manager
            .get_running_mut()
            .running_mut()
            .thread_state()
            .pending();
        let Some(other_thread) = manager.get_running().find_thread(other_tid) else {
            error!("ready signal-test thread disappeared");
            return false;
        };
        let other_pending: SigSet = other_thread.thread_state().pending();
        if process_pending != signal_bit(SIGUSR2)
            || thread_pending != signal_bit(SIGUSR2)
            || other_pending != signal_bit(SIGUSR2)
        {
            error!(
                "ignored pending signal survived sigaction (signum={signum}, \
                 process_pending={process_pending:#x}, thread_pending={thread_pending:#x})"
            );
            return false;
        }
    }
    true
}

/// Verifies that process-directed defaults use all live masks, but thread-directed defaults do not.
fn test_pending_default_signal_respects_target_masks() -> bool {
    for thread_directed in [false, true] {
        let Some(mut manager) = new_user_process_manager() else {
            return false;
        };
        let pid: ProcessIdentifier = manager.get_pid();
        let tid: ThreadIdentifier = manager.get_tid();
        let other_tid: ThreadIdentifier = test_tid();
        let bit: SigSet = signal_bit(SIGTERM);
        manager
            .get_running_mut()
            .add_thread(signal_thread(other_tid, bit, 0));
        if let Err(error) = manager.sigprocmask(tid, SIG_BLOCK, Some(bit)) {
            error!("failed to block target thread (error={error:?})");
            return false;
        }
        if thread_directed {
            manager
                .get_running_mut()
                .running_mut()
                .thread_state_mut()
                .post_pending(SIGTERM);
        } else if let Err(error) = manager.kill(pid, pid, SIGTERM) {
            error!("failed to queue process-directed signal (error={error:?})");
            return false;
        }
        if let Err(error) = manager.sigprocmask(other_tid, SIG_UNBLOCK, Some(bit)) {
            error!("failed to unblock second thread (error={error:?})");
            return false;
        }
        let action: Option<DefaultAction> = manager.deliver_pending_default_signal();
        if thread_directed {
            if action.is_some() {
                error!("another thread's mask permitted a thread-directed default");
                return false;
            }
            if let Err(error) = manager.sigprocmask(tid, SIG_UNBLOCK, Some(bit)) {
                error!("failed to unblock directed target (error={error:?})");
                return false;
            }
            if manager.deliver_pending_default_signal() != Some(default_action(SIGTERM)) {
                error!("unblocking the directed target did not deliver its default");
                return false;
            }
        } else if action != Some(default_action(SIGTERM)) {
            error!("an eligible second thread did not permit a process-directed default");
            return false;
        }
    }
    true
}

/// Verifies that blocked stop/continue generation cancels opposite pending signals on all threads.
fn test_blocked_job_control_discards_opposite_pending() -> bool {
    let Some(mut manager) = new_user_process_manager() else {
        return false;
    };
    let pid: ProcessIdentifier = manager.get_pid();
    let tid: ThreadIdentifier = manager.get_tid();
    if let Err(error) =
        manager.sigprocmask(tid, SIG_BLOCK, Some(signal_bit(SIGCONT) | signal_bit(SIGTSTP)))
    {
        error!("failed to block job-control signals (error={error:?})");
        return false;
    }
    manager
        .get_running_mut()
        .state_mut()
        .signals_mut()
        .post(SIGCONT);
    manager
        .get_running_mut()
        .running_mut()
        .thread_state_mut()
        .post_pending(SIGCONT);
    if let Err(error) = manager.kill(pid, pid, SIGTSTP) {
        error!("failed to post blocked stop (error={error:?})");
        return false;
    }
    if manager.get_running().state().signals().pending() != signal_bit(SIGTSTP)
        || manager
            .get_running_mut()
            .running_mut()
            .thread_state()
            .pending()
            != 0
    {
        error!("blocked stop generation did not discard pending continue instances");
        return false;
    }
    manager
        .get_running_mut()
        .running_mut()
        .thread_state_mut()
        .post_pending(SIGTSTP);
    if let Err(error) = manager.kill(pid, pid, SIGCONT) {
        error!("failed to post blocked continue (error={error:?})");
        return false;
    }
    // The blocked SIGCONT itself stays pending.
    if manager.get_running().state().signals().pending() != signal_bit(SIGCONT)
        || manager
            .get_running_mut()
            .running_mut()
            .thread_state()
            .pending()
            != 0
    {
        error!("blocked continue generation did not discard pending stop instances");
        return false;
    }
    true
}

/// Verifies that a pending `SIGCONT` with its default action, which continued the process when it
/// was generated, is discarded once deliverable as an ignored signal is, at a delivery checkpoint
/// and at the restoration of a wait mask: once a sibling unblocks it, the instance pending against
/// the process is discarded, while the one pending against a thread that still blocks it stays.
fn test_deliverable_continue_keeps_blocked_instance() -> bool {
    for restore in [false, true] {
        let Some(mut manager) = new_user_process_manager() else {
            return false;
        };
        let pid: ProcessIdentifier = manager.get_pid();
        let tid: ThreadIdentifier = manager.get_tid();
        let other_tid: ThreadIdentifier = test_tid();
        let bit: SigSet = signal_bit(SIGCONT);
        manager
            .get_running_mut()
            .add_thread(signal_thread(other_tid, bit, 0));
        if let Err(error) = manager.sigprocmask(tid, SIG_BLOCK, Some(bit)) {
            error!("failed to block the target thread (error={error:?})");
            return false;
        }
        if !matches!(manager.kill(pid, pid, SIGCONT), Ok(KillOutcome::Done)) {
            error!("failed to post a blocked continue (restore={restore})");
            return false;
        }
        manager
            .get_running_mut()
            .running_mut()
            .thread_state_mut()
            .post_pending(SIGCONT);
        if let Err(error) = manager.sigprocmask(other_tid, SIG_UNBLOCK, Some(bit)) {
            error!("failed to unblock the sibling (error={error:?})");
            return false;
        }
        let interrupted: bool = if restore {
            !matches!(manager.restore_wait_signal_mask(pid, tid, bit), Ok(false))
        } else {
            manager.deliver_pending_default_signal().is_some()
        };
        let thread_pending: SigSet = manager
            .get_running_mut()
            .running_mut()
            .thread_state()
            .pending();
        if interrupted
            || manager.get_running().state().signals().pending() != 0
            || thread_pending != bit
        {
            error!(
                "a deliverable continue was not discarded alone (restore={restore}, \
                 thread_pending={thread_pending:#x})"
            );
            return false;
        }
    }
    true
}

/// Verifies that an ignored `SIGALRM` stays pending once the alarm expires while every thread
/// blocks it, whether the alarm expires at a scheduling point or as `alarm()` replaces or cancels
/// it, and that it is discarded once a thread unblocks it.
fn test_blocked_ignored_alarm_stays_pending() -> bool {
    // `None` expires the alarm at a scheduling point. Otherwise, `alarm()` replaces the due alarm
    // with one of the given seconds, or cancels it for zero.
    for replacement in [None, Some(5), Some(0)] {
        let Some(mut manager) = new_user_process_manager() else {
            return false;
        };
        let pid: ProcessIdentifier = manager.get_pid();
        let tid: ThreadIdentifier = manager.get_tid();
        let bit: SigSet = signal_bit(SIGALRM);
        {
            let signals: &mut SignalControl = manager.get_running_mut().state_mut().signals_mut();
            signals.set_disposition(SIGALRM, SignalDisposition::Ignore);
            signals.timers_mut().set_alarm(Some(SystemTime::EPOCH));
        }
        if let Err(error) = manager.sigprocmask(tid, SIG_BLOCK, Some(bit)) {
            error!("failed to block the alarm (error={error:?})");
            return false;
        }
        match replacement {
            None => ProcessRefMut::Running(manager.get_running_mut())
                .expire_timers(crate::pm::clock::now()),
            Some(seconds) => {
                if let Err(error) = manager.alarm(pid, seconds) {
                    error!("failed to replace the alarm (seconds={seconds}, error={error:?})");
                    return false;
                }
            },
        }
        if !matches!(manager.sigpending(pid, tid), Ok(pending) if pending == bit) {
            error!("a blocked ignored alarm was not kept pending (replacement={replacement:?})");
            return false;
        }
        if let Err(error) = manager.sigprocmask(tid, SIG_UNBLOCK, Some(bit)) {
            error!("failed to unblock the alarm (error={error:?})");
            return false;
        }
        if manager.deliver_pending_default_signal().is_some()
            || manager.get_running().state().signals().pending() != 0
        {
            error!("an unblocked ignored alarm was not discarded (replacement={replacement:?})");
            return false;
        }
    }
    true
}

/// Creates an expired timer in `control` for each signal of `signals`, with a zero value.
fn arm_expired_timers(control: &mut SignalControl, signals: &[usize]) -> Option<()> {
    let now: TimerNow =
        TimerNow::new(crate::pm::clock::now(), crate::pm::clock::monotonic(), SystemTime::EPOCH);
    let past: TimerSpec = TimerSpec {
        interval: SystemTime::EPOCH,
        value: SystemTime::new(1, 0)?,
    };
    for &signum in signals {
        let event: TimerEvent = TimerEvent {
            notify: SIGEV_SIGNAL,
            signo: i32::try_from(signum).ok()?,
            value: 0,
        };
        let timers: &mut TimerTable = control.timers_mut();
        let id: u32 = timers.create(TimerClock::Realtime, Some(&event)).ok()?;
        timers.set(id, true, &past, &now).ok()?;
    }
    Some(())
}

/// Creates a local process manager whose running process is stopped, blocks `blocked`, has
/// `pending` pending, and has an expired timer for each signal of `signals`.
fn stopped_timer_process(
    blocked: SigSet,
    pending: usize,
    signals: &[usize],
) -> Option<ProcessManager> {
    let mut manager: ProcessManager = new_user_process_manager()?;
    let running: &mut RunningProcess = manager.get_running_mut();
    running
        .running_mut()
        .thread_state_mut()
        .set_blocked(blocked);
    running.state_mut().set_stopped(true);
    let control: &mut SignalControl = running.state_mut().signals_mut();
    control.post(pending);
    arm_expired_timers(control, signals)?;
    Some(manager)
}

/// Verifies that timer signals have the effects of `kill()` on job control, even when they are
/// blocked or ignored, in runnable and sleeping processes.
fn test_timer_signals_apply_job_control() -> bool {
    // SIGCONT continues a stopped process and discards its pending stop signals. As for `kill()`,
    // it is left pending, whatever its disposition, as every thread blocks it.
    for disposition in [
        caught_disposition(),
        SignalDisposition::Default,
        SignalDisposition::Ignore,
    ] {
        let expected: SigSet = signal_bit(SIGCONT);
        let Some(mut manager) = stopped_timer_process(signal_bit(SIGCONT), SIGTSTP, &[SIGCONT])
        else {
            return false;
        };
        let tid: ThreadIdentifier = manager.get_tid();
        let running: &mut RunningProcess = manager.get_running_mut();
        running
            .running_mut()
            .thread_state_mut()
            .post_pending(SIGTTIN);
        let signals: &mut SignalControl = running.state_mut().signals_mut();
        signals.set_disposition(SIGCONT, disposition);
        let mut process: RunnableProcess = manager.take_running().schedule().0;
        process.wakeup_expired_alarms(crate::pm::clock::now());
        let thread_pending: Option<SigSet> = process
            .find_thread(tid)
            .map(|thread| thread.thread_state().pending());
        if process.state().is_stopped()
            || process.state().signals().pending() != expected
            || thread_pending != Some(0)
        {
            error!("a SIGCONT timer did not continue its process (expected={expected:#x})");
            return false;
        }
    }

    // A blocked stop signal discards the pending SIGCONT, and SIGKILL wakes the stopped process.
    let Some(mut manager) =
        stopped_timer_process(signal_bit(SIGTSTP), SIGCONT, &[SIGTSTP, SIGKILL])
    else {
        return false;
    };
    let Err((sleeping, _)) = manager.take_running().sleep(None) else {
        error!("the process did not fall asleep");
        return false;
    };
    let expected: SigSet = signal_bit(SIGTSTP) | signal_bit(SIGKILL);
    match sleeping.wakeup_alarm(crate::pm::clock::now()) {
        Ok(process)
            if !process.state().is_stopped() && process.state().signals().pending() == expected =>
        {
            true
        },
        _ => {
            error!("stop and SIGKILL timers did not take effect on a stopped process");
            false
        },
    }
}

/// Verifies that a SIGCONT timer takes effect before a stop timer that expires along with it: it
/// discards the older instances of the stop signal, but not the notification of the stop timer,
/// which discards SIGCONT in turn.
fn test_timer_sigcont_precedes_stop_timers() -> bool {
    let Some(mut manager) =
        stopped_timer_process(signal_bit(SIGTSTP), SIGTSTP, &[SIGCONT, SIGTSTP])
    else {
        return false;
    };
    let tid: ThreadIdentifier = manager.get_tid();
    let running: &mut RunningProcess = manager.get_running_mut();
    running
        .running_mut()
        .thread_state_mut()
        .post_pending(SIGTSTP);
    for signum in [SIGCONT, SIGTSTP] {
        let signals: &mut SignalControl = running.state_mut().signals_mut();
        signals.set_disposition(signum, caught_disposition());
    }
    let mut process: RunnableProcess = manager.take_running().schedule().0;
    process.wakeup_expired_alarms(crate::pm::clock::now());
    let thread_pending: Option<SigSet> = process
        .find_thread(tid)
        .map(|thread| thread.thread_state().pending());
    let stopped: bool = process.state().is_stopped();
    let mut process: ProcessRefMut = ProcessRefMut::Runnable(&mut process);
    let signals: &mut SignalControl = process.state_mut().signals_mut();
    if stopped
        || thread_pending != Some(0)
        || signals.pending() != signal_bit(SIGTSTP)
        || signals.take_pending(SIGTSTP) != signal_info(SIGTSTP, SI_TIMER, 0)
        || signals.pending() != 0
    {
        error!("a SIGCONT timer did not discard only the older instances of a stop signal");
        return false;
    }
    true
}

/// Verifies that, as for `kill()`, timer signals whose default actions are job-control actions are
/// not left pending and do not interrupt a sleeping thread: SIGCONT only continues the process,
/// and a stop signal that a thread does not block stops it.
fn test_default_job_control_timers_keep_sleepers() -> bool {
    for signum in [SIGCONT, SIGTSTP] {
        let Some(mut manager) = stopped_timer_process(0, 0, &[signum]) else {
            return false;
        };
        let stopped: bool = signum == SIGTSTP;
        manager.get_running_mut().state_mut().set_stopped(!stopped);
        let Err((sleeping, _)) = manager.take_running().sleep(None) else {
            error!("the process did not fall asleep");
            return false;
        };
        match sleeping.wakeup_alarm(crate::pm::clock::now()) {
            Err(process)
                if process.state().is_stopped() == stopped
                    && process.state().signals().pending() == 0 => {},
            _ => {
                error!(
                    "a default job-control timer signal interrupted a sleeper (signum={signum})"
                );
                return false;
            },
        }
    }
    true
}

/// What posts a stop signal to a process.
#[derive(Clone, Copy, Debug)]
enum StopSource {
    /// `kill()`, which posts `SIGSTOP`.
    Kill,
    /// `sigqueue()`, which posts `SIGTSTP` as the process-manager daemon does to relay a `kill()`.
    Sigqueue,
    /// An expired timer of the process, which posts `SIGTSTP` at the next scheduling point.
    Timer,
}

/// Has `source` post a stop signal to `target`, on behalf of the running process.
fn post_stop(manager: &mut ProcessManager, target: ProcessIdentifier, source: StopSource) -> bool {
    let sender: ProcessIdentifier = manager.get_pid();
    let posted: Result<KillOutcome, Error> = match source {
        StopSource::Kill => manager.kill(sender, target, SIGSTOP),
        StopSource::Sigqueue => {
            let request: SigQueueRequest = SigQueueRequest {
                signo: SIGTSTP as u32,
                ..sigqueue_request(target, sender, SI_USER, 0)
            };
            manager.sigqueue(sender, &request)
        },
        StopSource::Timer => {
            return manager.find_process_mut(target).is_ok_and(|mut process| {
                arm_expired_timers(process.state_mut().signals_mut(), &[SIGTSTP]).is_some()
            });
        },
    };
    matches!(posted, Ok(KillOutcome::Done))
}

///
/// # Description
///
/// Creates a local process manager with a process that is terminating, and whose blocked threads
/// have yet to run to finish its exit. It is the process of [`sleeping_sibling_manager`]: one of
/// its threads exits it if it runs, or else another process terminates it with `SIGTERM`. Until
/// then, stop signals stop it, and `SIGCONT` continues it.
///
/// # Parameters
///
/// - `location`: State of the process when its termination starts.
///
/// # Returns
///
/// The process manager, whose running process may signal the others, and the identifier of the
/// terminating process, or [`None`] if the fixture could not be prepared.
///
fn terminating_process(location: SleeperLocation) -> Option<(ProcessManager, ProcessIdentifier)> {
    // A process that runs starts as a ready one, so that another one is ready once it exits.
    let exits: bool = matches!(location, SleeperLocation::Running);
    let location: SleeperLocation = if exits {
        SleeperLocation::Ready
    } else {
        location
    };
    let (mut manager, pid, _) = sleeping_sibling_manager(location, 0, 0)?;
    let sender: ProcessIdentifier = manager.get_pid();
    manager
        .get_running_mut()
        .state_mut()
        .set_capability(Capability::ProcessManagement);
    if exits {
        manager.schedule();
        if manager.get_pid() != pid {
            error!("the scheduler did not run the process that exits");
            return None;
        }
        manager.do_exit(ExitStatus::ok());
        return Some((manager, pid));
    }
    for (signum, stopped) in [
        (SIGSTOP, true),
        (SIGCONT, false),
        (SIGSTOP, true),
        (SIGTERM, false),
    ] {
        let posted: Result<KillOutcome, Error> = manager.kill(sender, pid, signum);
        let is_stopped: bool = manager.find_process(pid).ok()?.state().is_stopped();
        if !matches!(posted, Ok(KillOutcome::Done)) || is_stopped != stopped {
            error!("a signal did not stop or continue a process (signum={signum})");
            return None;
        }
    }
    Some((manager, pid))
}

/// Starts the termination of a process (see [`terminating_process`]), and runs the scheduler until
/// the process finishes its exit, with `source` posting it a stop signal before each scheduling
/// decision.
fn finishes_exit(location: SleeperLocation, source: StopSource) -> bool {
    let Some((mut manager, pid)) = terminating_process(location) else {
        return false;
    };
    // At most two threads are left to run, and the sender may run again before each of them.
    for _ in 0..8 {
        if !post_stop(&mut manager, pid, source) {
            error!("failed to post a stop signal ({location:?}, {source:?})");
            return false;
        }
        manager.schedule();
        if manager.get_pid() != pid {
            continue;
        }
        // A killed thread exits its process once it runs, as the kernel-call dispatcher does.
        if manager.interrupt_reason() != Some(InterruptReason::Killed) {
            error!("a thread of a terminating process was not killed ({location:?}, {source:?})");
            return false;
        }
        manager.do_exit(ErrorCode::Interrupted.into());
        if manager
            .zombies
            .iter()
            .any(|zombie| zombie.state().pid() == pid)
        {
            return true;
        }
    }
    error!("a stop signal kept a terminating process alive ({location:?}, {source:?})");
    false
}

/// Verifies that stop signals do not keep a terminating process from finishing its exit, whether a
/// fatal signal terminated it in any state or one of its threads exited it, and whatever posts the
/// stop signals.
fn test_terminating_process_does_not_stop() -> bool {
    // The scheduler replaces the exception-entry guard of the boot stack, on which the tests run.
    #[cfg(feature = "exception-stack-guard")]
    let boot_stack_guard: u32 =
        crate::mm::kstack::EXCP_STACK_GUARD.load(::core::sync::atomic::Ordering::Acquire);
    let mut passed: bool = true;
    for location in [
        SleeperLocation::Running,
        SleeperLocation::Ready,
        SleeperLocation::Suspended,
        SleeperLocation::Interrupted,
    ] {
        for source in [StopSource::Kill, StopSource::Sigqueue, StopSource::Timer] {
            passed &= finishes_exit(location, source);
        }
    }
    #[cfg(feature = "exception-stack-guard")]
    crate::mm::kstack::set_active_guard(boot_stack_guard);
    passed
}

/// Verifies that stop signals, whether a timer or the host posts them, do not stop a process that a
/// pending `SIGKILL` of a timer terminates once the process runs.
fn test_pending_sigkill_prevents_stop() -> bool {
    let Some((mut manager, pid, _)) = sleeping_sibling_manager(SleeperLocation::Suspended, 0, 0)
    else {
        return false;
    };
    manager.initial_process = Some(pid);
    let armed: Option<()> = manager.find_process_mut(pid).ok().and_then(|mut process| {
        arm_expired_timers(process.state_mut().signals_mut(), &[SIGKILL, SIGTSTP])
    });
    manager.check_alarm();
    let posted: Result<(), Error> = manager.signal_initial_process(SIGSTOP);
    let Ok(process) = manager.find_process(pid) else {
        return false;
    };
    let pending: SigSet = process.state().signals().pending();
    let stopped: bool = process.state().is_stopped();
    if armed.is_none() || posted.is_err() || pending != signal_bit(SIGKILL) || stopped {
        error!(
            "a stop signal stopped a process that SIGKILL terminates (posted={posted:?}, \
             pending={pending:#x}, stopped={stopped})"
        );
        return false;
    }
    true
}

/// Verifies that a retained interrupted thread, which cannot run before the ready threads block,
/// does not keep a timer signal from waking an eligible sleeper.
fn test_retained_interruption_does_not_hide_timer_recipient() -> bool {
    let Some((mut manager, _, tid)) =
        sleeping_sibling_manager(SleeperLocation::Ready, 0, signal_bit(SIGUSR1))
    else {
        return false;
    };
    let now: SystemTime = crate::pm::clock::now();
    let Some(mut running) = manager.ready.pop_front().map(|process| process.run().0) else {
        return false;
    };
    running.add_thread(signal_thread(ThreadIdentifier::from(1001), 0, 0));
    let Ok((process, _)) = running.sleep(Some(now)) else {
        return false;
    };
    let Err((sleeping, _)) = process.run().0.sleep(Some(now)) else {
        return false;
    };
    let Ok(interrupted) = sleeping.wakeup_alarm(now) else {
        return false;
    };
    let mut process: RunnableProcess = interrupted.resume();
    if arm_expired_timers(
        ProcessRefMut::Runnable(&mut process)
            .state_mut()
            .signals_mut(),
        &[SIGUSR1],
    )
    .is_none()
    {
        return false;
    }
    process.wakeup_expired_alarms(now);
    for _ in 0..2 {
        let (running, reason, _, _) = process.run();
        if running.get_tid() == tid && reason == Some(InterruptReason::Signaled) {
            return true;
        }
        process = running.schedule().0;
    }
    error!("a retained interrupted thread hid the recipient of a timer signal");
    false
}

/// Verifies that operations on timers neither see nor leave due timers: the timers expire before
/// and after the operation, and each expiration takes its effects on job control in turn.
fn test_with_timers_expires_timers() -> bool {
    // A SIGTSTP timer expires before the operation, which makes a SIGCONT timer due: the SIGCONT
    // expires after the SIGTSTP, so it discards the SIGTSTP and continues the stopped process.
    let blocked: SigSet = signal_bit(SIGCONT) | signal_bit(SIGTSTP);
    let Some(mut manager) = stopped_timer_process(blocked, 0, &[SIGTSTP]) else {
        return false;
    };
    let pid: ProcessIdentifier = manager.get_pid();
    for signum in [SIGCONT, SIGTSTP] {
        let signals: &mut SignalControl = manager.get_running_mut().state_mut().signals_mut();
        signals.set_disposition(signum, caught_disposition());
    }
    let mut seen: SigSet = 0;
    let result: Result<(), Error> = manager.with_timers(pid, |signals, _| {
        seen = signals.pending();
        arm_expired_timers(signals, &[SIGCONT])
            .ok_or_else(|| Error::new(ErrorCode::TryAgain, "failed to arm a timer"))
    });
    let running: &mut RunningProcess = manager.get_running_mut();
    if result.is_err()
        || seen != signal_bit(SIGTSTP)
        || running.state().signals().pending() != signal_bit(SIGCONT)
        || running.state().is_stopped()
    {
        error!("operations on timers did not expire them in turn (seen={seen:#x})");
        return false;
    }
    true
}

/// Verifies that an expired timer that notifies a thread, or the end of the wait, wakes the thread
/// that waits for the notifications of these timers, with no interruption, whether its process is
/// runnable or suspended.
fn test_thread_timer_wakes_waiter() -> bool {
    let event: TimerEvent = TimerEvent {
        notify: SIGEV_THREAD,
        signo: 0,
        value: 0,
    };
    let Some(past) = SystemTime::new(1, 0) else {
        return false;
    };
    let setting: TimerSpec = TimerSpec {
        interval: SystemTime::EPOCH,
        value: past,
    };
    for location in [SleeperLocation::Ready, SleeperLocation::Suspended] {
        for end in [false, true] {
            let Some((mut manager, pid, tid)) = sleeping_sibling_manager(location, 0, 0) else {
                return false;
            };
            let waiting: Result<WaitStep, Error> = manager.with_timers(pid, |signals, now| {
                let timers: &mut TimerTable = signals.timers_mut();
                let step: WaitStep = timers.wait_for_notification(tid)?;
                if !end {
                    let id: u32 = timers.create(TimerClock::Realtime, Some(&event))?;
                    timers.set(id, true, &setting, now)?;
                }
                Ok(step)
            });
            if waiting.ok() != Some(WaitStep::Sleep) {
                error!("the thread did not wait for timer notifications");
                return false;
            }
            if end {
                if let Err(error) = manager.end_timer_wait(pid) {
                    error!("failed to end the wait (error={error:?})");
                    return false;
                }
            } else {
                manager.check_alarm();
            }
            if !check_sleeper_resumption(&mut manager, pid, tid, None, false) {
                error!(
                    "the waiter for timer notifications was not woken ({location:?}, end={end})"
                );
                return false;
            }
        }
    }
    true
}

/// Returns the information that `sigtimedwait()` reports for a signal without sender.
fn signal_info(signum: usize, code: i32, value: u64) -> SigInfo {
    SigInfo {
        signo: signum as u32,
        code,
        value,
        ..SigInfo::default()
    }
}

/// Verifies that a thread takes the lowest-numbered pending signal of a set, whatever its action,
/// the instance pending against the thread before the one pending against its process, and neither
/// a signal outside the set nor one that cannot be blocked.
fn test_awaited_signals_are_taken_lowest_first() -> bool {
    let Some(mut manager) = new_user_process_manager() else {
        return false;
    };
    let pid: ProcessIdentifier = manager.get_pid();
    let tid: ThreadIdentifier = manager.get_tid();
    {
        let running: &mut RunningProcess = manager.get_running_mut();
        let signals: &mut SignalControl = running.state_mut().signals_mut();
        for signum in [SIGUSR1, SIGUSR2, SIGCHLD, SIGTERM, SIGKILL] {
            signals.post(signum);
        }
        running
            .running_mut()
            .thread_state_mut()
            .post_pending(SIGUSR1);
    }
    let set: SigSet =
        signal_bit(SIGUSR1) | signal_bit(SIGUSR2) | signal_bit(SIGCHLD) | signal_bit(SIGKILL);
    for (step, signum) in [SIGUSR1, SIGUSR1, SIGUSR2, SIGCHLD, 0]
        .into_iter()
        .enumerate()
    {
        // The instance pending against the thread, which a thread of the process sent, reports the
        // process as its sender, while those posted without information report none.
        let sender: i32 = if step == 0 { i32::from(pid) } else { 0 };
        let expected: Option<SigInfo> = (signum != 0).then(|| SigInfo {
            pid: sender,
            ..signal_info(signum, SI_USER, 0)
        });
        let taken: Result<Option<SigInfo>, Error> = manager.take_awaited_signal(pid, tid, set);
        if !matches!(&taken, Ok(info) if *info == expected) {
            error!("unexpected signal taken (step={step}, taken={taken:?}, expected={expected:?})");
            return false;
        }
        let thread_pending: SigSet = manager
            .find_thread_mut(tid)
            .map_or(0, |mut thread| thread.thread_state_mut().pending());
        let process_pending: SigSet = manager.get_running().state().signals().pending();
        if step == 0 && (thread_pending != 0 || (process_pending & signal_bit(SIGUSR1)) == 0) {
            error!("the instance pending against the thread was not taken first");
            return false;
        }
    }
    let pending: SigSet = manager.get_running().state().signals().pending();
    if pending != signal_bit(SIGTERM) | signal_bit(SIGKILL) {
        error!("a signal outside the set or one that cannot be blocked was taken");
        return false;
    }
    true
}

/// Verifies that the notification of a POSIX timer that a thread takes reports the value of the
/// timer, and that a timer signal that every thread blocks is queued even if it is ignored.
fn test_awaited_timer_signal_reports_value() -> bool {
    const VALUE: usize = 0x5157;
    let Some(past) = SystemTime::new(1, 0) else {
        return false;
    };
    let setting: TimerSpec = TimerSpec {
        interval: SystemTime::EPOCH,
        value: past,
    };
    for signum in [SIGUSR1, SIGCHLD] {
        let Some(mut manager) = new_user_process_manager() else {
            return false;
        };
        let pid: ProcessIdentifier = manager.get_pid();
        let tid: ThreadIdentifier = manager.get_tid();
        manager
            .get_running_mut()
            .running_mut()
            .thread_state_mut()
            .set_blocked(signal_bit(signum));
        let Ok(signo) = i32::try_from(signum) else {
            return false;
        };
        let event: TimerEvent = TimerEvent {
            notify: SIGEV_SIGNAL,
            signo,
            value: VALUE,
        };
        // The timer expires once it is set, as the timers expire after each operation on them.
        let armed: Result<TimerSpec, Error> = manager.with_timers(pid, |signals, now| {
            let timers: &mut TimerTable = signals.timers_mut();
            let id: u32 = timers.create(TimerClock::Realtime, Some(&event))?;
            timers.set(id, true, &setting, now)
        });
        if let Err(error) = armed {
            error!("failed to arm an expired timer (error={error:?})");
            return false;
        }
        let taken: Result<Option<SigInfo>, Error> =
            manager.take_awaited_signal(pid, tid, signal_bit(signum));
        let expected: SigInfo = signal_info(signum, SI_TIMER, VALUE as u64);
        if !matches!(&taken, Ok(Some(info)) if *info == expected)
            || manager.get_running().state().signals().pending() != 0
        {
            error!("the timer notification was not taken (signum={signum}, taken={taken:?})");
            return false;
        }
    }
    true
}

/// Verifies that generating a signal that a sleeping thread waits for wakes it up without an
/// interruption, whatever the state of its process and the action of the signal, which every thread
/// blocks and stays pending for the thread to take. A thread that waits for other signals sleeps on.
fn test_awaited_signal_wakes_waiter() -> bool {
    for location in [
        SleeperLocation::Running,
        SleeperLocation::Ready,
        SleeperLocation::Suspended,
        SleeperLocation::Interrupted,
    ] {
        // Only the running process can direct a signal at one of its threads.
        let directed: &[bool] = match location {
            SleeperLocation::Running => &[false, true],
            _ => &[false],
        };
        for (&directed, (signum, awaited)) in directed.iter().flat_map(|directed| {
            [
                (SIGUSR1, SIGUSR1),
                (SIGCHLD, SIGCHLD),
                (SIGTERM, SIGTERM),
                (SIGUSR1, SIGUSR2),
            ]
            .into_iter()
            .map(move |signals| (directed, signals))
        }) {
            let bit: SigSet = signal_bit(signum);
            let Some((mut manager, pid, tid)) = sleeping_sibling_manager(location, bit, bit) else {
                return false;
            };
            if let Err(error) = manager.set_awaited_signals(tid, signal_bit(awaited)) {
                error!("failed to record the awaited signals (error={error:?})");
                return false;
            }
            let outcome: Result<KillOutcome, Error> = if directed {
                manager.kill_thread(tid, signum)
            } else {
                manager.kill(pid, pid, signum)
            };
            if !matches!(outcome, Ok(KillOutcome::Done)) {
                error!("failed to post the signal (signum={signum}, outcome={outcome:?})");
                return false;
            }
            let woken: bool = awaited == signum;
            if manager.is_thread_sleeping(tid) == woken {
                error!(
                    "the waiter did not sleep as expected (location={location:?}, \
                     signum={signum}, awaited={awaited}, directed={directed})"
                );
                return false;
            }
            let pending: SigSet = if directed {
                manager
                    .find_thread_mut(tid)
                    .map_or(0, |mut thread| thread.thread_state_mut().pending())
            } else {
                manager
                    .find_process(pid)
                    .map_or(0, |process| process.state().signals().pending())
            };
            if pending != bit {
                error!("the signal did not stay pending (signum={signum}, pending={pending:#x})");
                return false;
            }
            let interrupted: bool = matches!(location, SleeperLocation::Interrupted);
            if woken && !check_sleeper_resumption(&mut manager, pid, tid, None, interrupted) {
                return false;
            }
        }
    }
    true
}

/// Verifies that a caught signal that a thread woken up in `sigtimedwait()` leaves pending, as it
/// takes a lower-numbered one, wakes up another thread that waits for it, or else interrupts one
/// that does not block it.
fn test_left_signal_is_retargeted() -> bool {
    let both: SigSet = signal_bit(SIGUSR1) | signal_bit(SIGUSR2);
    for (blocked, awaited) in [(both, signal_bit(SIGUSR2)), (signal_bit(SIGUSR1), 0)] {
        let waits: bool = awaited != 0;
        let Some((mut manager, pid, tid)) =
            sleeping_sibling_manager(SleeperLocation::Suspended, both, blocked)
        else {
            return false;
        };
        let sibling: ThreadIdentifier = test_tid();
        let take = |manager: &mut ProcessManager, tid: ThreadIdentifier, set: SigSet| {
            let taken: Result<Option<SigInfo>, Error> = manager.take_awaited_signal(pid, tid, set);
            taken.ok().flatten().map(|info| info.signo as usize)
        };
        if let Ok(mut process) = manager.find_process_mut(pid) {
            process
                .state_mut()
                .signals_mut()
                .set_disposition(SIGUSR2, caught_disposition());
        }
        if manager.set_awaited_signals(tid, both).is_err()
            || manager.set_awaited_signals(sibling, awaited).is_err()
            || !matches!(manager.kill(pid, pid, SIGUSR2), Ok(KillOutcome::Done))
            || !matches!(manager.kill(pid, pid, SIGUSR1), Ok(KillOutcome::Done))
            || manager.is_thread_sleeping(tid)
            || !manager.is_thread_sleeping(sibling)
        {
            error!("the first waiter was not woken up alone (waits={waits})");
            return false;
        }
        if take(&mut manager, tid, both) != Some(SIGUSR1)
            || manager.is_thread_sleeping(sibling)
            || (waits && take(&mut manager, sibling, awaited) != Some(SIGUSR2))
        {
            error!("a signal left pending did not go to the other thread (waits={waits})");
            return false;
        }
    }
    true
}

/// Verifies that the wait of a thread in `sigtimedwait()` times out once its deadline passed,
/// unless a caught signal that the thread does not block ended its sleep before the deadline, even
/// if the thread only runs again once the deadline passed: the signal then interrupts the wait.
fn test_caught_signal_interrupts_late_wait() -> bool {
    let Some(mut manager) = new_user_process_manager() else {
        return false;
    };
    let pid: ProcessIdentifier = manager.get_pid();
    let tid: ThreadIdentifier = manager.get_tid();
    let (Some(early), Some(deadline), Some(late)) =
        (SystemTime::new(1, 0), SystemTime::new(2, 0), SystemTime::new(3, 0))
    else {
        return false;
    };
    let timed_out = |manager: &mut ProcessManager, now: SystemTime, signaled: bool| {
        manager
            .awaited_signal_timed_out(pid, tid, Some(deadline), now, signaled)
            .ok()
    };
    if timed_out(&mut manager, late, true) != Some(true) {
        error!("a wait that no caught signal interrupted did not time out");
        return false;
    }
    let signals: &mut SignalControl = manager.get_running_mut().state_mut().signals_mut();
    signals.set_disposition(SIGUSR1, caught_disposition());
    signals.post(SIGUSR1);
    if timed_out(&mut manager, late, true) != Some(false)
        || timed_out(&mut manager, late, false) != Some(true)
        || timed_out(&mut manager, early, false) != Some(false)
    {
        error!("a caught signal did not decide how a late wait ends");
        return false;
    }
    true
}

/// Verifies that a signal that every thread blocks stays pending once it is generated, even if its
/// action is to ignore it, and is discarded once a thread unblocks it. An ignored signal that a
/// thread does not block is still discarded when it is generated.
fn test_blocked_ignored_signals_stay_pending() -> bool {
    for (signum, ignored) in [(SIGCHLD, false), (SIGCONT, false), (SIGUSR1, true)] {
        let Some(mut manager) = new_user_process_manager() else {
            return false;
        };
        let pid: ProcessIdentifier = manager.get_pid();
        let tid: ThreadIdentifier = manager.get_tid();
        let bit: SigSet = signal_bit(signum);
        if ignored {
            manager
                .get_running_mut()
                .state_mut()
                .signals_mut()
                .set_disposition(signum, SignalDisposition::Ignore);
        }
        if let Err(error) = manager.sigprocmask(tid, SIG_BLOCK, Some(bit)) {
            error!("failed to block the signal (error={error:?})");
            return false;
        }
        if !matches!(manager.kill(pid, pid, signum), Ok(KillOutcome::Done))
            || manager.deliver_pending_default_signal().is_some()
            || !matches!(manager.sigpending(pid, tid), Ok(pending) if pending == bit)
        {
            error!("a blocked ignored signal was not kept pending (signum={signum})");
            return false;
        }
        if let Err(error) = manager.sigprocmask(tid, SIG_UNBLOCK, Some(bit)) {
            error!("failed to unblock the signal (error={error:?})");
            return false;
        }
        if manager.deliver_pending_default_signal().is_some()
            || manager.get_running().state().signals().pending() != 0
        {
            error!("an unblocked ignored signal was not discarded (signum={signum})");
            return false;
        }
        if !matches!(manager.kill(pid, pid, signum), Ok(KillOutcome::Done))
            || manager.get_running().state().signals().pending() != 0
        {
            error!("an ignored signal was kept pending though unblocked (signum={signum})");
            return false;
        }
    }
    true
}

/// Verifies that a timer signal that a sleeping thread waits for wakes the thread up to take it,
/// even though every thread blocks it, whether its process is runnable or suspended, and even once
/// the timer is deleted.
fn test_timer_signal_wakes_waiter() -> bool {
    let Some(past) = SystemTime::new(1, 0) else {
        return false;
    };
    let setting: TimerSpec = TimerSpec {
        interval: SystemTime::EPOCH,
        value: past,
    };
    let Ok(signo) = i32::try_from(SIGUSR2) else {
        return false;
    };
    let event: TimerEvent = TimerEvent {
        notify: SIGEV_SIGNAL,
        signo,
        value: 0,
    };
    let bit: SigSet = signal_bit(SIGUSR2);
    for (location, delete) in [
        (SleeperLocation::Ready, false),
        (SleeperLocation::Suspended, false),
        (SleeperLocation::Ready, true),
    ] {
        let Some((mut manager, pid, tid)) = sleeping_sibling_manager(location, bit, bit) else {
            return false;
        };
        if let Err(error) = manager.set_awaited_signals(tid, bit) {
            error!("failed to record the awaited signals (error={error:?})");
            return false;
        }
        let armed: Result<u32, Error> = manager.with_timers(pid, |signals, now| {
            let timers: &mut TimerTable = signals.timers_mut();
            let id: u32 = timers.create(TimerClock::Realtime, Some(&event))?;
            timers.set(id, true, &setting, now).map(|_| id)
        });
        // The timer expires as the call that arms it ends, before any thread is woken.
        let deleted: Result<(), Error> = match armed {
            Ok(id) if delete => manager.with_timers(pid, |signals, _| signals.delete_timer(id)),
            armed => armed.map(|_| ()),
        };
        if let Err(error) = deleted {
            error!("failed to arm or delete an expired timer (error={error:?})");
            return false;
        }
        manager.check_alarm();
        if !check_sleeper_resumption(&mut manager, pid, tid, Some(InterruptReason::Signaled), false)
        {
            error!("a timer signal did not wake its waiter ({location:?}, delete={delete})");
            return false;
        }
    }
    true
}

/// Verifies that a process that signals itself with `kill()` is reported as the sender of the
/// signal.
fn test_kill_reports_sender() -> bool {
    let Some(mut manager) = new_user_process_manager() else {
        return false;
    };
    let pid: ProcessIdentifier = manager.get_pid();
    let tid: ThreadIdentifier = manager.get_tid();
    let set: SigSet = signal_bit(SIGUSR1);
    manager
        .get_running_mut()
        .running_mut()
        .thread_state_mut()
        .set_blocked(set);
    let expected: SigInfo = SigInfo {
        pid: i32::from(pid),
        ..signal_info(SIGUSR1, SI_USER, 0)
    };
    if !matches!(manager.kill(pid, pid, SIGUSR1), Ok(KillOutcome::Done))
        || !matches!(manager.take_awaited_signal(pid, tid, set), Ok(Some(info)) if info == expected)
    {
        error!("a signal that a process sent itself did not report its sender");
        return false;
    }
    true
}

/// Builds a request of `sigqueue()` of `SIGRTMIN` that `sender` sends to `target`.
fn sigqueue_request(
    target: ProcessIdentifier,
    sender: ProcessIdentifier,
    code: i32,
    value: usize,
) -> SigQueueRequest {
    SigQueueRequest {
        target,
        sender,
        signo: SIGRTMIN as u32,
        code,
        value,
    }
}

/// Verifies that the instances of a realtime signal that a process queues to itself with
/// `sigqueue()` report their origin, values and sender in turn. Queuing a signal on behalf of
/// another sender requires a capability that a user process lacks, and an invalid origin is
/// refused. A full queue refuses the instances that `sigqueue()` sends, but not a relayed `kill()`.
fn test_sigqueue_reports_values() -> bool {
    let Some(mut manager) = new_user_process_manager() else {
        return false;
    };
    let pid: ProcessIdentifier = manager.get_pid();
    let tid: ThreadIdentifier = manager.get_tid();
    let set: SigSet = signal_bit(SIGRTMIN);
    manager
        .get_running_mut()
        .running_mut()
        .thread_state_mut()
        .set_blocked(set);
    for value in [1, 2] {
        let request: SigQueueRequest = sigqueue_request(pid, pid, SI_QUEUE, value);
        if !matches!(manager.sigqueue(pid, &request), Ok(KillOutcome::Done)) {
            error!("failed to queue a signal (value={value})");
            return false;
        }
    }
    for value in [1, 2] {
        let expected: SigInfo = SigInfo {
            pid: i32::from(pid),
            ..signal_info(SIGRTMIN, SI_QUEUE, value)
        };
        let taken: Result<Option<SigInfo>, Error> = manager.take_awaited_signal(pid, tid, set);
        if !matches!(&taken, Ok(Some(info)) if *info == expected) {
            error!("unexpected signal taken (taken={taken:?}, expected={expected:?})");
            return false;
        }
    }

    let other: ProcessIdentifier = ProcessIdentifier::from(i32::from(pid) + 1);
    let forged: Result<KillOutcome, Error> =
        manager.sigqueue(pid, &sigqueue_request(pid, other, SI_QUEUE, 0));
    let invalid: Result<KillOutcome, Error> =
        manager.sigqueue(pid, &sigqueue_request(pid, pid, SI_TIMER, 0));
    if !matches!(forged, Err(error) if error.code == ErrorCode::PermissionDenied)
        || !matches!(invalid, Err(error) if error.code == ErrorCode::InvalidArgument)
    {
        error!("a forged sender or an invalid origin was accepted");
        return false;
    }

    for value in 0..SIGQUEUE_MAX {
        if manager
            .sigqueue(pid, &sigqueue_request(pid, pid, SI_QUEUE, value))
            .is_err()
        {
            error!("the queue refused an instance (value={value})");
            return false;
        }
    }
    let full: Result<KillOutcome, Error> =
        manager.sigqueue(pid, &sigqueue_request(pid, pid, SI_QUEUE, 0));
    // A signal that the process does not block, and whose default action terminates it, must not
    // terminate the process instead of failing.
    let fatal: Result<KillOutcome, Error> = manager.sigqueue(
        pid,
        &SigQueueRequest {
            signo: SIGRTMIN as u32 + 1,
            ..sigqueue_request(pid, pid, SI_QUEUE, 0)
        },
    );
    let relayed: Result<KillOutcome, Error> =
        manager.sigqueue(pid, &sigqueue_request(pid, pid, SI_USER, 0));
    if !matches!(full, Err(error) if error.code == ErrorCode::TryAgain)
        || !matches!(fatal, Err(error) if error.code == ErrorCode::TryAgain)
        || !matches!(relayed, Ok(KillOutcome::Done))
    {
        error!("a full queue did not refuse sigqueue() alone");
        return false;
    }
    true
}

/// One hour, in nanoseconds: far more CPU time than a test consumes.
const HOUR_NS: u64 = 3_600_000_000_000;

/// Creates a local process manager whose running process has a timer of its CPU-time clock, which
/// posts `SIGUSR1` once the process has consumed one more hour of CPU time, and then charges that
/// hour to the process if `consumed` is set.
fn cpu_time_timer_process(consumed: bool) -> Option<ProcessManager> {
    let mut manager: ProcessManager = new_user_process_manager()?;
    let pid: ProcessIdentifier = manager.get_pid();
    let event: TimerEvent = TimerEvent {
        notify: SIGEV_SIGNAL,
        signo: i32::try_from(SIGUSR1).ok()?,
        value: 0,
    };
    let hour: TimerSpec = TimerSpec {
        interval: SystemTime::EPOCH,
        value: SystemTime::new(3600, 0)?,
    };
    let armed: Result<TimerSpec, Error> = manager.with_timers(pid, |signals, now| {
        let timers: &mut TimerTable = signals.timers_mut();
        let id: u32 = timers.create(TimerClock::ProcessCpuTime, Some(&event))?;
        timers.set(id, false, &hour, now)
    });
    if let Err(error) = armed {
        error!("failed to arm a CPU-time timer (error={error:?})");
        return None;
    }
    if consumed {
        manager
            .get_running_mut()
            .state_mut()
            .add_cpu_time_ns(HOUR_NS);
    }
    Some(manager)
}

/// Verifies that a timer of the CPU-time clock of a process expires once the process has consumed
/// its value of CPU time, whichever point checks it: a timer call of the running process, the
/// descheduling of the process, or its sleep, which the timer interrupts.
fn test_cpu_time_timers_expire_on_cpu_time() -> bool {
    for consumed in [false, true] {
        let Some(mut manager) = cpu_time_timer_process(consumed) else {
            return false;
        };
        let pid: ProcessIdentifier = manager.get_pid();
        let expected: SigSet = if consumed { signal_bit(SIGUSR1) } else { 0 };
        let pending: Result<SigSet, Error> =
            manager.with_timers(pid, |signals, _| Ok(signals.pending()));
        if !matches!(pending, Ok(pending) if pending == expected) {
            error!("a timer call misjudged whether a CPU-time timer is due (consumed={consumed})");
            return false;
        }
    }

    let Some(mut manager) = cpu_time_timer_process(true) else {
        return false;
    };
    let mut process: RunnableProcess = manager.take_running().schedule().0;
    process.wakeup_expired_alarms(crate::pm::clock::now());
    if process.state().signals().pending() != signal_bit(SIGUSR1) {
        error!("descheduling a process did not expire its CPU-time timer");
        return false;
    }

    let Some(mut manager) = cpu_time_timer_process(true) else {
        return false;
    };
    let Err((sleeping, _)) = manager.take_running().sleep(None) else {
        error!("the process did not fall asleep");
        return false;
    };
    if sleeping.wakeup_alarm(crate::pm::clock::now()).is_err() {
        error!("a due CPU-time timer did not interrupt the sleep of its process");
        return false;
    }
    true
}

/// Verifies that mask restoration handles pending defaults before a rendezvous can sleep.
fn test_rendezvous_mask_reconciles_pending_defaults() -> bool {
    for signum in [SIGTERM, SIGTSTP] {
        let Some(mut manager) = new_user_process_manager() else {
            return false;
        };
        let pid: ProcessIdentifier = manager.get_pid();
        let tid: ThreadIdentifier = manager.get_tid();
        let bit: SigSet = signal_bit(signum);
        if let Err(error) = manager.sigprocmask(tid, SIG_BLOCK, Some(bit)) {
            error!("failed to block rendezvous default (error={error:?})");
            return false;
        }
        if let Err(error) = manager.kill(pid, pid, signum) {
            error!("failed to queue rendezvous default (error={error:?})");
            return false;
        }
        let interrupted: bool = match manager.restore_wait_signal_mask(pid, tid, 0) {
            Ok(interrupted) => interrupted,
            Err(error) => {
                error!("failed to restore rendezvous mask (error={error:?})");
                return false;
            },
        };
        let fatal: bool = signum == SIGTERM;
        if interrupted != fatal
            || manager.get_running().state().is_stopped() == fatal
            || (!fatal && manager.get_running().state().signals().pending() != 0)
        {
            error!("rendezvous mask did not reconcile default (signum={signum})");
            return false;
        }
        if fatal && manager.deliver_pending_default_signal() != Some(default_action(signum)) {
            error!("rendezvous consumed a fatal signal before its return checkpoint");
            return false;
        }
    }
    true
}

///
/// # Description
///
/// Verifies that `execv()` preserves the signals pending against the process and against the
/// calling thread, except those that the reset of caught dispositions leaves ignored by default.
///
/// # Returns
///
/// `true` if the new image observes the expected pending signals, otherwise `false`.
///
fn test_exec_replacement_preserves_pending_signals() -> bool {
    check_exec_replacement(
        |running| {
            let signals: &mut SignalControl = running.state_mut().signals_mut();
            for signum in [SIGUSR1, SIGCHLD, SIGWINCH] {
                signals.set_disposition(signum, caught_disposition());
            }
            signals.post(SIGUSR1);
            signals.post(SIGCHLD);
            for signum in [SIGUSR2, SIGWINCH] {
                running
                    .running_mut()
                    .thread_state_mut()
                    .post_pending(signum);
            }
        },
        |running| {
            let process_pending: SigSet = running.state().signals().pending();
            if process_pending != signal_bit(SIGUSR1) {
                error!(
                    "new image did not keep the pending signals of the process \
                     (pending={process_pending:#x})"
                );
                return false;
            }
            let thread_pending: SigSet = running.running_mut().thread_state().pending();
            if thread_pending != signal_bit(SIGUSR2) {
                error!(
                    "new image did not keep the pending signals of the calling thread \
                     (pending={thread_pending:#x})"
                );
                return false;
            }
            true
        },
    )
}

///
/// # Description
///
/// Verifies that `execv()` discards the mutexes and condition variables of the outgoing image, so
/// that a mutex that the calling thread holds across the call is free in the new image and no entry
/// of the outgoing image takes a slot of the new one.
///
/// # Returns
///
/// `true` if the new image finds every mutex and condition-variable slot free, otherwise `false`.
///
fn test_exec_replacement_discards_sync_objects() -> bool {
    // First user address that keys a synchronization object. The kernel never dereferences it.
    const BASE: usize = 0x1000;
    let seeded: Cell<bool> = Cell::new(false);
    check_exec_replacement(
        |running| {
            // Hold a mutex across the replacement, as the calling thread may, and leave a
            // condition variable behind.
            let Ok(mutex) = running.state_mut().get_mutex(MutexAddress::from(BASE)) else {
                return;
            };
            let Ok(guard) = mutex.try_lock() else {
                return;
            };
            running
                .running_mut()
                .put_mutex_guard(MutexAddress::from(BASE), guard);
            seeded.set(
                running
                    .state_mut()
                    .get_cond(ConditionAddress::from(BASE))
                    .is_ok(),
            );
        },
        |running| {
            if !seeded.get() {
                error!("failed to seed the synchronization objects of the outgoing image");
                return false;
            }
            // Start with the address of the held mutex, which a surviving entry would keep locked.
            for offset in 0..MUTEX_OPEN_MAX {
                let address: MutexAddress = MutexAddress::from(BASE + offset);
                let lockable: bool = running
                    .state_mut()
                    .get_mutex(address)
                    .is_ok_and(|mutex| mutex.try_lock().is_ok());
                if !lockable {
                    error!("new image could not lock a mutex (address={address:?})");
                    return false;
                }
            }
            // Skip the address of the condition variable left behind, which a surviving entry would
            // serve without taking a new slot.
            for offset in 1..=COND_OPEN_MAX {
                let address: ConditionAddress = ConditionAddress::from(BASE + offset);
                if running.state_mut().get_cond(address).is_err() {
                    error!("new image could not create a condition variable (address={address:?})");
                    return false;
                }
            }
            true
        },
    )
}

///
/// # Description
///
/// Verifies that older IPC is selected before a newer lifecycle record.
///
/// # Returns
///
/// `true` if delivery follows production-sequence order, otherwise `false`.
///
fn test_ipc_precedes_newer_lifecycle() -> bool {
    let Some(mut broker) = new_broker() else {
        return false;
    };
    let mut mailbox: Mailbox = Mailbox::default();
    let receiver: MessageReceiver = MessageReceiver::new(test_pid(), ThreadIdentifier::NONE);
    let ipc_sequence = broker.allocate_sequence();
    mailbox.send(ipc_sequence, ipc_message(receiver));
    let _termination_credit: LifecycleTerminationCredit = match commit_creation(&mut broker) {
        Some(credit) => credit,
        None => return false,
    };

    let mailbox_sequence: Option<DeliverySequence> =
        mailbox.peek(test_tid()).map(|(sequence, _)| sequence);
    if broker.lifecycle_precedes(mailbox_sequence, true) {
        error!("newer lifecycle record was selected ahead of older IPC");
        return false;
    }
    let ipc_sequence: DeliverySequence = match mailbox.peek(test_tid()) {
        Some((sequence, _)) => sequence,
        None => {
            error!("older IPC message was not eligible for delivery");
            return false;
        },
    };
    if !mailbox.commit(test_tid(), ipc_sequence) {
        error!("older IPC message could not be committed");
        return false;
    }
    if !broker.lifecycle_precedes(None, true) {
        error!("lifecycle record was not selected after older IPC was consumed");
        return false;
    }

    true
}

///
/// # Description
///
/// Verifies that older lifecycle is selected before newer IPC even after a failed wakeup attempt.
///
/// # Returns
///
/// `true` if the failed wakeup leaves ordering and both records intact, otherwise `false`.
///
fn test_lifecycle_precedes_newer_ipc_after_failed_wakeup() -> bool {
    let Some(mut broker) = new_broker() else {
        return false;
    };
    let mut mailbox: Mailbox = Mailbox::default();
    let _termination_credit: LifecycleTerminationCredit = match commit_creation(&mut broker) {
        Some(credit) => credit,
        None => return false,
    };

    // Model a wakeup attempt that failed after taking the request. The lifecycle record remains.
    if !broker.take_lifecycle_wakeup_request() {
        error!("queued lifecycle record did not request owner wakeup");
        return false;
    }
    let ipc_sequence = broker.allocate_sequence();
    let receiver: MessageReceiver = MessageReceiver::new(test_pid(), ThreadIdentifier::NONE);
    mailbox.send(ipc_sequence, ipc_message(receiver));

    let mailbox_sequence: Option<DeliverySequence> =
        mailbox.peek(test_tid()).map(|(sequence, _)| sequence);
    if !broker.lifecycle_precedes(mailbox_sequence, true) {
        error!("newer IPC overtook lifecycle after failed wakeup");
        return false;
    }
    if receive_lifecycle(&mut broker).map(|message| message.message_type)
        != Some(MessageType::ProcessCreationEvent)
    {
        error!("expected the older process-creation record");
        return false;
    }
    let ipc_sequence: DeliverySequence = match mailbox.peek(test_tid()) {
        Some((sequence, _)) => sequence,
        None => {
            error!("newer IPC message was lost after lifecycle delivery");
            return false;
        },
    };
    if !mailbox.commit(test_tid(), ipc_sequence) {
        error!("newer IPC message could not be committed");
        return false;
    }

    true
}

///
/// # Description
///
/// Verifies that IPC for another thread does not block an eligible lifecycle record.
///
/// # Returns
///
/// `true` if ineligible IPC is excluded from lifecycle arbitration, otherwise `false`.
///
fn test_other_thread_ipc_does_not_block_lifecycle() -> bool {
    let Some(mut broker) = new_broker() else {
        return false;
    };
    let mut mailbox: Mailbox = Mailbox::default();
    let other_tid: ThreadIdentifier = ThreadIdentifier::from(2000);
    let other_receiver: MessageReceiver = MessageReceiver::new(test_pid(), other_tid);
    let ipc_sequence = broker.allocate_sequence();
    mailbox.send(ipc_sequence, ipc_message(other_receiver));
    let _termination_credit: LifecycleTerminationCredit = match commit_creation(&mut broker) {
        Some(credit) => credit,
        None => return false,
    };

    let mailbox_sequence: Option<DeliverySequence> =
        mailbox.peek(test_tid()).map(|(sequence, _)| sequence);
    if mailbox_sequence.is_some() {
        error!("message for another thread was considered eligible");
        return false;
    }
    if !broker.lifecycle_precedes(mailbox_sequence, true) {
        error!("ineligible older IPC blocked lifecycle delivery");
        return false;
    }

    true
}

///
/// # Description
///
/// Verifies lifecycle FIFO ordering and lifecycle-owner eligibility.
///
/// # Returns
///
/// `true` if only an eligible owner receives lifecycle records in FIFO order, otherwise `false`.
///
fn test_lifecycle_fifo_and_eligibility() -> bool {
    let Some(mut broker) = new_broker() else {
        return false;
    };
    let termination_credit: LifecycleTerminationCredit = match commit_creation(&mut broker) {
        Some(credit) => credit,
        None => return false,
    };
    broker.commit_termination(termination_credit, termination_info());

    if broker.lifecycle_precedes(None, false) {
        error!("lifecycle record was selected for a process that does not own the class");
        return false;
    }
    let first: Option<MessageType> =
        receive_lifecycle(&mut broker).map(|message| message.message_type);
    let second: Option<MessageType> =
        receive_lifecycle(&mut broker).map(|message| message.message_type);
    if first != Some(MessageType::ProcessCreationEvent)
        || second != Some(MessageType::ProcessTerminationEvent)
    {
        error!("lifecycle records were not delivered in FIFO order");
        return false;
    }

    true
}

///
/// # Description
///
/// Verifies that lifecycle selection is stable until commit and committed tokens become stale.
///
/// # Returns
///
/// `true` if retries preserve the selected sequence and commits invalidate it exactly once,
/// otherwise `false`.
///
fn test_lifecycle_delivery_is_transactional() -> bool {
    let Some(mut broker) = new_broker() else {
        return false;
    };
    let termination_credit: LifecycleTerminationCredit = match commit_creation(&mut broker) {
        Some(credit) => credit,
        None => return false,
    };
    broker.commit_termination(termination_credit, termination_info());

    let (first_sequence, first_message): (DeliverySequence, Message) =
        match broker.peek_lifecycle(test_pid()) {
            Some(delivery) => delivery,
            None => {
                error!("lifecycle selection returned no record");
                return false;
            },
        };
    let retry_sequence: Option<DeliverySequence> = broker
        .peek_lifecycle(test_pid())
        .map(|(sequence, _)| sequence);
    if first_message.message_type != MessageType::ProcessCreationEvent
        || retry_sequence != Some(first_sequence)
        || !broker.test_lifecycle_token_is_current(first_sequence)
    {
        error!("lifecycle retry did not preserve the selected sequence");
        return false;
    }

    broker.commit_lifecycle(first_sequence);
    if broker.test_lifecycle_token_is_current(first_sequence) {
        error!("committed lifecycle token did not become stale");
        return false;
    }
    let (second_sequence, second_message): (DeliverySequence, Message) =
        match broker.peek_lifecycle(test_pid()) {
            Some(delivery) => delivery,
            None => {
                error!("lifecycle commit removed the following record");
                return false;
            },
        };
    if second_sequence == first_sequence
        || second_message.message_type != MessageType::ProcessTerminationEvent
    {
        error!("lifecycle commit exposed the wrong following record");
        return false;
    }
    broker.commit_lifecycle(second_sequence);

    true
}

/// Verifies that pre-registration buffering and failed wakeups can re-arm owner notification.
fn test_lifecycle_wakeup_request_can_be_rearmed() -> bool {
    let Some(mut broker) = new_broker() else {
        return false;
    };
    let _termination_credit: LifecycleTerminationCredit = match commit_creation(&mut broker) {
        Some(credit) => credit,
        None => return false,
    };

    if !broker.take_lifecycle_wakeup_request() || !broker.has_lifecycle() {
        error!("taking a wakeup request removed its lifecycle record");
        return false;
    }
    if broker.take_lifecycle_wakeup_request() {
        error!("wakeup request was reported twice without being re-armed");
        return false;
    }

    // Registration or a failed wakeup retries notification for the still-buffered record.
    broker.request_lifecycle_wakeup();
    if !broker.take_lifecycle_wakeup_request() {
        error!("buffered lifecycle record did not re-arm owner wakeup");
        return false;
    }

    true
}

///
/// # Description
///
/// Verifies that signal delivery preserves the complete `EDX:EAX` kernel-call return value.
///
/// This catches sign-extension regressions for negative errno-style returns and high-half loss for
/// 64-bit success values restored through `sigreturn()`.
///
#[cfg(target_arch = "x86")]
fn test_signal_kcall_result_split_join_preserves_bits() -> bool {
    for value in [0i64, 1, -1, -4, 0x1234_5678_9abc_def0u64 as i64] {
        let (ax, dx): (u32, u32) = split_kcall_result(value);
        let restored: i64 = join_kcall_result(ax, dx);
        if restored != value {
            error!(
                "split/join changed kcall result bits (value={value}, ax={ax:#x}, dx={dx:#x}, \
                 restored={restored})"
            );
            return false;
        }
    }

    true
}

//==================================================================================================
// Host Signal Tests
//==================================================================================================

/// Exit status of a program that the kernel spawned and that `SIGTERM` terminates: 128 + 15.
const SIGTERM_EXIT_STATUS: u32 = 143;

///
/// # Description
///
/// Verifies that the kernel delivers a signal of the host to the initial process as `kill()` does:
/// a caught signal stays pending for the handler of the process, and a signal whose default action
/// terminates the process gives it the exit status 128 + the signal number, at once, or at the
/// return-to-user checkpoint of its kernel call if it runs. Without an initial process, the request
/// fails.
///
/// # Returns
///
/// `true` if every signal reaches the initial process as expected, otherwise `false`.
///
fn test_host_signal_reaches_initial_process() -> bool {
    let Some(mut manager) = new_user_process_manager() else {
        return false;
    };
    match manager.signal_initial_process(SIGTERM) {
        Err(error) if error.code == ErrorCode::NoSuchProcess => {},
        result => {
            error!("signal without an initial process did not fail (result={result:?})");
            return false;
        },
    }

    // The initial process is ready while another process runs, as when the kernel serves the host.
    // The fixture catches SIGUSR1.
    for signum in [SIGUSR1, SIGTERM] {
        let Some((mut manager, pid, _tid)) = sleeping_sibling_manager(SleeperLocation::Ready, 0, 0)
        else {
            return false;
        };
        manager.initial_process = Some(pid);
        if let Err(error) = manager.signal_initial_process(signum) {
            error!("failed to signal the initial process (signum={signum}, error={error:?})");
            return false;
        }
        let Ok(mut process) = manager.find_process_mut(pid) else {
            return false;
        };
        let pending: bool = process.state_mut().signals().pending() & (1u64 << (signum - 1)) != 0;
        let status: Option<ExitStatus> = process.state_mut().take_pending_exit_status();
        let expected: (bool, Option<ExitStatus>) = if signum == SIGTERM {
            (false, Some(ExitStatus::from(SIGTERM_EXIT_STATUS)))
        } else {
            (true, None)
        };
        if (pending, status) != expected {
            error!(
                "signal reached the initial process wrongly (signum={signum}, pending={pending}, \
                 status={status:?})"
            );
            return false;
        }
    }

    // The initial process runs, as when the kernel serves the host within one of its kernel calls:
    // SIGTERM stays pending, and the return-to-user checkpoint of the call terminates the process,
    // which a SIGSTOP before it no longer keeps stopped, so that its threads can exit.
    let Some(mut manager) = new_capctl_fixture(
        ProcessIdentifier::INIT,
        ProcessIdentifier::KERNEL,
        None,
        ProcessRole::Init,
    ) else {
        return false;
    };
    manager.initial_process = Some(ProcessIdentifier::INIT);
    let delivered: Result<(), Error> = manager
        .signal_initial_process(SIGSTOP)
        .and_then(|()| manager.signal_initial_process(SIGTERM));
    let action: Option<DefaultAction> = manager.deliver_pending_default_signal();
    let status: Option<ExitStatus> = manager
        .get_running_mut()
        .state_mut()
        .take_pending_exit_status();
    let stopped: bool = manager.get_running().state().is_stopped();
    if delivered.is_err()
        || stopped
        || action != Some(DefaultAction::Terminate)
        || status != Some(ExitStatus::from(SIGTERM_EXIT_STATUS))
    {
        error!(
            "signal did not wait for the checkpoint of the running initial process \
             (delivered={delivered:?}, stopped={stopped}, action={action:?}, status={status:?})"
        );
        return false;
    }

    true
}

///
/// # Description
///
/// Verifies that only a program that the kernel spawned, other than a system daemon, exits with
/// 128 + the signal number when the default action of a signal terminates it. A daemon and a forked
/// process keep the exit status of their termination path.
///
/// # Returns
///
/// `true` if each process gets the expected exit status, otherwise `false`.
///
fn test_signal_termination_status_of_spawned_program() -> bool {
    let cases: [(ProcessIdentifier, Option<&'static str>, ProcessRole, Option<ExitStatus>); 3] = [
        (
            ProcessIdentifier::INIT,
            None,
            ProcessRole::Init,
            Some(ExitStatus::from(SIGTERM_EXIT_STATUS)),
        ),
        (ProcessIdentifier::VFSD, Some(::config::daemons::VFSD_NAME), ProcessRole::Daemon, None),
        (ProcessIdentifier::from(FORKED_PID_RAW), None, ProcessRole::User, None),
    ];
    for (pid, daemon_name, role, expected) in cases {
        let parent: ProcessIdentifier = match role {
            ProcessRole::User => ProcessIdentifier::INIT,
            ProcessRole::Init | ProcessRole::Daemon => ProcessIdentifier::KERNEL,
        };
        let Some(mut manager) = new_capctl_fixture(pid, parent, daemon_name, role) else {
            return false;
        };
        // SIGTERM is pending with its default action, as after the process signalled itself.
        manager
            .get_running_mut()
            .state_mut()
            .signals_mut()
            .post(SIGTERM);
        let action: Option<DefaultAction> = manager.deliver_pending_default_signal();
        let status: Option<ExitStatus> = manager
            .get_running_mut()
            .state_mut()
            .take_pending_exit_status();
        if action != Some(DefaultAction::Terminate) || status != expected {
            error!(
                "signal termination recorded a wrong status (role={role:?}, action={action:?}, \
                 status={status:?})"
            );
            return false;
        }
    }

    true
}

//==================================================================================================
// Capability Control Tests
//==================================================================================================

/// Every capability that a process may attempt to acquire.
const CAPABILITIES: [Capability; 5] = [
    Capability::ExceptionControl,
    Capability::InterruptControl,
    Capability::IoManagement,
    Capability::MemoryManagement,
    Capability::ProcessManagement,
];

/// Raw identifier of a user process forked from the init process.
const FORKED_PID_RAW: i32 = ProcessIdentifier::INIT_RAW + 1;

///
/// # Description
///
/// Creates a local process manager whose running process has a given identity and verifies that
/// the kernel classifies that process with the expected role.
///
/// # Parameters
///
/// - `pid`: Identifier of the running process.
/// - `parent`: Identifier of the parent of the running process.
/// - `daemon_name`: Name under which the running process is registered as a system daemon, if
///   any.
/// - `expected`: Role that the running process is expected to have.
///
/// # Returns
///
/// The local process-manager fixture, or [`None`] if it could not be prepared or the running
/// process does not have the expected role.
///
fn new_capctl_fixture(
    pid: ProcessIdentifier,
    parent: ProcessIdentifier,
    daemon_name: Option<&'static str>,
    expected: ProcessRole,
) -> Option<ProcessManager> {
    let mut pm: ProcessManager = new_process_manager_running(pid, parent)?;
    if let Some(daemon_name) = daemon_name {
        pm.daemon_pids.push((daemon_name, pid));
    }
    let role: ProcessRole = pm.classify_role(pid, parent);
    if role != expected {
        error!("capctl fixture has an unexpected role (pid={pid:?}, role={role:?})");
        return None;
    }
    Some(pm)
}

///
/// # Description
///
/// Acquires and releases every capability on behalf of a process, checking the capability state of
/// the process after each step.
///
/// # Parameters
///
/// - `pm`: Process manager that hosts the process.
/// - `pid`: Identifier of the process.
///
/// # Returns
///
/// `true` if every capability was acquired and released, otherwise `false`.
///
fn acquire_and_release_all(pm: &mut ProcessManager, pid: ProcessIdentifier) -> bool {
    for capability in CAPABILITIES {
        if let Err(error) = pm.capctl(pid, capability, true) {
            error!("failed to acquire capability (capability={capability:?}, error={error:?})");
            return false;
        }
        if !matches!(pm.has_capability(pid, capability), Ok(true)) {
            error!("acquired capability is not set (capability={capability:?})");
            return false;
        }
        if let Err(error) = pm.capctl(pid, capability, false) {
            error!("failed to release capability (capability={capability:?}, error={error:?})");
            return false;
        }
        if !matches!(pm.has_capability(pid, capability), Ok(false)) {
            error!("released capability is still set (capability={capability:?})");
            return false;
        }
    }
    true
}

///
/// # Description
///
/// Verifies that the init process, which the kernel spawns directly, may acquire and release every
/// capability.
///
/// # Returns
///
/// `true` if the init process acquired and released every capability, otherwise `false`.
///
fn test_capctl_allows_acquire_from_init_process() -> bool {
    let pid: ProcessIdentifier = ProcessIdentifier::INIT;
    let Some(mut pm) = new_capctl_fixture(pid, ProcessIdentifier::KERNEL, None, ProcessRole::Init)
    else {
        return false;
    };
    acquire_and_release_all(&mut pm, pid)
}

///
/// # Description
///
/// Verifies that a system daemon, which the kernel spawns directly and registers by name, may
/// acquire and release every capability.
///
/// # Returns
///
/// `true` if the daemon acquired and released every capability, otherwise `false`.
///
fn test_capctl_allows_acquire_from_daemon_process() -> bool {
    let pid: ProcessIdentifier = ProcessIdentifier::PROCD;
    let Some(mut pm) = new_capctl_fixture(
        pid,
        ProcessIdentifier::KERNEL,
        Some(::config::daemons::PROCD_NAME),
        ProcessRole::Daemon,
    ) else {
        return false;
    };
    acquire_and_release_all(&mut pm, pid)
}

///
/// # Description
///
/// Verifies that a process forked from a user process cannot acquire any capability, and that a
/// denied acquisition leaves the capability unset.
///
/// # Returns
///
/// `true` if every acquisition is denied with [`ErrorCode::PermissionDenied`], otherwise `false`.
///
fn test_capctl_denies_acquire_from_user_process() -> bool {
    let pid: ProcessIdentifier = ProcessIdentifier::from(FORKED_PID_RAW);
    let Some(mut pm) = new_capctl_fixture(pid, ProcessIdentifier::INIT, None, ProcessRole::User)
    else {
        return false;
    };
    for capability in CAPABILITIES {
        match pm.capctl(pid, capability, true) {
            Err(error) if error.code == ErrorCode::PermissionDenied => {},
            result => {
                error!(
                    "user process acquisition was not denied (capability={capability:?}, \
                     result={result:?})"
                );
                return false;
            },
        }
        if !matches!(pm.has_capability(pid, capability), Ok(false)) {
            error!("denied acquisition changed capability state (capability={capability:?})");
            return false;
        }
    }
    true
}

///
/// # Description
///
/// Verifies that a process forked from a user process may still relinquish capabilities, since
/// doing so can only reduce its privileges. Releasing a capability that the process does not hold
/// fails with [`ErrorCode::NoSuchEntry`] rather than [`ErrorCode::PermissionDenied`], and releasing
/// one that it holds succeeds without authorizing the process to acquire it back.
///
/// # Returns
///
/// `true` if every release follows this policy, otherwise `false`.
///
fn test_capctl_allows_release_from_user_process() -> bool {
    let pid: ProcessIdentifier = ProcessIdentifier::from(FORKED_PID_RAW);
    let Some(mut pm) = new_capctl_fixture(pid, ProcessIdentifier::INIT, None, ProcessRole::User)
    else {
        return false;
    };
    for capability in CAPABILITIES {
        match pm.capctl(pid, capability, false) {
            Err(error) if error.code == ErrorCode::NoSuchEntry => {},
            result => {
                error!(
                    "release of an unset capability did not report a missing entry \
                     (capability={capability:?}, result={result:?})"
                );
                return false;
            },
        }

        // Install the capability directly, because the process cannot acquire it by itself.
        pm.get_running_mut().state_mut().set_capability(capability);
        if let Err(error) = pm.capctl(pid, capability, false) {
            error!(
                "failed to release held capability (capability={capability:?}, error={error:?})"
            );
            return false;
        }
        if !matches!(pm.has_capability(pid, capability), Ok(false)) {
            error!("released capability is still set (capability={capability:?})");
            return false;
        }
        match pm.capctl(pid, capability, true) {
            Err(error) if error.code == ErrorCode::PermissionDenied => {},
            result => {
                error!(
                    "user process acquired a released capability (capability={capability:?}, \
                     result={result:?})"
                );
                return false;
            },
        }
    }
    true
}

//==================================================================================================
// MMIO Tests
//==================================================================================================

/// Tag of the MMIO region that the MMIO tests attach to a process. The microvm always registers
/// the pvclock page, which the kernel only reads.
const TEST_MMIO_TAG: MmioTag = PVCLOCK_MMIO_TAG;

///
/// # Description
///
/// Reports whether user mode can access a kernel page, checking the shared kernel page table and,
/// on x86_64, the hardware page table that the CPU walks.
///
/// # Parameters
///
/// - `vmem`: Virtual memory space to check.
/// - `vaddr`: Virtual address of the target kernel page.
///
/// # Returns
///
/// `Some(true)` if user mode can access the page, `Some(false)` if only the kernel can access it,
/// or [`None`] if the kernel does not map the page or the page tables disagree.
///
fn kernel_page_user_access(vmem: &Vmem, vaddr: PageAligned<VirtualAddress>) -> Option<bool> {
    let user: bool = match vmem.find_kernel_pte(vaddr) {
        Some(pte) if pte.is_present() => pte.flags().is_user(),
        _ => {
            error!("kernel page is not mapped (vaddr={vaddr:?})");
            return None;
        },
    };

    #[cfg(target_arch = "x86_64")]
    {
        use crate::hal::mem::Address;

        let root: usize = match vmem.cr3_value() {
            Ok(root) => root,
            Err(error) => {
                error!("failed to read hardware page table root (error={error:?})");
                return None;
            },
        };
        // SAFETY: the address space remains alive and mapped, and tests run with interrupts
        // disabled. The query only reads its identity-mapped hardware page tables.
        let hardware_user: bool = unsafe {
            crate::hal::arch::x86::mem::mmu::hwpt::query_user_page(
                root as u64,
                vaddr.into_raw_value(),
            )
        }
        .is_some();
        if hardware_user != user {
            error!(
                "hardware and kernel page tables disagree (vaddr={vaddr:?}, user={user}, \
                 hardware_user={hardware_user})"
            );
            return None;
        }
    }

    Some(user)
}

///
/// # Description
///
/// Reports how user mode can access a page of the MMIO window, checking the page tables of the
/// window and, on x86_64, the hardware page table that the CPU walks.
///
/// # Parameters
///
/// - `vmem`: Virtual memory space to check.
/// - `vaddr`: Virtual address of the target page.
///
/// # Returns
///
/// Upon success, the frame that the page maps and whether user mode can write the page are
/// returned, or [`None`] if user mode cannot access the page. Upon failure, an error is returned
/// instead: the page tables disagree.
///
fn mmio_window_page(
    vmem: &Vmem,
    vaddr: PageAligned<VirtualAddress>,
) -> Result<Option<(usize, bool)>, Error> {
    let page: Option<(usize, bool)> = vmem
        .find_mmio_pte(vaddr)
        .filter(|pte| pte.flags().is_user())
        .map(|pte| (pte.frame_address(), pte.flags().is_writable()));

    #[cfg(target_arch = "x86_64")]
    {
        let root: usize = vmem.cr3_value()?;
        // SAFETY: the address space remains alive and mapped, and tests run with interrupts
        // disabled. The query only reads its identity-mapped hardware page tables.
        let hardware: Option<(usize, bool)> = unsafe {
            crate::hal::arch::x86::mem::mmu::hwpt::query_user_page(
                root as u64,
                vaddr.into_raw_value(),
            )
        };
        if hardware != page {
            let reason: &str = "hardware and kernel page tables disagree";
            error!("{reason} (vaddr={vaddr:?}, page={page:?}, hardware={hardware:?})");
            return Err(Error::new(ErrorCode::InvalidArgument, reason));
        }
    }

    Ok(page)
}

///
/// # Description
///
/// Attaches an MMIO region to the running process of a process manager, detaches it, and checks
/// that the region is mapped at the base of the MMIO window of the process while it is attached,
/// but not once it is detached. User mode must never access the region at its kernel address,
/// where the kernel keeps its own mapping of the region, and the region must return to the
/// allocator.
///
/// # Parameters
///
/// - `pm`: Process manager whose running process attaches the region.
/// - `teardown`: Whether to detach the region as process teardown does, instead of through
///   `mmio_free()`.
///
/// # Returns
///
/// `true` if the region is mapped in the MMIO window only while it is attached, otherwise `false`.
///
fn check_mmio_detach_unmaps_region(pm: &mut ProcessManager, teardown: bool) -> bool {
    let pid: ProcessIdentifier = pm.get_running().state().pid();
    // SAFETY: the HAL is initialized, and tests run on one core with interrupts disabled.
    let region: IoMemoryRegion = match unsafe { Hal::get_mut() }
        .ioaddresses()
        .allocate(TEST_MMIO_TAG)
    {
        Ok(region) => region,
        Err(error) => {
            error!("failed to allocate test mmio region (error={error:?})");
            return false;
        },
    };
    let base: PageAligned<VirtualAddress> = region.base();
    let expected: (usize, bool) = (base.into_raw_value(), region.perm().is_writable());
    if let Err(error) = pm.mmio_alloc(pid, region) {
        error!("failed to attach test mmio region (error={error:?})");
        return false;
    }
    let vaddr: PageAligned<VirtualAddress> = match pm.mmio_info(pid, TEST_MMIO_TAG) {
        Ok((vaddr, _, _)) if vaddr.into_raw_value() == USER_MMIO_BASE_RAW => vaddr,
        info => {
            error!("attached mmio region is not at the base of the mmio window (info={info:?})");
            return false;
        },
    };
    let vmem: &Vmem = pm.get_running().state().vmem();
    match mmio_window_page(vmem, vaddr) {
        Ok(Some(page)) if page == expected => {},
        page => {
            error!("attached mmio region is not mapped as expected (page={page:?})");
            return false;
        },
    }
    if kernel_page_user_access(vmem, base) != Some(false) {
        error!("attached mmio region is accessible from user mode at its kernel address");
        return false;
    }

    if teardown {
        ProcessManager::release_mmio(pm.get_running_mut().state_mut());
    } else if let Err(error) = pm.mmio_free(pid, TEST_MMIO_TAG) {
        error!("failed to free test mmio region (error={error:?})");
        return false;
    }

    if !matches!(mmio_window_page(pm.get_running().state().vmem(), vaddr), Ok(None)) {
        error!("detached mmio region is still mapped (teardown={teardown})");
        return false;
    }
    // SAFETY: the HAL is initialized, and tests run on one core with interrupts disabled.
    if let Err(error) = unsafe { Hal::get_mut() }
        .ioaddresses()
        .allocate(TEST_MMIO_TAG)
    {
        error!("detached mmio region did not return to the allocator (error={error:?})");
        return false;
    }

    true
}

///
/// # Description
///
/// Verifies that an MMIO region is mapped only into the MMIO window of the process that attaches
/// it, and that detaching the region unmaps it, both when the process frees the region and when
/// the process is torn down. Otherwise, the process could keep accessing the region after the
/// allocator hands it out again.
///
/// # Returns
///
/// `true` if both ways of detaching the region unmap it, otherwise `false`.
///
fn test_mmio_detach_unmaps_region() -> bool {
    let Some(mut pm) = new_user_process_manager() else {
        return false;
    };
    check_mmio_detach_unmaps_region(&mut pm, false)
        && check_mmio_detach_unmaps_region(&mut pm, true)
}

/// Number of pages in the region that `test_mmio_alloc_failure_unmaps_region()` attaches.
const TEST_MMIO_FAILURE_NPAGES: usize = 3;

/// Number of pages of the region that `test_mmio_alloc_failure_unmaps_region()` maps before the
/// failure that it injects.
const TEST_MMIO_FAILURE_PAGE: usize = 2;

///
/// # Description
///
/// Verifies that a failure to map an MMIO region midway while attaching it to a process unmaps the
/// pages of the region that were mapped before the failure. The region must not be attached to the
/// process, and it must return to the allocator.
///
/// The failure is injected once the first pages of the region are mapped, as if mapping the region
/// failed without rolling these pages back, which [`Vmem::map_mmio`] otherwise does.
///
/// # Returns
///
/// `true` if the failed attach leaves no page of the region mapped, otherwise `false`.
///
fn test_mmio_alloc_failure_unmaps_region() -> bool {
    const INJECTED_ERROR: ErrorCode = ErrorCode::OutOfMemory;

    let Some(mut pm) = new_user_process_manager() else {
        return false;
    };

    // Register the region in a local allocator, so that the platform regions are left untouched.
    // The pages of the region are never accessed.
    let tag: MmioTag = MmioTag::from_name("mmiofail");
    let mut ioaddresses: IoMemoryAllocator = IoMemoryAllocator::new();
    let registered: Result<(), Error> = PageAligned::from_address(VirtualAddress::new(
        ::config::microvm::DEFAULT_MICROVM_CTRL_BASE,
    ))
    .and_then(|base: PageAligned<VirtualAddress>| {
        TruncatedMemoryRegion::new_mmio(
            "mmio-failure-test",
            base,
            TEST_MMIO_FAILURE_NPAGES * ::arch::mem::PAGE_SIZE,
            AccessPermission::RDONLY,
            MmioCachePolicy::UNCACHEABLE,
        )
    })
    .and_then(|region: TruncatedMemoryRegion<VirtualAddress>| ioaddresses.register(tag, region));
    if let Err(error) = registered {
        error!("failed to register test mmio region (error={error:?})");
        return false;
    }
    let region: IoMemoryRegion = match ioaddresses.allocate(tag) {
        Ok(region) => region,
        Err(error) => {
            error!("failed to allocate test mmio region (error={error:?})");
            return false;
        },
    };

    // Map the first pages of the region, and then inject a failure. Record where the region is
    // mapped, and whether these pages are mapped by then, so that the checks below are meaningful.
    let mut mapped: Option<PageAligned<VirtualAddress>> = None;
    let mut mapped_before_failure: bool = false;
    let result: Result<(), Error> = ProcessManager::attach_mmio(
        pm.get_running_mut().state_mut(),
        region,
        |vmem: &mut Vmem,
         vaddr: PageAligned<VirtualAddress>,
         frame: FrameAddress,
         _npages: usize,
         perm: AccessPermission,
         cache_policy: MmioCachePolicy|
         -> Result<(), Error> {
            vmem.map_mmio(vaddr, frame, TEST_MMIO_FAILURE_PAGE, perm, cache_policy)?;
            mapped = Some(vaddr);
            mapped_before_failure =
                PageRange::new(vaddr, TEST_MMIO_FAILURE_PAGE * ::arch::mem::PAGE_SIZE).is_ok_and(
                    |mut pages: PageRange| {
                        pages.all(|page: PageAligned<VirtualAddress>| {
                            matches!(mmio_window_page(vmem, page), Ok(Some(_)))
                        })
                    },
                );
            Err(Error::new(INJECTED_ERROR, "injected mmio mapping failure"))
        },
    );

    let vaddr: PageAligned<VirtualAddress> = match (result, mapped) {
        (Err(error), Some(vaddr)) if error.code == INJECTED_ERROR => vaddr,
        (result, _) => {
            error!("attach did not report the injected failure (result={result:?})");
            return false;
        },
    };
    if !mapped_before_failure {
        error!("pages before the failure were not mapped");
        return false;
    }
    let pages: PageRange =
        match PageRange::new(vaddr, TEST_MMIO_FAILURE_NPAGES * ::arch::mem::PAGE_SIZE) {
            Ok(pages) => pages,
            Err(error) => {
                error!("failed to walk test mmio region (error={error:?})");
                return false;
            },
        };
    for page in pages {
        if !matches!(mmio_window_page(pm.get_running().state().vmem(), page), Ok(None)) {
            error!("mmio page is still mapped (vaddr={page:?})");
            return false;
        }
    }
    if pm.get_running().state().mmio_info(tag).is_some() {
        error!("mmio region is attached despite the failure");
        return false;
    }
    if let Err(error) = ioaddresses.allocate(tag) {
        error!("mmio region did not return to the allocator (error={error:?})");
        return false;
    }

    true
}

///
/// # Description
///
/// Attaches an MMIO region that a local allocator holds to the running process of a process
/// manager.
///
/// # Parameters
///
/// - `pm`: Process manager whose running process attaches the region.
/// - `ioaddresses`: Allocator that holds the region.
/// - `tag`: Tag of the region.
///
/// # Returns
///
/// Upon success, the address where the region is mapped in the MMIO window of the process is
/// returned. Upon failure, an error is returned instead.
///
fn attach_test_mmio(
    pm: &mut ProcessManager,
    ioaddresses: &mut IoMemoryAllocator,
    tag: MmioTag,
) -> Result<usize, Error> {
    let pid: ProcessIdentifier = pm.get_running().state().pid();
    pm.mmio_alloc(pid, ioaddresses.allocate(tag)?)?;
    Ok(pm.mmio_info(pid, tag)?.0.into_raw_value())
}

///
/// # Description
///
/// Verifies that the MMIO regions that a process attaches are mapped at the first range of its MMIO
/// window that is free and large enough, and that a region that is larger than the window is not
/// attached.
///
/// # Returns
///
/// `true` if the regions are placed as expected, otherwise `false`.
///
fn test_mmio_window_first_fit() -> bool {
    const PAGE_SIZE: usize = ::arch::mem::PAGE_SIZE;

    let Some(mut pm) = new_user_process_manager() else {
        return false;
    };
    let pid: ProcessIdentifier = pm.get_running().state().pid();

    // Register the regions in a local allocator, so that the platform regions are left untouched.
    // The pages of the regions are never accessed.
    let small: MmioTag = MmioTag::from_name("mmiofit1");
    let other: MmioTag = MmioTag::from_name("mmiofit2");
    let double: MmioTag = MmioTag::from_name("mmiofit3");
    let huge: MmioTag = MmioTag::from_name("mmiohuge");
    let mut ioaddresses: IoMemoryAllocator = IoMemoryAllocator::new();
    for (tag, base, size) in [
        (small, 0, PAGE_SIZE),
        (other, PAGE_SIZE, PAGE_SIZE),
        (double, 2 * PAGE_SIZE, 2 * PAGE_SIZE),
        (huge, 4 * PAGE_SIZE, USER_MMIO_SIZE + PAGE_SIZE),
    ] {
        let registered: Result<(), Error> = PageAligned::from_raw_value(base)
            .and_then(|base: PageAligned<VirtualAddress>| {
                TruncatedMemoryRegion::new_mmio(
                    "mmio-first-fit-test",
                    base,
                    size,
                    AccessPermission::RDONLY,
                    MmioCachePolicy::UNCACHEABLE,
                )
            })
            .and_then(|region: TruncatedMemoryRegion<VirtualAddress>| {
                ioaddresses.register(tag, region)
            });
        if let Err(error) = registered {
            error!("failed to register test mmio region (tag={tag:?}, error={error:?})");
            return false;
        }
    }

    // Attach `small` and `other`, free `small`, and attach `double`, which does not fit in the page
    // that `small` left, and `small` again, which does.
    for (tag, offset) in [(small, 0), (other, PAGE_SIZE)] {
        match attach_test_mmio(&mut pm, &mut ioaddresses, tag) {
            Ok(vaddr) if vaddr == USER_MMIO_BASE_RAW + offset => {},
            result => {
                error!("unexpected placement of {tag:?} (result={result:?})");
                return false;
            },
        }
    }
    if let Err(error) = pm.mmio_free(pid, small) {
        error!("failed to free test mmio region (error={error:?})");
        return false;
    }
    for (tag, offset) in [(double, 2 * PAGE_SIZE), (small, 0)] {
        match attach_test_mmio(&mut pm, &mut ioaddresses, tag) {
            Ok(vaddr) if vaddr == USER_MMIO_BASE_RAW + offset => {},
            result => {
                error!("unexpected placement of {tag:?} (result={result:?})");
                return false;
            },
        }
    }

    // A region that is larger than the window is not attached, and returns to the allocator.
    match attach_test_mmio(&mut pm, &mut ioaddresses, huge) {
        Err(error) if error.code == ErrorCode::OutOfMemory => {},
        result => {
            error!("a region larger than the mmio window was attached (result={result:?})");
            return false;
        },
    }
    if let Err(error) = ioaddresses.allocate(huge) {
        error!("mmio region did not return to the allocator (error={error:?})");
        return false;
    }

    true
}

//==================================================================================================
// Children CPU Time Tests
//==================================================================================================

///
/// # Description
///
/// Verifies that only a process with the [`Capability::ProcessManagement`] capability can add the
/// CPU time of a terminated child to a live process, that this time accumulates without wrapping
/// around, and that it is what the process reads as the CPU time of its terminated children.
///
/// # Returns
///
/// `true` if the CPU time of terminated children is added as expected, otherwise `false`.
///
fn test_add_children_cpu_time() -> bool {
    const CHILD_CPU_TIME_NS: u64 = 1_500_000_000;
    let Some(mut pm) = new_user_process_manager() else {
        return false;
    };
    let pid: ProcessIdentifier = pm.get_running().state().pid();

    match pm.add_children_cpu_time(pid, pid, CHILD_CPU_TIME_NS) {
        Err(error) if error.code == ErrorCode::PermissionDenied => {},
        result => {
            error!("unprivileged process added children CPU time (result={result:?})");
            return false;
        },
    }
    if pm.get_children_cpu_time_ns() != 0 {
        error!("denied request changed the CPU time of children");
        return false;
    }

    pm.get_running_mut()
        .state_mut()
        .set_capability(Capability::ProcessManagement);
    for expected in [CHILD_CPU_TIME_NS, 2 * CHILD_CPU_TIME_NS] {
        if let Err(error) = pm.add_children_cpu_time(pid, pid, CHILD_CPU_TIME_NS) {
            error!("failed to add children CPU time (error={error:?})");
            return false;
        }
        if pm.get_children_cpu_time_ns() != expected {
            error!("children CPU time did not accumulate (expected={expected})");
            return false;
        }
    }
    if pm.add_children_cpu_time(pid, pid, u64::MAX).is_err()
        || pm.get_children_cpu_time_ns() != u64::MAX
    {
        error!("children CPU time did not saturate");
        return false;
    }

    match pm.add_children_cpu_time(pid, ProcessIdentifier::from(FORKED_PID_RAW), 1) {
        Err(error) if error.code == ErrorCode::NoSuchProcess => {},
        result => {
            error!("children CPU time was added to a missing process (result={result:?})");
            return false;
        },
    }

    true
}

///
/// # Description
///
/// Verifies that the termination record of a process carries its own CPU time together with that
/// of the terminated children that it waited for, so that its parent accounts both when it waits
/// for the process.
///
/// # Returns
///
/// `true` if the termination record carries the CPU time of the process and of its children,
/// otherwise `false`.
///
fn test_termination_record_carries_children_cpu_time() -> bool {
    const CHILDREN_CPU_TIME_NS: u64 = 2_500_000_000;
    let Some(mut pm) = new_user_process_manager() else {
        return false;
    };
    let mut running: RunningProcess = pm.take_running();
    let pid: ProcessIdentifier = running.state().pid();
    running
        .state_mut()
        .add_children_cpu_time_ns(CHILDREN_CPU_TIME_NS);

    // The thread-termination record is dropped, so the process-termination record heads the queue.
    let (transition, _ctx) = match running.exit(ExitStatus::ok(), &mut |_pending| {}) {
        Err(transition) => transition,
        Ok(_) => {
            error!("single-threaded process did not transition to zombie state");
            return false;
        },
    };
    let zombie: ZombieProcess = pm.commit_zombie_process(transition);
    let expected: u64 = zombie
        .state()
        .cpu_time_ns()
        .saturating_add(CHILDREN_CPU_TIME_NS);
    let (zombie_threads, _state, _status) = zombie.bury();
    let (mut remaining, first) = zombie_threads.pop_front();
    let _ = first.harvest();
    while let Some(thread) = remaining.pop_front() {
        let _ = thread.harvest();
    }

    let Some((_sequence, message)) = pm.delivery.peek_lifecycle(pid) else {
        error!("process termination record was not queued");
        return false;
    };
    const INFO_SIZE: usize = ::core::mem::size_of::<ProcessTerminationInfo>();
    let mut bytes: [u8; INFO_SIZE] = [0; INFO_SIZE];
    bytes.copy_from_slice(&message.payload[..INFO_SIZE]);
    let info: ProcessTerminationInfo = ProcessTerminationInfo::from_ne_bytes(bytes);
    if message.message_type != MessageType::ProcessTerminationEvent
        || info.pid != pid
        || info.cpu_time_ns != expected
    {
        error!(
            "termination record does not carry the CPU time of children (cpu_time_ns={}, \
             expected={expected})",
            info.cpu_time_ns
        );
        return false;
    }

    true
}

//==================================================================================================
// Test Runner
//==================================================================================================

///
/// # Description
///
/// Runs all in-kernel unit tests for the process manager module.
///
/// # Returns
///
/// `true` if every process-manager test passes, otherwise `false`.
///
pub(in crate::pm::process) fn test() -> bool {
    let mut passed: bool = true;
    passed &= run_test!(test_intra_process_switch_resets_exhausted_quantum);
    passed &= run_test!(test_intra_process_switch_preserves_remaining_quantum);
    passed &= run_test!(test_cross_process_switch_resets_quantum);
    passed &= run_test!(test_create_process_reservation_failure_rolls_back);
    passed &= run_test!(test_duplicate_process_reservation_failure_rolls_back);
    passed &= run_test!(test_duplicate_process_ignores_messages_for_other_threads);
    passed &= run_test!(test_create_thread_reservation_failure_rolls_back);
    passed &= run_test!(test_execv_thread_reservation_failure_rolls_back);
    passed &= run_test!(test_reap_releases_execution_capacity_before_delivery);
    passed &= run_test!(test_stalled_consumer_backpressures_thread_creation_without_loss);
    passed &= run_test!(test_lifecycle_owner_is_settled_by_procd_spawn);
    passed &= run_test!(test_thread_creation_without_procd_is_not_backpressured);
    passed &= run_test!(test_zombie_transitions_produce_ordered_lifecycle_records);
    passed &= run_test!(test_exec_replacement_produces_thread_termination_only);
    passed &= run_test!(test_exec_replacement_inherits_signal_mask);
    passed &= run_test!(test_exec_replacement_preserves_pending_signals);
    passed &= run_test!(test_exec_replacement_discards_sync_objects);
    passed &= run_test!(test_retained_interruption_does_not_hide_signal_recipient);
    passed &= run_test!(test_caught_signal_finds_sleeping_recipient);
    passed &= run_test!(test_wakeup_searches_all_process_states);
    passed &= run_test!(test_caught_signal_preserves_ineligible_sleepers);
    passed &= run_test!(test_caught_signal_respects_pending_thread_target);
    passed &= run_test!(test_thread_kill_targets_live_sibling);
    passed &= run_test!(test_thread_kill_resumes_interrupted_target);
    passed &= run_test!(test_thread_kill_default_actions);
    passed &= run_test!(test_rendezvous_interrupts_sleeping_sibling);
    passed &= run_test!(test_sigaction_discards_pending_ignored_signals);
    passed &= run_test!(test_blocked_default_signals_stay_pending);
    passed &= run_test!(test_pending_default_signal_respects_target_masks);
    passed &= run_test!(test_blocked_job_control_discards_opposite_pending);
    passed &= run_test!(test_deliverable_continue_keeps_blocked_instance);
    passed &= run_test!(test_blocked_ignored_alarm_stays_pending);
    passed &= run_test!(test_timer_signals_apply_job_control);
    passed &= run_test!(test_timer_sigcont_precedes_stop_timers);
    passed &= run_test!(test_default_job_control_timers_keep_sleepers);
    passed &= run_test!(test_terminating_process_does_not_stop);
    passed &= run_test!(test_pending_sigkill_prevents_stop);
    passed &= run_test!(test_retained_interruption_does_not_hide_timer_recipient);
    passed &= run_test!(test_with_timers_expires_timers);
    passed &= run_test!(test_thread_timer_wakes_waiter);
    passed &= run_test!(test_awaited_signals_are_taken_lowest_first);
    passed &= run_test!(test_awaited_timer_signal_reports_value);
    passed &= run_test!(test_awaited_signal_wakes_waiter);
    passed &= run_test!(test_caught_signal_interrupts_late_wait);
    passed &= run_test!(test_left_signal_is_retargeted);
    passed &= run_test!(test_blocked_ignored_signals_stay_pending);
    passed &= run_test!(test_timer_signal_wakes_waiter);
    passed &= run_test!(test_kill_reports_sender);
    passed &= run_test!(test_sigqueue_reports_values);
    passed &= run_test!(test_cpu_time_timers_expire_on_cpu_time);
    passed &= run_test!(test_rendezvous_mask_reconciles_pending_defaults);
    passed &= super::signal::test();
    passed &= run_test!(test_ipc_precedes_newer_lifecycle);
    passed &= run_test!(test_lifecycle_precedes_newer_ipc_after_failed_wakeup);
    passed &= run_test!(test_other_thread_ipc_does_not_block_lifecycle);
    passed &= run_test!(test_lifecycle_fifo_and_eligibility);
    passed &= run_test!(test_lifecycle_delivery_is_transactional);
    passed &= run_test!(test_lifecycle_wakeup_request_can_be_rearmed);
    passed &= run_test!(test_capctl_allows_acquire_from_init_process);
    passed &= run_test!(test_capctl_allows_acquire_from_daemon_process);
    passed &= run_test!(test_capctl_denies_acquire_from_user_process);
    passed &= run_test!(test_capctl_allows_release_from_user_process);
    passed &= run_test!(test_host_signal_reaches_initial_process);
    passed &= run_test!(test_signal_termination_status_of_spawned_program);
    passed &= run_test!(test_mmio_detach_unmaps_region);
    passed &= run_test!(test_mmio_alloc_failure_unmaps_region);
    passed &= run_test!(test_mmio_window_first_fit);
    passed &= run_test!(test_add_children_cpu_time);
    passed &= run_test!(test_termination_record_carries_children_cpu_time);
    passed &= super::delivery::test();
    #[cfg(target_arch = "x86")]
    {
        passed &= run_test!(test_signal_kcall_result_split_join_preserves_bits);
    }
    passed
}
