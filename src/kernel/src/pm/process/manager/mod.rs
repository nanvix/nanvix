// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

mod r#unsafe;

mod delivery;

mod signal;

mod sigwait;

#[cfg(feature = "test")]
pub(crate) use delivery::new_test_delivery_sequence;
pub(crate) use delivery::DeliverySequence;
pub use signal::{
    SigReturnFailure,
    SignalDeliveryOutcome,
    SyncSignalOutcome,
};
#[cfg(feature = "test")]
pub(super) use test::test;

#[cfg(feature = "test")]
mod test;

//==================================================================================================
// Imports
//==================================================================================================

use self::delivery::{
    DeliveryBroker,
    LifecycleDisposal,
};
use crate::{
    event::EventOwnership,
    hal::{
        self,
        arch::ContextInformation,
        io::{
            AnyIoPort,
            IoMemoryRegion,
            IoPortWidth,
            MmioTag,
        },
        mem::{
            AccessPermission,
            Address,
            FrameAddress,
            MmioCachePolicy,
            PageAligned,
            UserAddress,
            VirtualAddress,
        },
        platform,
    },
    mm::{
        elf::Elf32Fhdr,
        kstack::KernelStack,
        ustack::UserStack,
        VirtMemoryManager,
        Vmem,
    },
    pm::{
        clock,
        process::{
            state::{
                signal::{
                    compute_blocked,
                    default_action,
                    user_signal_info,
                    DefaultAction,
                    KillOutcome,
                    SignalControl,
                    SignalDisposition,
                    UNBLOCKABLE,
                },
                AttachedMmio,
                InterruptedProcess,
                PendingProcessTermination,
                ProcessRef,
                ProcessRefMut,
                ProcessState,
                RunnableProcess,
                RunningProcess,
                SleepingProcess,
                ThreadStacks,
                ZombieProcess,
                ZombieProcessTransition,
            },
            HarvestedProcess,
            LifecycleCreationReservation,
            LifecycleTerminationCredit,
            ThreadLifecycleReservation,
            ThreadLifecycleTerminationCredit,
        },
        sync::{
            condvar::Condvar,
            mutex::{
                Mutex,
                MutexGuard,
            },
        },
        thread::{
            InterruptReason,
            PendingThreadTermination,
            ReadyThread,
            ThreadManager,
            ThreadRef,
            ThreadRefMut,
            ZombieThread,
        },
    },
};
use ::alloc::{
    boxed::Box,
    collections::{
        vec_deque::VecDeque,
        LinkedList,
    },
    vec::Vec,
};
use ::arch::{
    cpu::excp,
    mem::PAGE_SIZE,
};
use ::config::memory_layout::{
    USER_STACK_MIN_SIZE,
    USER_STACK_TOP_RAW,
};
use ::no_fail::no_fail;
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    event::{
        Event,
        ProcessCreationInfo,
        ProcessRole,
        ProcessTerminationInfo,
    },
    ipc::{
        Message,
        MessageReceiver,
    },
    mm::MemoryObjectIdentifier,
    pm::{
        Capability,
        ConditionAddress,
        MutexAddress,
        ProcessIdentifier,
        SigAction,
        SigInfo,
        SigQueueRequest,
        SigSet,
        ThreadCreateArgs,
        ThreadIdentifier,
        SIGKILL,
        SIGRTMIN,
        SIG_MAX,
        SI_ASYNCIO,
        SI_MESGQ,
        SI_QUEUE,
        SI_USER,
    },
    time::SystemTime,
    ExitStatus,
};
use ::type_safe::NonEmptyVecDeque;

//==================================================================================================
// Exports
//==================================================================================================

pub use self::r#unsafe::ExceptionGuard;

//==================================================================================================
// Sleep Error
//==================================================================================================

#[derive(Debug)]
pub enum SleepError {
    Interrupted(InterruptReason),
    Generic(Error),
}

//==================================================================================================
// Post Action
//==================================================================================================

///
/// # Description
///
/// Action the signal-posting primitive (`kill()`) must take after evaluating a posted signal's
/// disposition, once the borrow of the process manager has been released so the action can re-borrow
/// it.
///
enum PostAction {
    /// Nothing further to do (the signal was ignored or discarded).
    None,
    /// A blocked default action must remain pending.
    Pending,
    /// The signal's default action terminates the target.
    Terminate,
    /// A caught signal was posted: interrupt a blocked candidate thread so its blocking call reports
    /// `EINTR` (or restarts) and the handler is delivered at the return-to-user checkpoint.
    Interrupt,
    /// A job-control stop signal with the default disposition was posted: suspend the target
    /// process (`SIGSTOP`/`SIGTSTP`/`SIGTTIN`/`SIGTTOU`).
    Stop,
}

/// Location of a process containing a sleeping thread, valid until the process lists change.
enum SleepingThreadLocation {
    Running,
    Ready(usize),
    Suspended(usize),
    Interrupted(usize),
}

/// Region of a copy between user spaces that is not mapped (see
/// [`ProcessManager::vmcopy_user_to_user`]).
enum UnmappedRegion {
    /// A page of the source is not mapped.
    Source,
    /// A page of the destination is not mapped and writable.
    Destination,
}

//==================================================================================================
// Process Manager
//==================================================================================================

///
/// # Description
///
/// A type that represents the process manager.
///
pub struct ProcessManager {
    /// Is this platform interrupt capable?
    interrupt_capable: bool,
    /// Reason for the last interrupt.
    interrupt_reason: Option<InterruptReason>,
    /// Next process identifier.
    next_pid: ProcessIdentifier,
    /// Running process.
    running: Option<RunningProcess>,
    /// Ready processes.
    ready: LinkedList<RunnableProcess>,
    /// Suspended processes.
    suspended: LinkedList<SleepingProcess>,
    /// Interrupted processes.
    interrupted: LinkedList<InterruptedProcess>,
    /// Zombie processes.
    zombies: LinkedList<ZombieProcess>,
    /// Thread manager.
    tm: ThreadManager,
    /// Number of live processes (including the kernel process). A process slot is considered
    /// occupied from creation until the corresponding zombie is buried (popped off the zombie
    /// list). Used to enforce [`config::kernel::MAX_PROCESSES`].
    live_count: usize,
    /// Number of messages buffered (not yet consumed).
    number_buffered_messages: usize,
    /// Broker for ordered delivery-domain items.
    delivery: DeliveryBroker,
    /// Injects one process-creation preparation failure after lifecycle capacity is reserved.
    #[cfg(feature = "test")]
    fail_next_lifecycle_creation: bool,
    /// Injects one thread-creation preparation failure after lifecycle capacity is reserved.
    #[cfg(feature = "test")]
    fail_next_thread_lifecycle_creation: bool,
    /// Detached-thread zombies whose reaping was deferred because their
    /// `ContextInformation` was still needed by an in-progress context switch.
    deferred_reap: Vec<(ProcessIdentifier, ZombieThread)>,
    /// Address spaces of images replaced by `execv()` whose reclamation was deferred because the
    /// outgoing page directory was still the active one during the switch into the new image.
    /// Drained by [`Self::reap_deferred`] once the switch has loaded the new page directory.
    deferred_exec_vmem: Vec<Vmem>,
    /// Process identifiers of the system daemons the kernel spawned directly (procd, memd, and the
    /// like), recognized by program name at spawn time. Used to classify a process's
    /// [`ProcessRole`] authoritatively even when a daemon occupies a process identifier that another
    /// deployment would assign to the init workload — e.g. a deployment without a separate VFS
    /// daemon lets the workload take the VFS daemon's conventional identifier.
    ///
    /// Recording the name alongside each PID lets the kernel detect a duplicate spawn of the same
    /// daemon name (e.g. a misconfigured boot image, or a future spawn-by-name path): only the first
    /// process to claim a given name is classified as that daemon, so a later duplicate is treated as
    /// an init process rather than silently recorded as a daemon.
    ///
    /// Entries are never removed. This is sound only because process identifiers are never
    /// recycled: since the role also authorizes capability acquisition, a recycled daemon identifier
    /// would otherwise let an unrelated process inherit the daemon's authority.
    daemon_pids: Vec<(&'static str, ProcessIdentifier)>,
    /// Initial process: the first process that the kernel spawned that is not a system daemon, that
    /// is, the program of the boot image. It receives the signals of the host (see
    /// [`Self::signal_initial_process`]).
    initial_process: Option<ProcessIdentifier>,
}

/// A process built during the fallible phase of creation, held in a queue node that was allocated
/// there so the commit phase can install the termination credit and enqueue it without allocating.
struct PreparedProcess {
    node: LinkedList<RunnableProcess>,
}

impl PreparedProcess {
    ///
    /// # Description
    ///
    /// Moves a newly built process into its own queue node.
    ///
    /// # Parameters
    ///
    /// - `process`: Process to hold in the prepared queue node.
    ///
    /// # Returns
    ///
    /// A prepared process wrapping `process` in a single queue node.
    ///
    fn new(process: RunnableProcess) -> Self {
        let mut node: LinkedList<RunnableProcess> = LinkedList::new();
        node.push_back(process);
        Self { node }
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
    fn install_termination_credit(&mut self, credit: LifecycleTerminationCredit) {
        match self.node.front_mut() {
            Some(process) => process.install_termination_credit(credit),
            None => unreachable!("prepared process node is empty"),
        }
    }

    ///
    /// # Description
    ///
    /// Installs the capacity credit reserved for the prepared process's main thread termination.
    ///
    /// # Parameters
    ///
    /// - `credit`: Capacity credit to install in the prepared process's main thread.
    ///
    /// # Panics
    ///
    /// This function panics if the prepared process node is empty or the thread already owns a
    /// termination credit.
    ///
    fn install_thread_termination_credit(&mut self, credit: ThreadLifecycleTerminationCredit) {
        match self.node.front_mut() {
            Some(process) => process.install_thread_termination_credit(credit),
            None => unreachable!("prepared process node is empty"),
        }
    }

    ///
    /// # Description
    ///
    /// Appends this process to a queue of ready processes.
    ///
    /// # Parameters
    ///
    /// - `ready`: Queue of ready processes to append onto.
    ///
    fn enqueue(mut self, ready: &mut LinkedList<RunnableProcess>) {
        ready.append(&mut self.node);
    }
}

impl ProcessManager {
    ///
    /// # Description
    ///
    /// Initializes the process manager and preallocates lifecycle delivery capacity.
    ///
    /// # Parameters
    ///
    /// - `interrupt_capable`: Indicates whether the process manager is interrupt capable.
    /// - `kernel`: Kernel process.
    /// - `root`: Root virtual memory.
    /// - `tm`: Thread manager.
    ///
    /// # Returns
    ///
    /// Upon success, the initialized process manager is returned. Otherwise, an error is returned.
    ///
    /// # Errors
    ///
    /// This function returns an error if lifecycle delivery capacity cannot be preallocated.
    ///
    pub fn new(
        interrupt_capable: bool,
        kernel: ReadyThread,
        root: Vmem,
        tm: ThreadManager,
    ) -> Result<Self, Error> {
        let delivery: DeliveryBroker = DeliveryBroker::new()?;
        let kernel: RunnableProcess = RunnableProcess::new_kernel(
            ProcessIdentifier::KERNEL,
            ProcessIdentifier::KERNEL,
            kernel,
            root,
        );

        let (kernel, reason, _, _user_tda): (
            RunningProcess,
            Option<InterruptReason>,
            *mut ContextInformation,
            Option<VirtualAddress>,
        ) = kernel.run();
        debug_assert!(reason.is_none(), "kernel process should not be interrupted");

        Ok(Self {
            interrupt_capable,
            interrupt_reason: None,
            next_pid: ProcessIdentifier::from(1),
            ready: LinkedList::new(),
            suspended: LinkedList::new(),
            interrupted: LinkedList::new(),
            zombies: LinkedList::new(),
            running: Some(kernel),
            tm,
            live_count: 1,
            number_buffered_messages: 0,
            delivery,
            #[cfg(feature = "test")]
            fail_next_lifecycle_creation: false,
            #[cfg(feature = "test")]
            fail_next_thread_lifecycle_creation: false,
            deferred_reap: Vec::new(),
            deferred_exec_vmem: Vec::new(),
            daemon_pids: Vec::new(),
            initial_process: None,
        })
    }

    /// Classifies the [`ProcessRole`] of a process from its identifier and parent, using the set of
    /// daemon identifiers recorded at spawn time. A process the kernel spawned as a system daemon is
    /// always [`ProcessRole::Daemon`], regardless of the identifier it received; a non-daemon
    /// process spawned by the kernel is the init process; anything else was forked by a user
    /// process.
    fn classify_role(&self, pid: ProcessIdentifier, parent: ProcessIdentifier) -> ProcessRole {
        ProcessRole::classify(parent, self.daemon_pids.iter().any(|(_, p)| *p == pid))
    }

    ///
    /// # Description
    ///
    /// Determines whether a process with a given [`ProcessRole`] may acquire capabilities.
    ///
    /// The role derives only from state that the kernel fixes when it creates a process (its
    /// identifier, its parent, and the daemon identifiers recorded at spawn time), so a process
    /// cannot change its own role and therefore cannot authorize itself to acquire capabilities.
    ///
    /// # Parameters
    ///
    /// - `role`: Role of the process.
    ///
    /// # Returns
    ///
    /// `true` if a process with the given role may acquire capabilities, otherwise `false`.
    ///
    fn may_acquire_capabilities(role: ProcessRole) -> bool {
        match role {
            // The kernel spawns the init process and the system daemons directly from the boot
            // image, so they are trusted to acquire the capabilities they need. The kernel process
            // also classifies as the init process.
            ProcessRole::Init | ProcessRole::Daemon => true,
            // A process forked from a user process is never trusted to escalate its privileges.
            ProcessRole::User => false,
        }
    }

    ///
    /// # Description
    ///
    /// Runs fallible process-creation preparation while holding lifecycle capacity for the process
    /// creation, process termination, and main-thread termination records.
    ///
    /// If preparation fails, this function releases the reservation before returning the error.
    /// Sequence allocation is deferred until the caller commits the prepared process.
    ///
    /// `prepare` owns the cleanup of everything it allocates. In particular, no fallible step may
    /// be added after the new user image is built unless it also reclaims that image's user frames,
    /// which dropping a [`Vmem`] does not do.
    ///
    /// # Parameters
    ///
    /// - `prepare`: Fallible process preparation to run while capacity is reserved.
    ///
    /// # Returns
    ///
    /// Upon success, the process and thread reservations and prepared value are returned.
    /// Otherwise, an error is returned instead.
    ///
    /// # Errors
    ///
    /// This function returns an error if lifecycle capacity cannot be reserved or if `prepare`
    /// fails.
    ///
    /// # Panics
    ///
    /// This function panics if lifecycle delivery was already disposed.
    ///
    fn prepare_lifecycle_creation<T, F>(
        &mut self,
        prepare: F,
    ) -> Result<(LifecycleCreationReservation, ThreadLifecycleReservation, T), Error>
    where
        F: FnOnce(&mut Self) -> Result<T, Error>,
    {
        let reservation: LifecycleCreationReservation = self.delivery.try_reserve_creation()?;
        let thread_reservation: ThreadLifecycleReservation =
            match self.delivery.try_reserve_thread_creation() {
                Ok(reservation) => reservation,
                Err(error) => {
                    self.delivery.cancel_creation(reservation);
                    return Err(error);
                },
            };
        match prepare(self) {
            Ok(prepared) => Ok((reservation, thread_reservation, prepared)),
            Err(error) => {
                self.delivery.cancel_thread_creation(thread_reservation);
                self.delivery.cancel_creation(reservation);
                Err(error)
            },
        }
    }

    ///
    /// # Description
    ///
    /// Runs fallible thread preparation while holding its termination-record capacity.
    ///
    /// # Parameters
    ///
    /// - `prepare`: Fallible thread preparation to run while capacity is reserved.
    ///
    /// # Returns
    ///
    /// Upon success, the thread reservation and prepared value are returned. Otherwise, an error
    /// is returned instead.
    ///
    /// # Errors
    ///
    /// This function returns an error if thread lifecycle capacity cannot be reserved, a test
    /// failure is injected, or `prepare` fails.
    ///
    /// # Panics
    ///
    /// This function panics if lifecycle delivery was already disposed.
    ///
    fn prepare_thread_lifecycle_creation<T, F>(
        &mut self,
        prepare: F,
    ) -> Result<(ThreadLifecycleReservation, T), Error>
    where
        F: FnOnce(&mut Self) -> Result<T, Error>,
    {
        let reservation: ThreadLifecycleReservation =
            self.delivery.try_reserve_thread_creation()?;
        #[cfg(feature = "test")]
        if core::mem::take(&mut self.fail_next_thread_lifecycle_creation) {
            self.delivery.cancel_thread_creation(reservation);
            return Err(Error::new(
                ErrorCode::OutOfMemory,
                "injected thread lifecycle creation failure",
            ));
        }
        match prepare(self) {
            Ok(prepared) => Ok((reservation, prepared)),
            Err(error) => {
                self.delivery.cancel_thread_creation(reservation);
                Err(error)
            },
        }
    }

    ///
    /// # Description
    ///
    /// Fails once after process creation has reserved lifecycle capacity and identifiers. Compiles
    /// to a no-op outside test builds.
    ///
    /// # Returns
    ///
    /// Upon success, empty is returned. Otherwise, an error is returned instead.
    ///
    /// # Errors
    ///
    /// This function returns an [`ErrorCode::OutOfMemory`] error when a failure has been injected.
    ///
    fn check_lifecycle_creation_injection(&mut self) -> Result<(), Error> {
        #[cfg(feature = "test")]
        if core::mem::take(&mut self.fail_next_lifecycle_creation) {
            return Err(Error::new(ErrorCode::OutOfMemory, "injected lifecycle creation failure"));
        }
        Ok(())
    }

    ///
    /// # Description
    ///
    /// Creates a new thread in the calling process.
    ///
    /// # Parameters
    ///
    /// - `pm`: Handler to the process manager.
    /// - `mm`: Handler to the virtual memory manager.
    /// - `user_stack`: User stack to use for the new thread.
    /// - `user_fn`: User function to execute in the new thread.
    /// - `arg0`: First argument to pass to the user function.
    /// - `arg1`: Second argument to pass to the user function.
    /// - `enable_interrupts`: Whether to enable interrupts in the new thread.
    ///
    /// # Returns
    ///
    /// On successful completion, this function returns the thread identifier of the newly created
    /// thread.  On failure, it returns an error object that provides details about the failure.
    ///
    /// # Safety Notes
    ///
    /// - `user_stack_base` refers to a memory region that lies within the user address space, it is
    ///   writable.
    /// - `user_stack_size` is a multiple of `PAGE_SIZE`.
    /// - `user_fn` lies within the user address space and points to an executable memory region.
    ///
    fn forge_user_context(
        mm: &mut VirtMemoryManager,
        vmem: &mut Vmem,
        args: &ThreadCreateArgs,
        enable_interrupts: bool,
    ) -> Result<(KernelStack, ContextInformation), Error> {
        trace!("args={args:?}, enable_interrupts={enable_interrupts:?}",);

        unsafe extern "C" {
            pub fn __leave_kernel_to_user_mode();
        }

        // Assert pre-conditions (these should have been checked by the caller).
        debug_assert!(UserAddress::from_region(args.user_stack_base, args.user_stack_size).is_ok());
        debug_assert!(UserAddress::new(args.user_fn).is_ok());

        let kernel_func: VirtualAddress =
            VirtualAddress::from_raw_value(__leave_kernel_to_user_mode as *const () as usize);

        // Alloc kernel pages for the kernel stack. If we fail beyond this point, `kernel_stack`
        // gets dropped as soon as we exit this scope and underlying pages are released.
        let kernel_stack: KernelStack = KernelStack::new(mm)?;

        let cr3: usize = vmem.cr3_value()?;
        let esp: usize = unsafe {
            hal::arch::forge_user_stack(
                kernel_stack.top().into_raw_value() as *mut u8,
                args.user_stack_base.into_raw_value() + args.user_stack_size,
                args.user_fn.into_raw_value(),
                args.user_fn_arg0,
                args.user_fn_arg1,
                kernel_func.into_raw_value(),
                enable_interrupts,
            )
        } as usize;
        let esp0: usize = kernel_stack.top().into_raw_value();

        trace!("cr3={:#x}, esp={:#x}, ebp={:#x}", cr3, esp, esp0);
        let context: ContextInformation = ContextInformation::new(cr3, esp, esp0);

        Ok((kernel_stack, context))
    }

    ///
    /// # Description
    ///
    /// Creates a new thread in the running process.
    ///
    /// # Parameters
    ///
    /// - `mm`: Memory manager to use.
    /// - `pid`: Process identifier.
    /// - `thread_create_args`: Arguments for the thread creation.
    ///
    /// # Returns
    ///
    /// Upon successful completion, the thread identifier of the new thread is returned.
    /// Otherwise, an error is returned instead.
    ///
    /// # Errors
    ///
    /// This function returns an error if lifecycle capacity or a thread identifier cannot be
    /// reserved, or if the thread execution context cannot be prepared.
    ///
    /// # Panics
    ///
    /// This function panics in debug builds if `thread_create_args.user_fn` is not a user address
    /// or `pid` does not identify the running process. It also panics if lifecycle delivery was
    /// disposed or a committed thread already owns a termination credit.
    ///
    pub fn create_thread(
        &mut self,
        mm: &mut VirtMemoryManager,
        pid: ProcessIdentifier,
        thread_create_args: &ThreadCreateArgs,
    ) -> Result<ThreadIdentifier, Error> {
        trace!("pid={pid:?}, thread_create_args={thread_create_args:?}");

        // Assert pre-conditions (these should have been checked by the caller).
        debug_assert!(UserAddress::new(thread_create_args.user_fn).is_ok());
        debug_assert!(
            self.get_running().state().pid() == pid,
            "create_thread: pid must match the running process"
        );

        let (reservation, (tid, next_tid, kernel_stack, context, inherited_blocked)): (
            ThreadLifecycleReservation,
            (ThreadIdentifier, ThreadIdentifier, KernelStack, ContextInformation, SigSet),
        ) = self.prepare_thread_lifecycle_creation(|manager| {
            // Reserve the next thread identifier early, before any resource allocation. Reap
            // pending zombies on demand if the system-wide thread cap has been reached.
            let (tid, next_tid): (ThreadIdentifier, ThreadIdentifier) =
                manager.try_next_tid_reaping(mm)?;
            // Make room for the stack of the thread, whose pages are mapped on demand.
            manager
                .get_running_mut()
                .state_mut()
                .stacks_mut()
                .try_reserve()?;
            let enable_interrupts: bool = manager.interrupt_capable;
            let (kernel_stack, context): (KernelStack, ContextInformation) =
                Self::forge_user_context(
                    mm,
                    manager.get_running_mut().state_mut().vmem_mut(),
                    thread_create_args,
                    enable_interrupts,
                )?;
            let inherited_blocked: SigSet = manager
                .get_running_mut()
                .running_mut()
                .thread_state()
                .blocked();
            Ok((tid, next_tid, kernel_stack, context, inherited_blocked))
        })?;

        Ok(no_fail!(ThreadIdentifier, {
            // Create a new thread.
            let mut ready_thread: ReadyThread = self.tm.create_thread(
                tid,
                Some(kernel_stack),
                None,
                thread_create_args.user_tda,
                context,
            );
            let termination_credit: ThreadLifecycleTerminationCredit =
                self.delivery.commit_thread_creation(reservation);
            ready_thread
                .thread_state_mut()
                .install_termination_credit(termination_credit);
            ready_thread
                .thread_state_mut()
                .set_blocked(inherited_blocked);

            // Commit the next thread identifier now that all fallible operations have succeeded.
            self.tm.commit_next_tid(next_tid);

            // Add the new thread to the running process, whose stacks now include the one of the
            // thread.
            let tid: ThreadIdentifier = ready_thread.id();
            let process: &mut RunningProcess = self.get_running_mut();
            process.state_mut().stacks_mut().insert(
                tid,
                thread_create_args.user_stack_base,
                thread_create_args.user_stack_size,
            );
            process.add_thread(ready_thread);

            Ok(tid)
        }))
    }

    ///
    /// # Description
    ///
    /// Sets the base address for the user-space thread data area of a thread.
    ///
    /// # Parameters
    ///
    /// - `pid`: The identifier of the process containing the thread.
    /// - `tid`: The identifier of the thread whose thread data area pointer is to be set.
    /// - `user_tda`: Optional thread data area pointer to set.
    ///
    /// # Return Values
    ///
    /// Upon successful completion, this function return empty. Upon failure, this function returns
    /// an error.
    ///
    /// # Errors
    ///
    /// This function fails with the following error codes:
    ///
    /// - [`ErrorCode::NoSuchEntry`]: The specified process or thread does not exist.
    ///
    pub fn set_thread_data_area(
        &mut self,
        pid: ProcessIdentifier,
        tid: ThreadIdentifier,
        user_tda: Option<VirtualAddress>,
    ) -> Result<(), Error> {
        // Search for the process across all states.
        let mut process: ProcessRefMut = self.find_process_mut(pid)?;

        // Search for the thread and set its data area.
        match process.find_thread_mut(tid) {
            Some(ThreadRefMut::Sleeping(thread)) => {
                thread.set_thread_data_area(user_tda);
                Ok(())
            },
            Some(ThreadRefMut::Running(thread)) => {
                thread.set_thread_data_area(user_tda);
                Ok(())
            },
            _ => {
                let reason: &str = "thread not found";
                error!("{reason} (tid={tid:?}, pid={pid:?}, user_tda={user_tda:?})");
                Err(Error::new(ErrorCode::NoSuchEntry, reason))
            },
        }
    }

    ///
    /// # Description
    ///
    /// Gets the based address for the user-space thread data area of a thread.
    ///
    /// # Parameters
    ///
    /// - `pid`: The identifier of the process containing the thread.
    /// - `tid`: The identifier of the thread whose thread data area pointer is to be retrieved.
    ///
    /// # Return Values
    ///
    /// Upon successful completion, this function returns the based-address for the user-space
    /// thread data area of the specified thread. Upon failure, this function returns an error.
    ///
    /// # Errors
    ///
    /// This function fails with the following error codes:
    ///
    /// - [`ErrorCode::NoSuchEntry`]: The specified process or thread does not exist.
    ///
    pub fn get_thread_data_area(
        &self,
        pid: ProcessIdentifier,
        tid: ThreadIdentifier,
    ) -> Result<Option<VirtualAddress>, Error> {
        // Search for the process across all states.
        let process: ProcessRef = self.find_process(pid)?;

        // Search for the thread and get its data area.
        match process.find_thread(tid) {
            Some(ThreadRef::Sleeping(thread)) => Ok(thread.get_thread_data_area()),
            Some(ThreadRef::Running(thread)) => Ok(thread.get_thread_data_area()),
            _ => {
                let reason: &str = "thread not found";
                error!("{reason} (tid={tid:?}, pid={pid:?})");
                Err(Error::new(ErrorCode::NoSuchEntry, reason))
            },
        }
    }

    ///
    /// # Description
    ///
    /// Returns the CPU time consumed by the running process and by its running thread, up to now.
    ///
    /// # Returns
    ///
    /// A tuple with the CPU time of the process and of the thread, in nanoseconds.
    ///
    pub fn get_cpu_times_ns(&mut self) -> (u64, u64) {
        self.get_running_mut().cpu_times_ns()
    }

    ///
    /// # Description
    ///
    /// Returns the CPU time of the terminated children that the running process waited for.
    ///
    /// # Returns
    ///
    /// The CPU time of the terminated children that the running process waited for, including that
    /// of the terminated children that they waited for, in nanoseconds.
    ///
    pub fn get_children_cpu_time_ns(&self) -> u64 {
        self.get_running().state().children_cpu_time_ns()
    }

    ///
    /// # Description
    ///
    /// Adds the CPU time of a terminated child to the CPU time of the terminated children of the
    /// process that waited for it, on behalf of a calling process. The process-manager daemon, which
    /// implements `waitpid()`, does so when it reaps the child.
    ///
    /// # Parameters
    ///
    /// - `caller`: Identifier of the calling process.
    /// - `pid`: Identifier of the process that waited for the child.
    /// - `cpu_time_ns`: CPU time of the child, including that of the terminated children that it
    ///   waited for, in nanoseconds.
    ///
    /// # Returns
    ///
    /// Upon success, empty is returned. Upon failure, an error is returned instead.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::PermissionDenied`]: `caller` does not have the
    ///   [`Capability::ProcessManagement`] capability.
    /// - [`ErrorCode::NoSuchProcess`]: no live process has identifier `pid`.
    ///
    pub fn add_children_cpu_time(
        &mut self,
        caller: ProcessIdentifier,
        pid: ProcessIdentifier,
        cpu_time_ns: u64,
    ) -> Result<(), Error> {
        if !self.has_capability(caller, Capability::ProcessManagement)? {
            let reason: &str = "process does not have process management capability";
            error!("{reason} (caller={caller:?})");
            return Err(Error::new(ErrorCode::PermissionDenied, reason));
        }

        match self.find_process_mut(pid)? {
            // The termination record of a zombie already carries its final CPU time.
            ProcessRefMut::Zombie(_) => {
                let reason: &str = "process has terminated";
                error!("{reason} (pid={pid:?})");
                Err(Error::new(ErrorCode::NoSuchProcess, reason))
            },
            mut process => {
                process.state_mut().add_children_cpu_time_ns(cpu_time_ns);
                Ok(())
            },
        }
    }

    ///
    /// # Description
    ///
    /// Gets and/or sets the disposition of a signal for a target process.
    ///
    /// The previous disposition is always captured (for the `oldact` return) before the new
    /// disposition, if any, is installed. Newly ignored signals are discarded from all pending
    /// sets, even while blocked. Other pending signals are re-evaluated at delivery checkpoints.
    ///
    /// # Parameters
    ///
    /// - `pid`: Identifier of the process whose disposition is to be changed.
    /// - `signum`: The signal number (1-based).
    /// - `new`: The disposition to install, or [`None`] to leave the disposition unchanged.
    ///
    /// # Returns
    ///
    /// Upon success, the previous disposition rendered as a [`SigAction`] is returned. Upon
    /// failure, an error is returned instead.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::NoSuchProcess`]: The specified process does not exist.
    /// - [`ErrorCode::InvalidArgument`]: The signal number is out of range.
    ///
    pub fn sigaction(
        &mut self,
        pid: ProcessIdentifier,
        signum: usize,
        new: Option<SignalDisposition>,
    ) -> Result<SigAction, Error> {
        let (old, pending): (SigAction, bool) = {
            let mut process: ProcessRefMut = self.find_process_mut(pid)?;
            let signals: &mut SignalControl = process.state_mut().signals_mut();
            let old: SigAction = match signals.disposition(signum) {
                Some(disposition) => disposition.to_sigaction(),
                None => {
                    let reason: &str = "invalid signal number";
                    error!("{reason} (pid={pid:?}, signum={signum})");
                    return Err(Error::new(ErrorCode::InvalidArgument, reason));
                },
            };
            let mut pending: bool = false;
            if let Some(disposition) = new {
                let ignored: bool = disposition.is_ignored(signum);
                if signals.set_disposition(signum, disposition).is_none() {
                    let reason: &str = "invalid signal number";
                    error!("{reason} (pid={pid:?}, signum={signum})");
                    return Err(Error::new(ErrorCode::InvalidArgument, reason));
                }
                if ignored {
                    process.discard_pending(signum);
                } else {
                    let bit: SigSet = 1u64 << (signum - 1);
                    pending = (signals.pending() & bit) != 0;
                    process.for_each_live_thread_mut(|mut thread| {
                        pending |= (thread.thread_state_mut().pending() & bit) != 0;
                    });
                }
            }
            (old, pending)
        };
        if pending {
            self.interrupt_signal_candidate(pid, signum);
        }
        Ok(old)
    }

    ///
    /// # Description
    ///
    /// Gets and/or modifies the blocked-signal mask of the calling thread.
    ///
    /// The previous mask is always captured (for the `oldset` return) before the new mask, if any,
    /// is installed. Signals that can never be blocked (`SIGKILL`/`SIGSTOP`) are silently cleared
    /// from the resulting mask.
    /// Pending signals, including default actions, are re-evaluated at the return-to-user boundary.
    ///
    /// # Parameters
    ///
    /// - `tid`: Identifier of the calling thread.
    /// - `how`: One of `SIG_BLOCK`, `SIG_UNBLOCK`, or `SIG_SETMASK` (only consulted when `set` is
    ///   provided).
    /// - `set`: The signals to apply per `how`, or [`None`] to leave the mask unchanged.
    ///
    /// # Returns
    ///
    /// Upon success, the previous blocked-signal mask is returned. Upon failure, an error is
    /// returned instead.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::NoSuchEntry`]: The specified thread does not exist.
    /// - [`ErrorCode::InvalidArgument`]: `how` is not a recognized value.
    ///
    pub fn sigprocmask(
        &mut self,
        tid: ThreadIdentifier,
        how: i32,
        set: Option<SigSet>,
    ) -> Result<SigSet, Error> {
        // Search for the calling thread across all states.
        let mut thread: ThreadRefMut = self.find_thread_mut(tid)?;
        let state = thread.thread_state_mut();

        // Capture the previous mask for the `oldset` return before applying any change.
        let old: SigSet = state.blocked();

        // Apply the requested change to the per-thread blocked mask, if one was requested.
        if let Some(set) = set {
            match compute_blocked(how, old, set) {
                Some(next) => state.set_blocked(next),
                None => {
                    let reason: &str = "invalid sigprocmask how";
                    error!("{reason} (tid={tid:?}, how={how})");
                    return Err(Error::new(ErrorCode::InvalidArgument, reason));
                },
            }
        }

        Ok(old)
    }

    ///
    /// # Description
    ///
    /// Returns the signals pending on the calling process or thread that are blocked from delivery
    /// to the calling thread, as reported by `sigpending()`.
    ///
    /// # Parameters
    ///
    /// - `pid`: Identifier of the calling process.
    /// - `tid`: Identifier of the calling thread.
    ///
    /// # Returns
    ///
    /// Upon success, the pending-but-blocked signal set. Upon failure, an error is returned.
    ///
    pub fn sigpending(
        &mut self,
        pid: ProcessIdentifier,
        tid: ThreadIdentifier,
    ) -> Result<SigSet, Error> {
        let (blocked, thread_pending): (SigSet, SigSet) = {
            let mut thread: ThreadRefMut = self.find_thread_mut(tid)?;
            let state = thread.thread_state_mut();
            (state.blocked(), state.pending())
        };
        let pending: SigSet = self
            .find_process_mut(pid)?
            .state_mut()
            .signals_mut()
            .pending();
        Ok((pending | thread_pending) & blocked)
    }

    ///
    /// # Description
    ///
    /// Atomically installs the temporary blocked-signal mask for a `sigsuspend()` and records the
    /// mask to reinstate once the call completes.
    ///
    /// The previous mask is transferred to the interrupting signal's frame so that `sigreturn()`
    /// restores it after that handler runs, independently of any nested handlers or suspensions.
    /// This matches the POSIX requirement that `sigsuspend()` leave the mask unchanged on return.
    /// Signals that can never be blocked (`SIGKILL`/`SIGSTOP`) are cleared from the installed mask.
    /// The caller must evaluate pending default actions and caught signals under the temporary mask
    /// before sleeping.
    ///
    /// # Parameters
    ///
    /// - `tid`: Identifier of the calling thread.
    /// - `mask`: The temporary mask to install for the duration of the suspension.
    ///
    /// # Returns
    ///
    /// Upon success, empty is returned. Upon failure, an error is returned instead.
    ///
    pub fn install_sigsuspend_mask(
        &mut self,
        pid: ProcessIdentifier,
        tid: ThreadIdentifier,
        mask: SigSet,
    ) -> Result<(), Error> {
        self.find_process(pid)?;

        let installed: SigSet = mask & !UNBLOCKABLE;
        let mut thread: ThreadRefMut = self.find_thread_mut(tid)?;
        let state = thread.thread_state_mut();
        let previous: SigSet = state.blocked();
        state.set_saved_blocked(Some(previous));
        state.set_blocked(installed);

        Ok(())
    }

    /// Reports whether a caught signal is pending and unblocked for the specified thread.
    pub fn has_pending_caught_signal(
        &mut self,
        pid: ProcessIdentifier,
        tid: ThreadIdentifier,
    ) -> Result<bool, Error> {
        let (blocked, thread_pending): (SigSet, SigSet) = {
            let mut thread: ThreadRefMut = self.find_thread_mut(tid)?;
            let state = thread.thread_state_mut();
            (state.blocked(), state.pending())
        };
        let process: ProcessRef = self.find_process(pid)?;
        let signals: &SignalControl = process.state().signals();
        let mut deliverable: SigSet = (signals.pending() | thread_pending) & !blocked;
        while deliverable != 0 {
            let signum: usize = (deliverable.trailing_zeros() as usize) + 1;
            if let Some(SignalDisposition::Handler(_)) = signals.disposition(signum) {
                return Ok(true);
            }
            deliverable &= deliverable - 1;
        }

        Ok(false)
    }

    ///
    /// # Description
    ///
    /// Restores a caller's blocked-signal mask before waiting, and reports whether a caught or fatal
    /// pending signal became deliverable. Rendezvous callers must register their transfer first.
    /// Pending default stops are applied without interrupting the wait.
    ///
    /// # Parameters
    ///
    /// - `pid`: Identifier of the calling process.
    /// - `tid`: Identifier of the calling thread.
    /// - `mask`: Blocked-signal mask to restore.
    ///
    /// # Returns
    ///
    /// Upon success, `true` is returned when a caught or fatal pending signal is deliverable under the
    /// restored mask. Otherwise, `false` is returned.
    ///
    /// # Errors
    ///
    /// This function returns an error if the process or thread does not exist.
    ///
    pub fn restore_wait_signal_mask(
        &mut self,
        pid: ProcessIdentifier,
        tid: ThreadIdentifier,
        mask: SigSet,
    ) -> Result<bool, Error> {
        self.find_process(pid)?;

        let installed: SigSet = mask & !UNBLOCKABLE;
        let mut thread_pending: SigSet = {
            let mut thread: ThreadRefMut = self.find_thread_mut(tid)?;
            let state = thread.thread_state_mut();
            state.set_blocked(installed);
            state.pending()
        };
        {
            let mut process: ProcessRefMut = self.find_process_mut(pid)?;
            while let Some((signum, action)) =
                process.next_pending_default(tid, installed, thread_pending)
            {
                if matches!(action, DefaultAction::Terminate | DefaultAction::Core) {
                    // Leave the fatal signal pending for the return-to-user checkpoint after the
                    // rendezvous caller removes its registered request.
                    return Ok(true);
                }
                thread_pending &= !(1u64 << (signum - 1));
                process.state_mut().signals_mut().clear_pending(signum);
                if let Some(mut thread) = process.find_thread_mut(tid) {
                    thread.thread_state_mut().clear_pending(signum);
                }
                if action == DefaultAction::Stop {
                    process.state_mut().set_stopped(true);
                }
            }
        }
        self.has_pending_caught_signal(pid, tid)
    }

    ///
    /// # Description
    ///
    /// Reinstates the blocked-signal mask that [`Self::install_sigsuspend_mask`] saved, undoing a
    /// `sigsuspend()` that is unwinding without delivering a handler.
    ///
    /// On the normal path, `sigsuspend()` leaves mask restoration to `sigreturn()` once the
    /// interrupting handler returns. When the call instead fails before any handler runs,
    /// `sigreturn()` never executes, so this restores the saved mask directly to honor the POSIX
    /// requirement that `sigsuspend()` leave the mask unchanged on return (even on failure). It is a
    /// no-op when no mask was saved.
    ///
    /// # Parameters
    ///
    /// - `tid`: Identifier of the calling thread.
    ///
    /// # Returns
    ///
    /// Upon success, empty is returned. Upon failure, an error is returned instead.
    ///
    pub fn restore_sigsuspend_mask(&mut self, tid: ThreadIdentifier) -> Result<(), Error> {
        let mut thread: ThreadRefMut = self.find_thread_mut(tid)?;
        let state = thread.thread_state_mut();
        if let Some(saved) = state.take_saved_blocked() {
            state.set_blocked(saved & !UNBLOCKABLE);
        }
        Ok(())
    }

    ///
    /// # Description
    ///
    /// Posts a signal to a target process and evaluates its delivery.
    ///
    /// A process may always signal itself; posting to another process requires the
    /// [`Capability::ProcessManagement`] capability, so an unprivileged process cannot post
    /// arbitrary signals to others by calling the kernel directly (cross-process policy is the
    /// province of the process-manager daemon). A `signum` of zero performs only the
    /// permission/existence check (the POSIX null-signal probe).
    ///
    /// Signals whose effective action terminates the process reuse the existing termination paths:
    /// the cross-process `terminate()` path for a non-running target, or the caller's own `exit()`
    /// for a self-directed fatal signal (reported back as [`KillOutcome::TerminateSelf`] because
    /// `exit()` performs a context switch and must run outside the process manager). `SIGKILL` is
    /// unconditional and bypasses disposition and mask checks. A caught (handler) signal is posted
    /// and a candidate thread is woken so that delivery is evaluated at its return-to-user
    /// checkpoint. Any other blockable signal, even an ignored one, stays pending while every live
    /// thread blocks it, and takes its action once a thread permits delivery. A thread that waits
    /// for the signal in `sigtimedwait()` is woken instead, to take it, whatever its action. A stop
    /// signal is discarded if the process is already terminating, so that it finishes its exit.
    ///
    /// A process that signals itself is reported as the sender of the signal (`SI_USER`). A
    /// privileged process that signals another one posts the signal without information: the
    /// process-manager daemon relays the signals of other processes with [`Self::sigqueue`], which
    /// records their senders.
    ///
    /// # Parameters
    ///
    /// - `caller`: Identifier of the calling process.
    /// - `target`: Identifier of the process to signal.
    /// - `signum`: Signal number to post, or zero for the null-signal probe.
    ///
    /// # Returns
    ///
    /// Upon success, a [`KillOutcome`] describing the remaining work for the kernel-call handler.
    /// Upon failure, an error is returned instead.
    ///
    pub fn kill(
        &mut self,
        caller: ProcessIdentifier,
        target: ProcessIdentifier,
        signum: usize,
    ) -> Result<KillOutcome, Error> {
        trace!("caller={caller:?}, target={target:?}, signum={signum}");
        self.check_signal_permission(caller, target, caller)?;
        let info: Option<SigInfo> =
            (target == caller).then(|| user_signal_info(signum, Some(caller)));
        self.post_signal(caller, target, None, signum, info, false)
    }

    ///
    /// # Description
    ///
    /// Posts a signal with information to a target process (`sigqueue()`), as [`Self::kill`] does.
    /// The receiver reports the origin of the signal, its value, and its sender.
    ///
    /// A process may signal itself on its own behalf; signaling another process, or on behalf of
    /// another sender, requires the [`Capability::ProcessManagement`] capability, which the
    /// process-manager daemon holds to relay the `kill()` and `sigqueue()` of other processes. An
    /// instance of a realtime signal of another origin than `SI_USER` must be queued: it fails if
    /// the queue of the target is full, whereas a relayed `kill()` then posts the signal without
    /// information.
    ///
    /// # Parameters
    ///
    /// - `caller`: Identifier of the calling process.
    /// - `request`: The signal to post, with its target, sender, origin and value.
    ///
    /// # Returns
    ///
    /// Upon success, a [`KillOutcome`] describing the remaining work for the kernel-call handler.
    /// Upon failure, an error is returned instead.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::InvalidArgument`] for an invalid signal number or origin.
    /// - [`ErrorCode::PermissionDenied`] if the caller may not signal the target or on behalf of the
    ///   sender.
    /// - [`ErrorCode::TryAgain`] if an instance that must be queued cannot be.
    ///
    pub fn sigqueue(
        &mut self,
        caller: ProcessIdentifier,
        request: &SigQueueRequest,
    ) -> Result<KillOutcome, Error> {
        trace!("caller={caller:?}, request={request:?}");
        if !matches!(request.code, SI_USER | SI_QUEUE | SI_MESGQ | SI_ASYNCIO) {
            let reason: &str = "invalid signal origin";
            error!("{reason} (code={})", request.code);
            return Err(Error::new(ErrorCode::InvalidArgument, reason));
        }
        self.check_signal_permission(caller, request.target, request.sender)?;
        let signum: usize = request.signo as usize;
        let info: SigInfo = SigInfo {
            signo: request.signo,
            code: request.code,
            value: request.value as u64,
            pid: request.sender.into(),
            uid: 0,
        };
        let must_queue: bool = request.code != SI_USER;
        self.post_signal(caller, request.target, None, signum, Some(info), must_queue)
    }

    /// Checks that a process may post a signal to a target on behalf of a sender: a process may
    /// always signal itself on its own behalf, while anything else is privileged.
    fn check_signal_permission(
        &self,
        caller: ProcessIdentifier,
        target: ProcessIdentifier,
        sender: ProcessIdentifier,
    ) -> Result<(), Error> {
        if (target != caller || sender != caller)
            && !self.has_capability(caller, Capability::ProcessManagement)?
        {
            let reason: &str = "process does not have process management capability";
            error!("{reason} (caller={caller:?}, target={target:?}, sender={sender:?})");
            return Err(Error::new(ErrorCode::PermissionDenied, reason));
        }
        Ok(())
    }

    ///
    /// # Description
    ///
    /// Posts a signal to a live thread in the calling process. Only that thread may catch it or
    /// unblock a pending default action; terminate, stop, and continue still affect the process.
    ///
    /// # Parameters
    ///
    /// - `tid`: Target thread identifier.
    /// - `signum`: Signal number, or zero for an existence check.
    ///
    /// # Returns
    ///
    /// The remaining work for the kernel-call handler, or an error on failure.
    ///
    /// # Errors
    ///
    /// Returns `NoSuchProcess` for a missing, zombie, or foreign target and `InvalidArgument` for
    /// an invalid signal.
    ///
    pub fn kill_thread(
        &mut self,
        tid: ThreadIdentifier,
        signum: usize,
    ) -> Result<KillOutcome, Error> {
        let caller: ProcessIdentifier = self.get_pid();
        self.post_signal(caller, caller, Some(tid), signum, None, false)
    }

    /// Shares signal generation and default actions between process- and thread-directed posting.
    /// A thread target is only supplied by `kill_thread()` for the currently running process. The
    /// information about a process-directed signal, if any, is recorded with its pending instance
    /// (see [`SignalControl::post_info`]); a thread-directed instance records none.
    fn post_signal(
        &mut self,
        caller: ProcessIdentifier,
        target: ProcessIdentifier,
        target_tid: Option<ThreadIdentifier>,
        signum: usize,
        info: Option<SigInfo>,
        must_queue: bool,
    ) -> Result<KillOutcome, Error> {
        let blocked: SigSet = {
            let mut process: ProcessRefMut = self.find_process_mut(target)?;
            match target_tid {
                Some(tid) => match process.find_thread_mut(tid) {
                    Some(ThreadRefMut::Zombie(_)) | None => {
                        let reason: &str =
                            "signal target is not a live thread in the calling process";
                        error!("{reason} (pid={target:?}, tid={tid:?})");
                        return Err(Error::new(ErrorCode::NoSuchProcess, reason));
                    },
                    Some(mut thread) => thread.thread_state_mut().blocked(),
                },
                None => process.blocked_by_all(),
            }
        } & !UNBLOCKABLE;

        // A null signal performs only the permission/existence check.
        if signum == 0 {
            return Ok(KillOutcome::Done);
        }

        // Reject out-of-range signal numbers.
        if signum > SIG_MAX {
            let reason: &str = "invalid signal number";
            error!("{reason} (signum={signum})");
            return Err(Error::new(ErrorCode::InvalidArgument, reason));
        }

        // SIGKILL is uncatchable and unconditional: terminate immediately, bypassing disposition
        // and mask checks.
        if signum == SIGKILL {
            return self.kill_terminate(caller, target, signum);
        }

        // Job-control cancellation happens at generation, independently of masks and dispositions.
        self.find_process_mut(target)?
            .apply_job_control(1u64 << (signum - 1));

        // A thread that waits for the signal in `sigtimedwait()` takes it, whatever its action.
        let waiter: Option<ThreadIdentifier> = self
            .find_process_mut(target)?
            .signal_waiter(target_tid, signum);

        // Resolve the effect of the signal from the target's disposition, posting it to the pending
        // set when delivery must be deferred. The borrow of the process manager is dropped before
        // any termination, interruption, or wakeup so those operations can re-borrow it.
        let action: PostAction = {
            let mut process: ProcessRefMut = self.find_process_mut(target)?;
            let bit: SigSet = 1u64 << (signum - 1);
            // A blocked signal, or one that a thread waits for, stays pending whatever its action:
            // the action is taken once the signal is deliverable, unless a thread takes it first.
            let kept: bool = (blocked & bit) != 0 || waiter.is_some();
            let signals: &mut SignalControl = process.state_mut().signals_mut();
            match signals.disposition(signum) {
                Some(SignalDisposition::Handler(_)) => PostAction::Interrupt,
                Some(SignalDisposition::Ignore | SignalDisposition::Default) if kept => {
                    PostAction::Pending
                },
                Some(SignalDisposition::Ignore) => PostAction::None,
                Some(SignalDisposition::Default) => match default_action(signum) {
                    DefaultAction::Terminate => PostAction::Terminate,
                    DefaultAction::Core => {
                        info!(
                            "terminated by signal default core action (target={target:?}, \
                             signum={signum})"
                        );
                        PostAction::Terminate
                    },
                    DefaultAction::Ignore => PostAction::None,
                    // Job-control stop suspends the target. The effect is applied directly to the
                    // target's scheduling state below, so the signal is consumed rather than left
                    // pending.
                    DefaultAction::Stop => PostAction::Stop,
                    // The continue effect is applied unconditionally for SIGCONT above (it must
                    // resume a stopped target regardless of disposition), so nothing remains here.
                    DefaultAction::Continue => PostAction::None,
                },
                None => {
                    let reason: &str = "invalid signal number";
                    error!("{reason} (signum={signum})");
                    return Err(Error::new(ErrorCode::InvalidArgument, reason));
                },
            }
        };

        // An instance of a realtime signal that must be queued is queued before its default action
        // terminates the target, as on Linux, so that it fails rather than terminate the target if
        // it cannot be queued. The other actions queue it below.
        if must_queue && signum >= SIGRTMIN && matches!(action, PostAction::Terminate) {
            if let Some(info) = info {
                self.find_process_mut(target)?
                    .state_mut()
                    .signals_mut()
                    .post_info(info, true)?;
            }
        }

        if matches!(action, PostAction::Interrupt | PostAction::Pending) {
            match target_tid {
                Some(tid) => self
                    .find_thread_mut(tid)?
                    .thread_state_mut()
                    .post_pending(signum),
                None => {
                    let mut process: ProcessRefMut = self.find_process_mut(target)?;
                    let signals: &mut SignalControl = process.state_mut().signals_mut();
                    match info {
                        Some(info) => signals.post_info(info, must_queue)?,
                        None => {
                            signals.post(signum);
                        },
                    }
                },
            }
        }

        // The waiter takes the signal once it runs, so no other thread is interrupted for it.
        if let Some(tid) = waiter {
            self.try_wakeup_thread(tid);
            return Ok(KillOutcome::Done);
        }

        match action {
            PostAction::Terminate => return self.kill_terminate(caller, target, signum),
            PostAction::Interrupt => match target_tid {
                Some(tid) if (blocked & (1u64 << (signum - 1))) == 0 => {
                    self.resume_sleeping_thread(tid, Some(InterruptReason::Signaled));
                    self.get_running_mut().resume_interrupted_thread(tid);
                },
                Some(_) => {},
                None => self.interrupt_signal_candidate(target, signum),
            },
            PostAction::Stop => {
                self.find_process_mut(target)?.discard_pending(signum);
                self.stop_process(target)?;
            },
            PostAction::None | PostAction::Pending => {},
        }
        Ok(KillOutcome::Done)
    }

    ///
    /// # Description
    ///
    /// Routes a fatal signal to the appropriate termination path: the cross-process `terminate()`
    /// for a non-running target, [`KillOutcome::TerminateSelf`] when the caller is signalling
    /// itself (so the kernel-call handler can invoke `exit()` on the calling process), or the
    /// return-to-user checkpoint of the running target when the kernel signals it on behalf of the
    /// host.
    ///
    /// # Parameters
    ///
    /// - `caller`: Identifier of the calling process.
    /// - `target`: Identifier of the process to terminate.
    /// - `signum`: Signal whose default action terminates the target.
    ///
    /// # Returns
    ///
    /// Upon success, the [`KillOutcome`] for the handler. Upon failure, an error is returned.
    ///
    fn kill_terminate(
        &mut self,
        caller: ProcessIdentifier,
        target: ProcessIdentifier,
        signum: usize,
    ) -> Result<KillOutcome, Error> {
        if target == caller {
            self.note_signal_termination(target, signum);
            return Ok(KillOutcome::TerminateSelf);
        }
        // The kernel serves a signal of the host within a kernel call of the target, which then
        // runs and cannot be terminated from outside: leave the signal pending, so that the
        // return-to-user checkpoint of the call applies its default action.
        if self.running.is_some() && self.get_running().state().pid() == target {
            self.find_process_mut(target)?
                .state_mut()
                .signals_mut()
                .post(signum);
            return Ok(KillOutcome::Done);
        }
        self.note_signal_termination(target, signum);
        self.terminate(target)?;
        Ok(KillOutcome::Done)
    }

    ///
    /// # Description
    ///
    /// Stops (suspends) a process in response to a job-control stop signal whose default action is
    /// *stop* (`SIGSTOP`/`SIGTSTP`/`SIGTTIN`/`SIGTTOU`).
    ///
    /// The process is marked stopped, which makes the scheduler skip it — none of its threads run —
    /// regardless of whether they are currently ready, running, suspended, or interrupted. The
    /// threads keep their underlying state, so a later `SIGCONT` resumes them from where they were.
    /// The posting path has already discarded pending `SIGCONT` instances at generation.
    ///
    /// A process that has to die does not stop, so that it finishes its exit: the signal is then
    /// discarded (see [`ProcessState::set_stopped`]).
    ///
    /// The target is never the running process here, unless the kernel signals it on behalf of the
    /// host within one of its kernel calls: cross-process posting is otherwise relayed through the
    /// process-manager daemon (which is the running process during the kernel call). A process
    /// that is stopped while it runs, as a process that stops *itself*, marks its own running state
    /// and is descheduled and skipped at the next scheduling opportunity (the return-to-user
    /// checkpoint of its kernel call, its next blocking call, or preemption).
    ///
    /// # Parameters
    ///
    /// - `pid`: Identifier of the process to stop.
    ///
    fn stop_process(&mut self, pid: ProcessIdentifier) -> Result<(), Error> {
        // The kernel/idle process underpins the scheduler's always-runnable invariant (a stopped
        // process is skipped by `take_earliest_ready`, which relies on the kernel process always
        // being selectable), so it must never be stopped.
        if pid == ProcessIdentifier::KERNEL {
            let reason: &str = "cannot stop the kernel process";
            error!("{reason}");
            return Err(Error::new(ErrorCode::InvalidArgument, reason));
        }
        let mut process: ProcessRefMut = self.find_process_mut(pid)?;
        if process.state_mut().set_stopped(true) {
            trace!("stopped process (pid={pid:?})");
        } else {
            trace!("discarded stop signal of a dying process (pid={pid:?})");
        }
        Ok(())
    }

    ///
    /// # Description
    ///
    /// Interrupts a blocked candidate thread of a process to which a caught signal was posted, so
    /// that the thread's blocking kernel call reports the interruption (returning `EINTR`, or
    /// transparently restarting when the handler requests `SA_RESTART`) and the handler is delivered
    /// at its return-to-user checkpoint.
    ///
    /// Prefer an eligible running or ready thread, or the first interrupted thread of an interrupted
    /// process, which will reach its own return-to-user checkpoint. Other interrupted threads are
    /// retained but not schedulable. Otherwise interrupt an eligible sleeper, even if its process
    /// has runnable siblings that mask the signal. Thread-directed pending signals only qualify
    /// their target thread; a masked signal remains pending without interrupting a blocking call.
    ///
    /// # Parameters
    ///
    /// - `pid`: Identifier of the process whose candidate thread should be interrupted.
    /// - `signum`: Signal number that was posted.
    ///
    fn interrupt_signal_candidate(&mut self, pid: ProcessIdentifier, signum: usize) {
        let mut process: ProcessRefMut = match self.find_process_mut(pid) {
            Ok(process) => process,
            Err(_) => return,
        };
        let bit: SigSet = 1u64 << (signum - 1);
        let process_pending: bool = (process.state_mut().signals().pending() & bit) != 0;
        let mut candidate: Option<ThreadIdentifier> = None;
        let mut will_deliver: bool = false;
        let mut next_interrupted: bool = matches!(&process, ProcessRefMut::Interrupted(_));
        process.for_each_live_thread_mut(|mut thread| {
            let schedulable: bool = match &thread {
                ThreadRefMut::Running(_) | ThreadRefMut::Ready(_) => true,
                ThreadRefMut::Interrupted(_) => ::core::mem::take(&mut next_interrupted),
                _ => false,
            };
            let state = thread.thread_state_mut();
            if (state.blocked() & bit) != 0 || (!process_pending && (state.pending() & bit) == 0) {
                return;
            }
            if let ThreadRefMut::Sleeping(thread) = thread {
                candidate.get_or_insert(thread.id());
            } else if schedulable {
                will_deliver = true;
            }
        });
        if !will_deliver {
            if let Some(tid) = candidate {
                self.resume_sleeping_thread(tid, Some(InterruptReason::Signaled));
            }
        }
    }

    ///
    /// # Description
    ///
    /// Writes a string directly to user space without heap allocation, followed by a single `\0`
    /// terminator.
    ///
    /// The destination receives the NUL-separated wire format. When `space_is_delimiter` is false,
    /// the source string is already in that format (it may itself contain interior NUL bytes, which
    /// are copied verbatim). When `space_is_delimiter` is true, the source is the space-separated
    /// boot command line: it is copied verbatim and then every ASCII space byte is overwritten in
    /// place with a NUL so the new image observes NUL-delimited tokens. This conversion is done by
    /// patching individual bytes in user memory, so it needs no kernel-heap allocation (which a
    /// max-length command line could not satisfy).
    ///
    /// The single terminator written here, together with the zero-filled remainder of the
    /// destination page, forms the empty-token end-of-list sentinel that the new image's runtime
    /// stops at.
    ///
    /// # Parameters
    ///
    /// - `vmem`: Virtual memory address space to write into.
    /// - `dest`: Destination virtual address in user space.
    /// - `s`: Source string to write.
    /// - `space_is_delimiter`: When true, ASCII spaces in `s` are token delimiters and are
    ///   substituted with NUL in the destination; when false, `s` is copied verbatim.
    ///
    /// # Returns
    ///
    /// Upon successful completion, empty is returned. Otherwise, an error is returned instead.
    ///
    fn write_nul_terminated_to_user(
        vmem: &mut Vmem,
        dest: VirtualAddress,
        s: &str,
        space_is_delimiter: bool,
    ) -> Result<(), Error> {
        static NUL: u8 = 0;
        if !s.is_empty() {
            vmem.copy_to_user_unaligned(dest, VirtualAddress::new(s.as_ptr() as usize), s.len())?;
            // Substitute ASCII spaces with NUL in place so the boot (space-separated) command line
            // is delivered in the NUL-separated wire format without allocating a converted copy.
            if space_is_delimiter {
                for (i, _) in s.as_bytes().iter().enumerate().filter(|(_, &b)| b == b' ') {
                    let space_vaddr: VirtualAddress =
                        VirtualAddress::new(dest.into_raw_value() + i);
                    vmem.copy_to_user_unaligned(
                        space_vaddr,
                        VirtualAddress::new(&NUL as *const u8 as usize),
                        1,
                    )?;
                }
            }
        }
        let nul_vaddr: VirtualAddress = VirtualAddress::new(dest.into_raw_value() + s.len());
        vmem.copy_to_user_unaligned(nul_vaddr, VirtualAddress::new(&NUL as *const u8 as usize), 1)?;
        Ok(())
    }

    ///
    /// # Description
    ///
    /// Creates a new process.
    ///
    /// # Parameters
    ///
    /// - `mm`: Memory manager to use.
    /// - `elf`: ELF header of the executable file.
    /// - `args`: Command line arguments.
    /// - `env`: Environment variables.
    ///
    /// # Returns
    ///
    /// Upon successful completion, the process identifier of the new process is returned.
    /// Otherwise, an error is returned instead.
    ///
    /// # Errors
    ///
    /// This function returns an error if process or thread capacity is exhausted, lifecycle
    /// capacity cannot be reserved, or the process image cannot be prepared.
    ///
    /// # Panics
    ///
    /// This function panics if lifecycle delivery was disposed, a lifecycle sequence is exhausted,
    /// the preallocated lifecycle queue is full, or a committed process or thread already owns its
    /// termination credit.
    ///
    pub fn create_process(
        &mut self,
        mm: &mut VirtMemoryManager,
        elf: &Elf32Fhdr,
        args: &str,
        env: &str,
    ) -> Result<ProcessIdentifier, Error> {
        trace!("args={:?}, env={:?}", args, env);

        // Refuse to create a new process when the system-wide live-process cap has been reached.
        if self.live_count >= ::config::kernel::MAX_PROCESSES {
            let reason: &str = "maximum number of processes reached";
            error!(
                "{reason} (live_count={}, max_processes={})",
                self.live_count,
                ::config::kernel::MAX_PROCESSES
            );
            return Err(Error::new(ErrorCode::OutOfMemory, reason));
        }
        // Recognize a kernel-spawned system daemon by its program name (the first token of the
        // command-line arguments) so it is classified as a daemon regardless of the process
        // identifier it receives. This keeps daemon identification correct for deployments that
        // omit a daemon and let the init workload take that daemon's conventional identifier. A
        // name that is already registered is discarded, so this is set only when the commit below
        // will actually grow the registry.
        let program_name: &str = args.split_whitespace().next().unwrap_or("");
        let daemon_name: Option<&'static str> = ::config::daemons::GUEST_DAEMON_NAMES
            .iter()
            .copied()
            .find(|&name| name == program_name)
            .filter(|name| {
                !self
                    .daemon_pids
                    .iter()
                    .any(|(registered, _)| registered == name)
            });

        let (reservation, thread_reservation, (pid, next_pid, next_tid, parent_pid, mut prepared)): (
            LifecycleCreationReservation,
            ThreadLifecycleReservation,
            (
                ProcessIdentifier,
                ProcessIdentifier,
                ThreadIdentifier,
                ProcessIdentifier,
                PreparedProcess,
            ),
        ) = self.prepare_lifecycle_creation(|manager| {
            // Reserve the next process and thread identifiers early, before resource allocation.
            let (pid, next_pid): (ProcessIdentifier, ProcessIdentifier) = manager.try_next_pid()?;
            let (tid, next_tid): (ThreadIdentifier, ThreadIdentifier) =
                manager.tm.try_next_tid()?;
            manager.check_lifecycle_creation_injection()?;

            if daemon_name.is_some() && manager.daemon_pids.try_reserve(1).is_err() {
                let reason: &str = "failed to reserve process daemon registry capacity";
                error!("{reason}");
                return Err(Error::new(ErrorCode::OutOfMemory, reason));
            }

            // The boot command line is space-separated, but the user-space runtime parses the
            // NUL-separated wire format produced by `execv()`. Stream the conversion into the new
            // image's user page without allocating an intermediate buffer.
            let (vmem, thread): (Vmem, ReadyThread) = Self::build_user_image(
                mm,
                &manager.tm,
                manager.get_running().state().vmem(),
                tid,
                |mm, vmem| mm.load_elf(vmem, elf),
                args,
                env,
                true,
                manager.interrupt_capable,
            )?;

            let parent_pid: ProcessIdentifier = manager.get_running().state().pid();
            let process: RunnableProcess =
                RunnableProcess::new_uncommitted(pid, parent_pid, thread, vmem);

            Ok((pid, next_pid, next_tid, parent_pid, PreparedProcess::new(process)))
        })?;

        Ok(no_fail!(ProcessIdentifier, {
            // Commit the next process and thread identifiers now that all allocations and fallible
            // operations have succeeded.
            self.next_pid = next_pid;
            self.tm.commit_next_tid(next_tid);
            self.live_count += 1;

            // Remember daemon identifiers so a process's role can be classified authoritatively
            // later (e.g. at termination), when only its identifier is available. `daemon_name` is
            // only set for an unregistered daemon whose registry slot was reserved above, so this
            // push cannot allocate.
            if let Some(daemon_name) = daemon_name {
                self.daemon_pids.push((daemon_name, pid));
                // The VFS daemon retains requests of client threads, so it observes thread
                // terminations from its creation on to reclaim the requests of the threads that
                // exit.
                if daemon_name == ::config::daemons::VFSD_NAME {
                    self.delivery.bind_thread_exit_observer(pid);
                }
            }

            // Commit the creation to the ordered delivery broker. Waking the lifecycle owner is
            // deferred because the process manager is mutably borrowed here.
            let role: ProcessRole = self.classify_role(pid, parent_pid);
            if role == ProcessRole::Init && self.initial_process.is_none() {
                self.initial_process = Some(pid);
            }
            let termination_credit = self
                .delivery
                .commit_creation(reservation, ProcessCreationInfo::new(pid, parent_pid, role));
            let thread_termination_credit: ThreadLifecycleTerminationCredit =
                self.delivery.commit_thread_creation(thread_reservation);
            prepared.install_termination_credit(termination_credit);
            prepared.install_thread_termination_credit(thread_termination_credit);
            prepared.enqueue(&mut self.ready);

            Ok(pid)
        }))
    }

    ///
    /// # Description
    ///
    /// Builds a fresh user address space and a ready main thread for a program image. This is the
    /// shared core used by both [`Self::create_process`] (spawning a brand-new process) and
    /// [`Self::do_execv`] (replacing the image of an existing process).
    ///
    /// The routine creates a new address space cloned from `template_vmem` (so that the kernel
    /// mappings are inherited), loads the ELF image via the `load_elf` callback, installs the
    /// argument and environment pages, reserves the initial user stack, and forges the
    /// kernel/user execution context. All work is fallible and side-effect free with respect to
    /// the process manager: on failure the freshly allocated address space is dropped and an error
    /// is returned.
    ///
    /// # Parameters
    ///
    /// - `mm`: Memory manager to use.
    /// - `tm`: Thread manager used to construct the main thread.
    /// - `template_vmem`: Address space whose kernel mappings are cloned into the new one.
    /// - `tid`: Thread identifier reserved for the new main thread.
    /// - `load_elf`: Callback that loads the program image into the new address space, returning
    ///   the entry point and the address past the last loaded segment. This indirection lets the
    ///   caller choose the image source: a contiguous kernel blob (boot) or another process's
    ///   address space (execv).
    /// - `args`: Command line arguments. When `space_is_delimiter` is true they are in the boot
    ///   space-separated format; otherwise they are in the NUL-separated wire format (each token
    ///   delimited by a NUL byte; no trailing delimiter required) where NUL is the only delimiter,
    ///   so a token may carry any other byte, including a space.
    /// - `env`: Environment variables (same format rules as `args`).
    /// - `space_is_delimiter`: When true, ASCII spaces in `args`/`env` are token delimiters and are
    ///   converted to NUL in the new image's pages; when false, the inputs are already
    ///   NUL-separated and are installed verbatim.
    /// - `enable_interrupts`: Whether the forged context should run with interrupts enabled.
    ///
    /// # Returns
    ///
    /// Upon success, the new address space and the ready main thread are returned. Otherwise, an
    /// error is returned instead.
    ///
    #[allow(clippy::too_many_arguments)]
    fn build_user_image<F>(
        mm: &mut VirtMemoryManager,
        tm: &ThreadManager,
        template_vmem: &Vmem,
        tid: ThreadIdentifier,
        load_elf: F,
        args: &str,
        env: &str,
        space_is_delimiter: bool,
        enable_interrupts: bool,
    ) -> Result<(Vmem, ReadyThread), Error>
    where
        F: FnOnce(
            &mut VirtMemoryManager,
            &mut Vmem,
        ) -> Result<(VirtualAddress, PageAligned<VirtualAddress>), Error>,
    {
        // The new image's pages hold the NUL-separated wire format: NUL is the token delimiter, so
        // a token may carry any other byte (including a space) and surrounding spaces must be
        // preserved verbatim. The exec path supplies this format directly; the boot path supplies a
        // space-separated command line and sets `space_is_delimiter` so the spaces are converted to
        // NUL while streaming into user space (see `write_nul_terminated_to_user`). The new image
        // re-splits on NUL and stops at the first empty token, which the zero-filled tail of the
        // page below provides.
        //
        // args_total_len includes the single NUL terminator that will be written to user space
        // after the last token; combined with the zero-filled remainder of the page, it forms the
        // empty-token end-of-list sentinel.
        let args_total_len: usize = args.len() + 1;

        // env_len includes the null terminator that will be written to user space.
        let env_total_len: usize = env.len() + 1;

        // Create a new memory address space for the image, inheriting kernel mappings.
        let mut vmem: Vmem = mm.new_vmem(template_vmem)?;

        // Run the remaining fallible build steps. On failure, reclaim any user frames already
        // mapped into `vmem` before returning: dropping the address space alone frees only its
        // page-table structures, not the user frames their entries map, so a partially built
        // image would otherwise leak every frame mapped so far.
        // The closure is a stand-in for a `try` block (collect `?` early-returns so the error path
        // can run cleanup); it is invoked exactly once.
        #[allow(clippy::redundant_closure_call)]
        let build_result: Result<ReadyThread, Error> = (|| -> Result<ReadyThread, Error> {
            // Load the ELF image into the new address space via the caller-supplied loader.
            let (entry, args_vaddr): (VirtualAddress, PageAligned<VirtualAddress>) =
                load_elf(mm, &mut vmem)?;

            // Allocate a user-space page, write command line arguments to it, and check for errors.
            // The total length includes the null terminator written after the args bytes, and must fit
            // entirely within a single page.
            if args_total_len > PAGE_SIZE {
                let reason: &str = "command line is too long";
                error!("{reason} (cmdline.len={:?})", args_total_len);
                return Err(Error::new(ErrorCode::InvalidArgument, reason));
            }
            mm.alloc_upages(
                &mut vmem,
                args_vaddr,
                AccessPermission::RDWR,
                true,
                1,
                &mut crate::mm::try_vec_with_capacity(1)?,
            )?;
            // Write args as a NUL-terminated string directly to user space.
            Self::write_nul_terminated_to_user(
                &mut vmem,
                args_vaddr.into_inner(),
                args,
                space_is_delimiter,
            )?;
            debug!(
                "arguments written to user space (args_vaddr={:?}, args={:?})",
                args_vaddr,
                args.as_bytes()
            );

            // Allocate another page for the environment variables and check for errors.
            // The total length includes the null terminator and must fit within a single page.
            if env_total_len > PAGE_SIZE {
                let reason: &str = "environment variables are too long";
                error!("{reason} (env.len={:?})", env_total_len);
                return Err(Error::new(ErrorCode::InvalidArgument, reason));
            }
            let envp_vaddr: PageAligned<VirtualAddress> =
                PageAligned::<VirtualAddress>::from_address(VirtualAddress::new(
                    args_vaddr.into_raw_value() + PAGE_SIZE,
                ))?;
            mm.alloc_upages(
                &mut vmem,
                envp_vaddr,
                AccessPermission::RDWR,
                true,
                1,
                &mut crate::mm::try_vec_with_capacity(1)?,
            )?;

            // Write env as a NUL-terminated string directly to user space.
            Self::write_nul_terminated_to_user(
                &mut vmem,
                envp_vaddr.into_inner(),
                env,
                space_is_delimiter,
            )?;
            debug!(
                "environment variables written to user space (envp_vaddr={:?}, env={:?})",
                envp_vaddr,
                env.as_bytes()
            );

            // Create a kernel context.
            let user_stack: UserStack =
                UserStack::new(PageAligned::from_raw_value(USER_STACK_TOP_RAW)?);
            let user_fn: VirtualAddress = entry;
            let argp: usize = args_vaddr.into_raw_value();
            let envp: usize = envp_vaddr.into_raw_value();

            let thread_args: ThreadCreateArgs = ThreadCreateArgs {
                user_fn,
                user_fn_arg0: argp,
                user_fn_arg1: envp,
                user_stack_base: user_stack.base().into_inner(),
                user_stack_size: user_stack.size(),
                user_tda: None, // The base address for the user-space thread data area the main thread is set by the user-space runtime.
            };

            let (kernel_stack, context): (KernelStack, ContextInformation) =
                Self::forge_user_context(mm, &mut vmem, &thread_args, enable_interrupts)?;

            // Map only the minimum number of stack pages near the stack top (where ESP starts).
            // Additional pages up to USER_STACK_SIZE are demand-paged on stack growth faults.
            // NOTE: on failure beyond this point the error path must reclaim user pages from `vmem`, otherwise
            // user frames would leak.
            let initial_stack_base: PageAligned<VirtualAddress> = PageAligned::from_raw_value(
                user_stack.top().into_raw_value() - USER_STACK_MIN_SIZE,
            )?;
            let count = USER_STACK_MIN_SIZE / PAGE_SIZE;
            mm.alloc_upages_contiguous(
                &mut vmem,
                initial_stack_base,
                AccessPermission::RDWR,
                true,
                count,
            )?;

            // Construct the ready main thread. This is infallible.
            let thread: ReadyThread = tm.create_thread(
                tid,
                Some(kernel_stack),
                Some(user_stack),
                thread_args.user_tda,
                context,
            );

            Ok(thread)
        })();

        match build_result {
            Ok(thread) => Ok((vmem, thread)),
            Err(error) => {
                // Reclaim any user frames already mapped into the partially built image before it
                // is dropped, so a failed build does not leak frames.
                if let Err(cleanup_error) = vmem.clear_user_space() {
                    warn!(
                        "build_user_image(): cleanup after build failure also failed \
                         (error={cleanup_error:?})"
                    );
                }
                Err(error)
            },
        }
    }

    ///
    /// # Description
    ///
    /// Duplicates the calling process. The child process is created with a clone of the
    /// caller's address space, and its main thread starts executing the user-supplied entry
    /// function on the user-supplied stack.
    ///
    /// The operation is refused when the calling process owns any "special" resources that
    /// prevent the calling thread from duplicating it, as reported by
    /// [`ProcessState::has_special_resources_for`]. This guarantees that no resource that is
    /// uniquely owned by the parent (memory-mapped I/O regions, port-mapped I/O ports, or event
    /// ownerships) is silently leaked or duplicated into the child. A buffered message that the
    /// calling thread could receive, one addressed to it or to the whole process, refuses the
    /// operation too, because the child has a copy of that thread but would not get the message.
    /// Buffered messages addressed to other threads of the caller do not: the child has no copy
    /// of those threads, so the messages stay with the parent, whose threads receive them as
    /// usual, and the child starts with an empty mailbox.
    ///
    /// # Parameters
    ///
    /// - `mm`: Memory manager to use.
    /// - `pid`: Process identifier of the calling (parent) process.
    /// - `args`: Thread creation arguments describing the child main thread's entry point
    ///   and stack.
    ///
    /// # Returns
    ///
    /// Upon successful completion, the process identifier of the new (child) process is
    /// returned. Otherwise, an error is returned instead.
    ///
    /// # Errors
    ///
    /// This function fails with the following error codes, among others:
    ///
    /// - [`ErrorCode::OperationNotPermitted`]: The calling process owns memory-mapped I/O regions,
    ///   port-mapped I/O ports, or event ownerships, or a message addressed to the calling thread
    ///   or to the whole process is buffered in its mailbox.
    /// - [`ErrorCode::InvalidArgument`]: The supplied entry function or stack does not lie
    ///   within the user address space.
    /// - [`ErrorCode::OutOfMemory`]: Process, thread, or lifecycle capacity is exhausted, or the
    ///   child process cannot be prepared.
    ///
    /// # Panics
    ///
    /// This function panics in debug builds if `pid` does not identify the running process. It also
    /// panics if lifecycle delivery was disposed, a lifecycle sequence is exhausted, the
    /// preallocated lifecycle queue is full, or a committed process or thread already owns its
    /// termination credit.
    ///
    pub fn duplicate_process(
        &mut self,
        mm: &mut VirtMemoryManager,
        pid: ProcessIdentifier,
        args: &ThreadCreateArgs,
    ) -> Result<ProcessIdentifier, Error> {
        trace!("pid={pid:?}, args={args:?}");

        // Sanity-check the caller against the running process, mirroring create_thread().
        debug_assert!(
            self.get_running().state().pid() == pid,
            "duplicate_process: pid must match the running process"
        );

        // Validate user-supplied entry point and stack range.
        if UserAddress::new(args.user_fn).is_err() {
            let reason: &str = "user function does not lie within the user address space";
            error!("{reason} (user_fn={:?})", args.user_fn);
            return Err(Error::new(ErrorCode::InvalidArgument, reason));
        }
        if UserAddress::from_region(args.user_stack_base, args.user_stack_size).is_err() {
            let reason: &str = "user stack does not lie within the user address space";
            error!(
                "{reason} (user_stack_base={:?}, user_stack_size={})",
                args.user_stack_base, args.user_stack_size
            );
            return Err(Error::new(ErrorCode::InvalidArgument, reason));
        }
        if let Some(user_tda) = args.user_tda {
            if UserAddress::new(user_tda).is_err() {
                let reason: &str =
                    "user-space thread data area does not lie within the user address space";
                error!("{reason} (user_tda={:?})", user_tda);
                return Err(Error::new(ErrorCode::InvalidArgument, reason));
            }
        }

        // Refuse to duplicate when the caller owns special resources, counting only the buffered
        // messages that the calling thread could receive.
        let tid: ThreadIdentifier = self.get_running().get_tid();
        if self.get_running().state().has_special_resources_for(tid) {
            let reason: &str = "caller owns special resources (mmio/pmio/events/mailbox)";
            error!("{reason} (pid={pid:?}, tid={tid:?})");
            return Err(Error::new(ErrorCode::OperationNotPermitted, reason));
        }

        // Refuse to create a new process when the system-wide live-process cap has been reached.
        if self.live_count >= ::config::kernel::MAX_PROCESSES {
            let reason: &str = "maximum number of processes reached";
            error!(
                "{reason} (live_count={}, max_processes={})",
                self.live_count,
                ::config::kernel::MAX_PROCESSES
            );
            return Err(Error::new(ErrorCode::OutOfMemory, reason));
        }
        #[allow(clippy::type_complexity)]
        let (reservation, thread_reservation, (child_pid, next_pid, next_tid, mut prepared)): (
            LifecycleCreationReservation,
            ThreadLifecycleReservation,
            (ProcessIdentifier, ProcessIdentifier, ThreadIdentifier, PreparedProcess),
        ) = self.prepare_lifecycle_creation(|manager| {
            // Reserve identifiers early, before allocation. Reap pending zombies on demand if the
            // thread cap is held by terminated-but-unharvested processes.
            let (child_pid, next_pid): (ProcessIdentifier, ProcessIdentifier) =
                manager.try_next_pid()?;
            let (child_tid, next_tid): (ThreadIdentifier, ThreadIdentifier) =
                manager.try_next_tid_reaping(mm)?;
            manager.check_lifecycle_creation_injection()?;

            // The thread of the child starts on the stack that it is given, and then resumes on its
            // copy of the stack of the calling thread, so the child keeps the ranges of both
            // stacks, and only them, as it has no other thread.
            let stacks: ThreadStacks = manager.get_running().state().stacks().try_duplicate(
                tid,
                child_tid,
                args.user_stack_base,
                args.user_stack_size,
            )?;

            // Clone the caller's address space.
            let mut vmem: Vmem = mm.new_vmem(manager.get_running().state().vmem())?;

            // Share the parent's user pages with the child and forge its initial context.
            // Reclaim linked frames if either operation fails.
            let forge_result: Result<(KernelStack, ContextInformation), Error> = match mm
                .link_user_pages(manager.get_running_mut().state_mut().vmem_mut(), &mut vmem)
            {
                Ok(()) => Self::forge_user_context(mm, &mut vmem, args, manager.interrupt_capable),
                Err(error) => Err(error),
            };

            let (kernel_stack, context): (KernelStack, ContextInformation) = match forge_result {
                Ok(parts) => parts,
                Err(error) => {
                    if let Err(cleanup_error) = vmem.clear_user_space() {
                        warn!(
                            "duplicate_process(): cleanup after failure also failed \
                             (error={cleanup_error:?})"
                        );
                    }
                    return Err(error);
                },
            };

            // Capture the signal state inherited by the child.
            let inherited_signals: SignalControl =
                manager.get_running().state().signals().inherited_for_fork();
            let inherited_blocked: SigSet = manager
                .get_running_mut()
                .running_mut()
                .thread_state()
                .blocked();

            let mut thread: ReadyThread = manager.tm.create_thread(
                child_tid,
                Some(kernel_stack),
                None,
                args.user_tda,
                context,
            );
            thread.thread_state_mut().set_blocked(inherited_blocked);
            let mut process: RunnableProcess =
                RunnableProcess::new_uncommitted(child_pid, pid, thread, vmem);
            process.set_signals(inherited_signals);
            process.set_stacks(stacks);

            Ok((child_pid, next_pid, next_tid, PreparedProcess::new(process)))
        })?;

        Ok(no_fail!(ProcessIdentifier, {
            // Commit reserved identifiers now that all allocations and fallible operations
            // succeeded.
            self.next_pid = next_pid;
            self.tm.commit_next_tid(next_tid);
            self.live_count += 1;

            // Commit the creation and install the termination credit in the child before enqueueing
            // it. A forked child is never a system daemon, so classify it from its parent lineage.
            let role: ProcessRole = self.classify_role(child_pid, pid);
            let termination_credit = self
                .delivery
                .commit_creation(reservation, ProcessCreationInfo::new(child_pid, pid, role));
            let thread_termination_credit: ThreadLifecycleTerminationCredit =
                self.delivery.commit_thread_creation(thread_reservation);
            prepared.install_termination_credit(termination_credit);
            prepared.install_thread_termination_credit(thread_termination_credit);
            prepared.enqueue(&mut self.ready);

            Ok(child_pid)
        }))
    }

    ///
    /// # Description
    ///
    /// Schedule a thread to run.
    ///
    /// # Returns
    ///
    /// Returns a tuple containing:
    /// - The process identifier of the next thread to run.
    /// - The thread identifier of the next thread to run.
    /// - A pointer to the context information of the previous thread.
    /// - A pointer to the context information of the next thread.
    /// - An optional base address for the user-space thread data area of the next thread to run.
    ///
    fn schedule(
        &mut self,
    ) -> (
        ProcessIdentifier,
        ThreadIdentifier,
        *mut ContextInformation,
        *mut ContextInformation,
        Option<VirtualAddress>,
    ) {
        // Check the running thread's kernel stack guard watermark before switching away.
        self.check_running_stack_guard();

        // Reschedule running process.
        let previous_process: RunningProcess = self.take_running();

        let (previous_process, previous_context) = previous_process.schedule();
        self.ready.push_back(previous_process);

        self.check_alarm();

        // Process all interrupted processes.
        while let Some(interrupted_process) = self.interrupted.pop_front() {
            let ready_process: RunnableProcess = interrupted_process.resume();
            self.ready.push_back(ready_process);
        }

        // Select next process to run.
        let next_process: RunnableProcess = self.take_earliest_ready();

        let (next_process, reason, next_context, user_tda): (
            RunningProcess,
            Option<InterruptReason>,
            *mut ContextInformation,
            Option<VirtualAddress>,
        ) = next_process.run();

        let next_pid: ProcessIdentifier = next_process.state().pid();
        let next_tid: ThreadIdentifier = next_process.get_tid();
        self.interrupt_reason = reason;
        self.running = Some(next_process);
        self.update_active_stack_guard();
        (next_pid, next_tid, previous_context, next_context, user_tda)
    }

    // Traverses the list of sleeping processes, checking for expired alarms and moving processes
    // whose alarms have expired from the `suspended` to `interrupted` list, and those whose thread
    // that waits for timer notifications must take one to the `ready` list.
    fn check_alarm(&mut self) {
        let now: SystemTime = clock::now();

        // Create a temporary list to store processes that are still sleeping.
        let mut suspended: LinkedList<SleepingProcess> = LinkedList::new();

        // Filter out processes that are still sleeping.
        while let Some(process) = self.suspended.pop_front() {
            // Attempt to wake up process.
            match process.wakeup_alarm(now) {
                Ok(interrupted_process) => {
                    trace!(
                        "process {:?} interrupted at {now:?}",
                        interrupted_process.state().pid(),
                    );
                    self.interrupted.push_back(interrupted_process);
                },
                Err(suspended_process) => match suspended_process.wakeup_timer_waiter() {
                    Ok(runnable_process) => self.ready.push_back(runnable_process),
                    Err(suspended_process) => suspended.push_back(suspended_process),
                },
            }
        }

        // Set the list of sleeping processes.
        self.suspended = suspended;

        // Service per-thread alarms for processes that remain runnable because they still have
        // other ready threads. Such a sleeping thread is parked inside the process's own
        // sleeping-thread list (it never reaches `self.suspended`), so without this its alarm would
        // never be serviced until the whole process quiesced — letting one CPU-bound sibling thread
        // starve another thread's timed wait.
        for process in self.ready.iter_mut() {
            process.wakeup_expired_alarms(now);
        }
    }

    ///
    /// # Description
    ///
    /// Suspends the execution of the calling thread and schedules another thread to run.
    ///
    /// # Parameters
    ///
    /// - `alarm`: Optional alarm time.
    ///
    /// # Returns
    ///
    /// Returns a tuple containing:
    /// - The process identifier of the next thread to run.
    /// - The thread identifier of the next thread to run.
    /// - A pointer to the context information of the previous thread.
    /// - A pointer to the context information of the next thread.
    /// - An optional base address for the user-space thread data area of the next thread to run.
    ///
    fn do_sleep(
        &mut self,
        alarm: Option<SystemTime>,
    ) -> (
        ProcessIdentifier,
        ThreadIdentifier,
        *mut ContextInformation,
        *mut ContextInformation,
        Option<VirtualAddress>,
    ) {
        // Check the running thread's kernel stack guard watermark before switching away.
        self.check_running_stack_guard();

        let running_process: RunningProcess = self.take_running();

        // Check if kernel is trying to sleep.
        if running_process.state().pid() == ProcessIdentifier::KERNEL {
            panic!("kernel process cannot sleep");
        }

        // Suspend the execution of the calling thread.
        let previous_context: *mut ContextInformation = match running_process.sleep(alarm) {
            // The calling process still has runnable threads, put it in the list of ready processes.
            Ok((runnable_process, previous_context)) => {
                self.ready.push_back(runnable_process);
                previous_context
            },
            // The calling process has only sleeping threads left, put it in the list of suspended processes.
            Err((suspended_process, previous_context)) => {
                self.suspended.push_back(suspended_process);
                previous_context
            },
        };

        // Schedule another thread to run.
        let next_process: RunnableProcess = self.take_earliest_ready();

        let (next_process, reason, next_context, user_tda): (
            RunningProcess,
            Option<InterruptReason>,
            *mut ContextInformation,
            Option<VirtualAddress>,
        ) = next_process.run();

        let next_pid: ProcessIdentifier = next_process.state().pid();
        let next_tid: ThreadIdentifier = next_process.get_tid();
        self.interrupt_reason = reason;
        self.running = Some(next_process);
        self.update_active_stack_guard();
        (next_pid, next_tid, previous_context, next_context, user_tda)
    }

    ///
    /// # Description
    ///
    /// Wakes up a thread.
    ///
    /// # Parameters
    ///
    /// - `tid`: ID of the thread to wake up.
    ///
    /// # Returns
    ///
    /// Upon successful completion, empty is returned. Otherwise, an error code is returned instead.
    ///
    pub fn do_wakeup(&mut self, tid: ThreadIdentifier) -> Result<(), Error> {
        if self.try_wakeup_thread(tid) {
            Ok(())
        } else {
            // The wakeup target may legitimately no longer be sleeping by the time we deliver the
            // notification (e.g., it already woke/timed out, or it exited and was reaped while an
            // IPC wakeup was still in flight). This is an expected race, so it is logged at TRACE
            // rather than ERROR while still returning NoSuchEntry for callers to handle.
            let reason: &str = "thread not found";
            trace!("{reason} (tid={tid:?})");
            Err(Error::new(ErrorCode::NoSuchEntry, reason))
        }
    }

    ///
    /// # Description
    ///
    /// Best-effort wakeup of a single thread.
    ///
    /// # Parameters
    ///
    /// - `tid`: ID of the thread to wake up.
    ///
    /// # Returns
    ///
    /// Returns `true` if a sleeping thread with the given identifier was woken, or `false` if no
    /// such thread is currently in a sleeping state (for example, because it already timed out or
    /// was woken by another notifier). Unlike [`Self::do_wakeup`], the not-sleeping case is reported
    /// through the return value rather than an error, so that synchronization primitives can skip
    /// stale waiters without producing spurious error logs.
    ///
    fn try_wakeup_thread(&mut self, tid: ThreadIdentifier) -> bool {
        self.resume_sleeping_thread(tid, None)
    }

    /// Finds a sleeper across every live process state without changing queue order.
    fn find_sleeping_thread(&self, tid: ThreadIdentifier) -> Option<SleepingThreadLocation> {
        if matches!(
            self.running
                .as_ref()
                .and_then(|process| process.find_thread(tid)),
            Some(ThreadRef::Sleeping(_))
        ) {
            return Some(SleepingThreadLocation::Running);
        }
        if let Some(index) = self
            .ready
            .iter()
            .position(|process| matches!(process.find_thread(tid), Some(ThreadRef::Sleeping(_))))
        {
            return Some(SleepingThreadLocation::Ready(index));
        }
        if let Some(index) = self
            .suspended
            .iter()
            .position(|process| matches!(process.find_thread(tid), Some(ThreadRef::Sleeping(_))))
        {
            return Some(SleepingThreadLocation::Suspended(index));
        }
        self.interrupted
            .iter()
            .position(|process| matches!(process.find_thread(tid), Some(ThreadRef::Sleeping(_))))
            .map(SleepingThreadLocation::Interrupted)
    }

    /// Wakes or interrupts one sleeper. A stale target leaves every process list unchanged.
    fn resume_sleeping_thread(
        &mut self,
        tid: ThreadIdentifier,
        reason: Option<InterruptReason>,
    ) -> bool {
        let Some(location) = self.find_sleeping_thread(tid) else {
            return false;
        };
        let resumed: bool = match location {
            SleepingThreadLocation::Running => {
                let process: RunningProcess = self.take_running();
                let result: Result<RunningProcess, RunningProcess> = match reason {
                    Some(reason) => process.interrupt_thread(tid, reason),
                    None => process.wakeup(tid),
                };
                let resumed: bool = result.is_ok();
                self.running = Some(match result {
                    Ok(process) | Err(process) => process,
                });
                resumed
            },
            SleepingThreadLocation::Ready(index) => {
                let process: RunnableProcess = self.ready.remove(index);
                let interrupted: bool = reason.is_some();
                let result: Result<RunnableProcess, RunnableProcess> = match reason {
                    Some(reason) => process.interrupt_thread(tid, reason),
                    None => process.wakeup(tid),
                };
                let resumed: bool = result.is_ok();
                let process: RunnableProcess = match result {
                    Ok(process) | Err(process) => process,
                };
                if interrupted || !resumed {
                    let mut tail: LinkedList<RunnableProcess> = self.ready.split_off(index);
                    self.ready.push_back(process);
                    self.ready.append(&mut tail);
                } else {
                    self.ready.push_back(process);
                }
                resumed
            },
            SleepingThreadLocation::Suspended(index) => {
                let process: SleepingProcess = self.suspended.remove(index);
                let failed: Option<SleepingProcess> = match reason {
                    Some(reason) => match process.interrupt_thread(tid, reason) {
                        Ok(process) => {
                            self.interrupted.push_back(process);
                            None
                        },
                        Err(process) => Some(process),
                    },
                    None => match process.wakeup(tid) {
                        Ok(process) => {
                            self.ready.push_back(process);
                            None
                        },
                        Err(process) => Some(process),
                    },
                };
                if let Some(process) = failed {
                    let mut tail: LinkedList<SleepingProcess> = self.suspended.split_off(index);
                    self.suspended.push_back(process);
                    self.suspended.append(&mut tail);
                    false
                } else {
                    true
                }
            },
            SleepingThreadLocation::Interrupted(index) => {
                let process: InterruptedProcess = self.interrupted.remove(index);
                match process.resume_sleeping_thread(tid, reason) {
                    Ok(process) => {
                        self.ready.push_back(process);
                        true
                    },
                    Err(process) => {
                        let mut tail: LinkedList<InterruptedProcess> =
                            self.interrupted.split_off(index);
                        self.interrupted.push_back(process);
                        self.interrupted.append(&mut tail);
                        false
                    },
                }
            },
        };
        if !resumed {
            error!("sleeping thread disappeared during resumption (tid={tid:?})");
        }
        resumed
    }

    ///
    /// # Description
    ///
    /// Replaces the image of the calling (running) process with a new program, following POSIX
    /// `execv()` semantics. The new address space and main thread are built from `elf`, `args`, and
    /// `env`; on success the process keeps its identity but resumes execution at the new image's
    /// entry point on a fresh thread.
    ///
    /// All fallible work (building the new address space and thread) is performed before any
    /// observable change to the process manager, so a failure leaves the calling process intact.
    /// On success the outgoing thread is retired as a zombie (its kernel stack reaped after the
    /// switch) and the outgoing address space is queued for deferred reclamation, because it is
    /// still the active page directory until the caller performs the context switch.
    ///
    /// # Parameters
    ///
    /// - `mm`: Memory manager to use.
    /// - `pid`: Identifier of the calling process.
    /// - `elf_base`: Virtual address of the ELF image within the calling process's address space.
    /// - `elf_len`: Length of the ELF image in bytes.
    /// - `args`: Command line arguments for the new image.
    /// - `env`: Environment for the new image.
    ///
    /// # Returns
    ///
    /// On success, a tuple is returned containing:
    /// - The process identifier of the image to run next (unchanged).
    /// - The thread identifier of the new main thread.
    /// - A pointer to the context information of the outgoing thread (the "from" side).
    /// - A pointer to the context information of the new thread (the "to" side).
    /// - An optional base address for the user-space thread data area of the new thread.
    ///
    /// On failure, an error is returned and the calling process is left unchanged.
    ///
    /// # Errors
    ///
    /// This function returns an error if the kernel process attempts to replace its image, the
    /// calling process is not single-threaded, the process owns resources that cannot survive an
    /// image replacement, lifecycle capacity is exhausted, or the new image cannot be prepared.
    ///
    /// # Panics
    ///
    /// This function panics in debug builds if `pid` does not identify the running process. It also
    /// panics if lifecycle delivery was disposed, the outgoing or replacement thread does not own
    /// the expected termination credit, the delivery sequence is exhausted, or the preallocated
    /// lifecycle queue is full.
    ///
    #[allow(clippy::type_complexity)]
    fn do_execv(
        &mut self,
        mm: &mut VirtMemoryManager,
        pid: ProcessIdentifier,
        elf_base: VirtualAddress,
        elf_len: usize,
        args: &str,
        env: &str,
    ) -> Result<
        (
            ProcessIdentifier,
            ThreadIdentifier,
            *mut ContextInformation,
            *mut ContextInformation,
            Option<VirtualAddress>,
        ),
        Error,
    > {
        // Check the running thread's kernel stack guard watermark before doing surgery.
        self.check_running_stack_guard();

        // The caller must be the running process.
        debug_assert!(
            self.get_running().state().pid() == pid,
            "execv() caller must be the running process"
        );

        // The kernel process must never execv.
        if pid == ProcessIdentifier::KERNEL {
            let reason: &str = "kernel process cannot execv";
            error!("{reason}");
            return Err(Error::new(ErrorCode::OperationNotPermitted, reason));
        }

        // Collapsing sibling threads into the new image is not supported; require a single thread.
        if !self.get_running().is_single_threaded() {
            let reason: &str = "execv() is not supported for multithreaded processes";
            error!("{reason} (pid={pid:?})");
            return Err(Error::new(ErrorCode::OperationNotPermitted, reason));
        }

        // Refuse to replace the image when the caller owns special resources that cannot be
        // carried across an image replacement (mmio/pmio/events/buffered mailbox messages).
        if self.get_running().state().has_special_resources() {
            let reason: &str = "caller owns special resources (mmio/pmio/events/mailbox)";
            error!("{reason} (pid={pid:?})");
            return Err(Error::new(ErrorCode::OperationNotPermitted, reason));
        }

        // The image is read through the page tables of the caller, so the pages of it that lie on a
        // stack, and that the thread never touched, are mapped first, as for kernel copies.
        self.get_running_mut()
            .state_mut()
            .back_stack_pages(elf_base, elf_len);

        let (reservation, (tid, next_tid, vmem, mut thread)): (
            ThreadLifecycleReservation,
            (ThreadIdentifier, ThreadIdentifier, Vmem, ReadyThread),
        ) = self.prepare_thread_lifecycle_creation(|manager| {
            // Reserve a thread identifier for the new image's main thread.
            let (tid, next_tid): (ThreadIdentifier, ThreadIdentifier) =
                manager.tm.try_next_tid()?;

            // Build the new address space and main thread while the calling image remains intact.
            let src_vmem: &Vmem = manager.get_running().state().vmem();
            let (vmem, thread): (Vmem, ReadyThread) = Self::build_user_image(
                mm,
                &manager.tm,
                src_vmem,
                tid,
                |mm, dst_vmem| mm.load_elf_from_user(dst_vmem, src_vmem, elf_base, elf_len),
                args,
                env,
                false,
                manager.interrupt_capable,
            )?;
            Ok((tid, next_tid, vmem, thread))
        })?;

        //==============================================================
        // Commit. Everything below is infallible.
        //==============================================================

        Ok(no_fail!(
            (
                ProcessIdentifier,
                ThreadIdentifier,
                *mut ContextInformation,
                *mut ContextInformation,
                Option<VirtualAddress>,
            ),
            {
                let termination_credit: ThreadLifecycleTerminationCredit =
                    self.delivery.commit_thread_creation(reservation);
                thread
                    .thread_state_mut()
                    .install_termination_credit(termination_credit);

                // Swap the address space and running thread in place, retiring the outgoing
                // thread.
                let (old_vmem, old_zombie, pending_termination, from_ctx, to_ctx, user_tda): (
                    Vmem,
                    ZombieThread,
                    PendingThreadTermination,
                    *mut ContextInformation,
                    *mut ContextInformation,
                    Option<VirtualAddress>,
                ) = self.get_running_mut().replace_image(vmem, thread);
                Self::commit_thread_termination(&mut self.delivery, pending_termination);

                // The new thread is now live; commit its reserved identifier.
                self.tm.commit_next_tid(next_tid);

                // The new image's main thread starts fresh, with no pending interrupt reason.
                self.interrupt_reason = None;

                // Defer reaping of the outgoing thread's kernel stack until after the switch (its
                // context is still needed as the "from" side of the switch).
                self.deferred_reap.push((pid, old_zombie));

                // Defer reclamation of the outgoing address space until after the switch loads the
                // new page directory (the outgoing one is still the active CR3 right now).
                self.deferred_exec_vmem.push(old_vmem);

                self.update_active_stack_guard();

                Ok((pid, tid, from_ctx, to_ctx, user_tda))
            }
        ))
    }

    ///
    /// # Description
    ///
    /// Terminates the calling process.
    ///
    /// # Parameters
    ///
    /// - `status`: Exit status.
    ///
    /// # Returns
    ///
    /// Returns a tuple containing:
    /// - The process identifier of the next thread to run.
    /// - The thread identifier of the next thread to run.
    /// - A pointer to the context information of the previous thread.
    /// - A pointer to the context information of the next thread.
    /// - An optional base address for the user-space thread data area of the next thread to run.
    ///
    /// # Panics
    ///
    /// This function panics if the kernel process attempts to exit, process-manager state cannot
    /// provide a running or ready process during the context switch, a terminating thread or
    /// process lacks its termination credit, lifecycle delivery was disposed, the delivery sequence
    /// is exhausted, or the preallocated lifecycle queue is full.
    ///
    fn do_exit(
        &mut self,
        status: ExitStatus,
    ) -> (
        ProcessIdentifier,
        ThreadIdentifier,
        *mut ContextInformation,
        *mut ContextInformation,
        Option<VirtualAddress>,
    ) {
        // Check the running thread's kernel stack guard watermark before switching away.
        self.check_running_stack_guard();

        let mut running_process: RunningProcess = self.take_running();
        trace!(
            "pid={:?}, tid={:?}, status={status:?}",
            running_process.state().pid(),
            running_process.get_tid(),
        );

        // Check if kernel is trying to exit.
        if running_process.state().pid() == ProcessIdentifier::KERNEL {
            panic!("kernel process cannot exit");
        }

        let purged_messages: usize = running_process.state_mut().purge_messages();
        self.note_messages_purged(purged_messages);

        // Clean up any pending rendezvous entries for this process and wake up counterpart
        // threads that would otherwise block forever.
        self.cleanup_rendezvous(running_process.state().pid(), "do_exit");

        // As in `terminate()`, the blocked threads of the process have yet to run to complete its
        // exit, so no stop signal may stop it from now on.
        running_process.state_mut().set_terminating();

        // Terminate the calling thread.
        let previous_context: *mut ContextInformation =
            match running_process.exit(status, &mut |pending| {
                Self::commit_thread_termination(&mut self.delivery, pending);
            }) {
                // The calling process still has runnable threads, put it in the list of ready processes.
                Ok((runnable_process, previous_context)) => {
                    self.ready.push_back(runnable_process);
                    previous_context
                },
                // The calling process has only sleeping threads left, put it in the list of zombies processes.
                Err((transition, previous_context)) => {
                    let zombie_process: ZombieProcess = self.commit_zombie_process(transition);
                    self.zombies.push_back(zombie_process);
                    previous_context
                },
            };

        // Schedule another thread to run.
        let next_process: RunnableProcess = self.take_earliest_ready();

        let (next_process, reason, next_context, user_tda): (
            RunningProcess,
            Option<InterruptReason>,
            *mut ContextInformation,
            Option<VirtualAddress>,
        ) = next_process.run();

        let next_pid: ProcessIdentifier = next_process.state().pid();
        let next_tid: ThreadIdentifier = next_process.get_tid();
        self.interrupt_reason = reason;
        self.running = Some(next_process);
        self.update_active_stack_guard();
        (next_pid, next_tid, previous_context, next_context, user_tda)
    }

    ///
    /// # Description
    ///
    /// Terminates the calling thread.
    ///
    /// # Parameters
    ///
    /// - `status`: Exit status.
    ///
    /// # Returns
    ///
    /// Returns a tuple containing:
    /// - The process identifier of the next thread to run.
    /// - The thread identifier of the next thread to run.
    /// - A pointer to the context information of the previous thread.
    /// - A pointer to the context information of the next thread.
    /// - An optional base address for the user-space thread data area of the next thread to run.
    ///
    /// # Panics
    ///
    /// This function panics if the kernel process attempts to exit a thread, process-manager state
    /// cannot provide a running or ready process during the context switch, the terminating thread
    /// or process lacks its termination credit, lifecycle delivery was disposed, the delivery
    /// sequence is exhausted, or the preallocated lifecycle queue is full.
    ///
    fn do_exit_thread(
        &mut self,
        status: ExitStatus,
    ) -> (
        ProcessIdentifier,
        ThreadIdentifier,
        Condvar,
        *mut ContextInformation,
        *mut ContextInformation,
        Option<VirtualAddress>,
    ) {
        // Check the running thread's kernel stack guard watermark before switching away.
        self.check_running_stack_guard();

        let exiting_tid: ThreadIdentifier = self.get_running().get_tid();
        // SAFETY: single-core system with interrupts disabled.
        unsafe { crate::ipc::bulk_pull::cleanup_thread(exiting_tid) };
        // SAFETY: single-core system with interrupts disabled.
        let orphaned_tids: ::alloc::vec::Vec<ThreadIdentifier> =
            unsafe { crate::ipc::rendezvous::cleanup_thread(exiting_tid) };
        for tid in orphaned_tids {
            if !self.interrupt_rendezvous_thread(tid) {
                warn!(
                    "do_exit_thread(): failed to interrupt orphaned rendezvous thread \
                     (tid={tid:?})"
                );
            }
        }

        let mut running_process: RunningProcess = self.take_running();

        trace!(
            "pid={:?}, tid={:?}, status={:?}",
            running_process.state().pid(),
            running_process.get_tid(),
            status
        );

        // Check if kernel is trying to exit.
        if running_process.state().pid() == ProcessIdentifier::KERNEL {
            panic!("kernel process cannot exit (status={status:?})");
        }

        let purged_messages: usize = running_process
            .state_mut()
            .purge_thread_messages(exiting_tid);
        self.note_messages_purged(purged_messages);

        // Terminate the calling thread and schedule another thread to run.
        let (join_cond, previous_context): (Condvar, *mut ContextInformation) =
            match running_process.exit_thread(status, &mut |pending| {
                Self::commit_thread_termination(&mut self.delivery, pending);
            }) {
                // The calling process still has runnable threads, put it in the list of ready processes.
                (Ok((join_cond, runnable_process, previous_context)), deferred_zombie) => {
                    let pid: ProcessIdentifier = runnable_process.state().pid();
                    self.ready.push_back(runnable_process);
                    if let Some(zombie) = deferred_zombie {
                        self.deferred_reap.push((pid, zombie));
                    }
                    (join_cond, previous_context)
                },
                // The calling process has only sleeping threads left, put it in the list of suspended processes.
                (Err(Ok((join_cond, sleeping_process, previous_context))), deferred_zombie) => {
                    let pid: ProcessIdentifier = sleeping_process.state().pid();
                    self.suspended.push_back(sleeping_process);
                    if let Some(zombie) = deferred_zombie {
                        self.deferred_reap.push((pid, zombie));
                    }
                    (join_cond, previous_context)
                },
                // The calling process has only zombie threads left, put it in the list of zombies processes.
                (Err(Err((join_cond, transition, previous_context))), deferred_zombie) => {
                    debug_assert!(
                        deferred_zombie.is_none(),
                        "deferred zombie must be None when no other threads remain"
                    );
                    let mut zombie_process: ZombieProcess = self.commit_zombie_process(transition);
                    let purged_messages: usize = zombie_process.state_mut().purge_messages();
                    self.note_messages_purged(purged_messages);
                    self.zombies.push_back(zombie_process);
                    (join_cond, previous_context)
                },
            };

        // Schedule another thread to run.
        let next_process: RunnableProcess = self.take_earliest_ready();

        let (next_process, reason, next_context, user_tda): (
            RunningProcess,
            Option<InterruptReason>,
            *mut ContextInformation,
            Option<VirtualAddress>,
        ) = next_process.run();

        let next_pid: ProcessIdentifier = next_process.state().pid();
        let next_tid: ThreadIdentifier = next_process.get_tid();
        self.interrupt_reason = reason;
        self.running = Some(next_process);
        self.update_active_stack_guard();
        (next_pid, next_tid, join_cond, previous_context, next_context, user_tda)
    }

    ///
    /// # Description
    ///
    /// Terminates a non-running process and marks its remaining threads for termination. From then
    /// on, stop signals no longer stop the process.
    ///
    /// # Parameters
    ///
    /// - `pid`: Identifier of the process to terminate.
    ///
    /// # Returns
    ///
    /// Upon successful completion, empty is returned. Otherwise, an error is returned instead.
    ///
    /// # Errors
    ///
    /// This function returns an [`ErrorCode::InvalidArgument`] error if `pid` identifies the kernel
    /// or running process, and an [`ErrorCode::NoSuchProcess`] error if the process does not exist.
    ///
    /// # Panics
    ///
    /// This function panics if an immediately terminating thread or process lacks its termination
    /// credit, lifecycle delivery was disposed, the delivery sequence is exhausted, or the
    /// preallocated lifecycle queue is full.
    ///
    pub fn terminate(&mut self, pid: ProcessIdentifier) -> Result<(), Error> {
        // Check if terminating kernel process.
        if pid == ProcessIdentifier::KERNEL {
            let reason: &str = "cannot terminate kernel process";
            error!("{reason}");
            return Err(Error::new(ErrorCode::InvalidArgument, reason));
        }

        // Check if target process is running.
        if self.running.is_some() && self.get_running().state().pid() == pid {
            let reason: &str = "cannot terminate running process";
            error!("{reason}");
            return Err(Error::new(ErrorCode::InvalidArgument, reason));
        }

        // Clean up any pending rendezvous entries for the terminated process and wake up
        // counterpart threads that would otherwise block forever.
        self.cleanup_rendezvous(pid, "terminate");

        // Mark the doomed process as terminating, which also continues it, so that it can run its
        // own termination: the scheduler skips a process that is stopped, now or by a later
        // signal, which could then never complete its exit.
        if let Ok(mut process) = self.find_process_mut(pid) {
            process.state_mut().set_terminating();
        }

        // Check if target process is ready.
        if let Some(process) = self.ready.iter().position(|p| p.state().pid() == pid) {
            let process: RunnableProcess = self.ready.remove(process);
            match process.terminate(&mut |pending| {
                Self::commit_thread_termination(&mut self.delivery, pending);
            }) {
                Ok(interrupted_process) => {
                    let runnable_process: RunnableProcess = interrupted_process.resume();
                    self.ready.push_back(runnable_process);
                    return Ok(());
                },
                Err(transition) => {
                    let zombie_process: ZombieProcess = self.commit_zombie_process(transition);
                    self.zombies.push_back(zombie_process);
                    return Ok(());
                },
            }
        }

        // Check if target process is suspended.
        if let Some(process) = self.suspended.iter().position(|p| p.state().pid() == pid) {
            let process: SleepingProcess = self.suspended.remove(process);
            let process: InterruptedProcess = process.terminate();
            self.interrupted.push_back(process);
            return Ok(());
        }

        // Check if target process is already interrupted.
        if let Some(process) = self.interrupted.iter().position(|p| p.state().pid() == pid) {
            let process: InterruptedProcess = self.interrupted.remove(process);
            self.interrupted.push_back(process.terminate());
            return Ok(());
        }

        let reason: &str = "process not found";
        error!("{reason}");
        Err(Error::new(ErrorCode::NoSuchProcess, reason))
    }

    ///
    /// # Description
    ///
    /// Sets/clears a capability of a process on behalf of that same process.
    ///
    /// Acquiring a capability is authorized by the [`ProcessRole`] that the kernel assigned to the
    /// process when it created it, an authority that cannot itself be obtained through this
    /// function. Only processes that the kernel spawned directly (the init process and registered
    /// system daemons) may acquire capabilities; a process forked from a user process may not, so
    /// it cannot escalate its own privileges. Relinquishing a capability is always permitted,
    /// because it can only reduce the privileges of the process.
    ///
    /// # Parameters
    ///
    /// - `pid`: Identifier of the process whose capability is set/cleared, which is also the
    ///   process requesting the change.
    /// - `capability`: Capability to set/clear.
    /// - `set`: Set capability if true, clear capability if false.
    ///
    /// # Returns
    ///
    /// Upon successful completion, empty is returned. Otherwise, an error code is returned instead.
    ///
    /// # Errors
    ///
    /// This function fails with the following error codes:
    ///
    /// - [`ErrorCode::NoSuchProcess`]: `pid` does not identify an existing process.
    /// - [`ErrorCode::PermissionDenied`]: `set` is true and the process is not allowed to acquire
    ///   capabilities.
    /// - [`ErrorCode::ResourceBusy`]: `set` is true and the capability is already set.
    /// - [`ErrorCode::NoSuchEntry`]: `set` is false and the capability is not set.
    ///
    pub fn capctl(
        &mut self,
        pid: ProcessIdentifier,
        capability: Capability,
        set: bool,
    ) -> Result<(), Error> {
        // Authorize acquisitions before borrowing the target process mutably.
        if set {
            let parent: ProcessIdentifier = self.find_process(pid)?.state().ppid();
            let role: ProcessRole = self.classify_role(pid, parent);
            if !Self::may_acquire_capabilities(role) {
                let reason: &str = "process is not allowed to acquire capabilities";
                error!("{reason} (pid={pid:?}, role={role:?}, capability={capability:?})");
                return Err(Error::new(ErrorCode::PermissionDenied, reason));
            }
        }

        let mut process: ProcessRefMut = self.find_process_mut(pid)?;

        // Check whether the capability should be set or cleared.
        if set {
            // Check if capability is already set.
            if process.state_mut().has_capability(capability) {
                let reason: &str = "capability already set";
                error!("{reason}");
                return Err(Error::new(ErrorCode::ResourceBusy, reason));
            }
            process.state_mut().set_capability(capability);
        } else {
            // Check if capability is not set.
            if !process.state_mut().has_capability(capability) {
                let reason: &str = "capability not set";
                error!("{reason}");
                return Err(Error::new(ErrorCode::NoSuchEntry, reason));
            }
            process.state_mut().clear_capability(capability);
        }

        Ok(())
    }

    ///
    /// # Description
    ///
    /// Handles an FPU exception by saving and restoring the FPU state of the current and previous
    /// FPU owner threads.
    ///
    /// # Returns
    ///
    /// Upon successful completion, empty is returned. Otherwise, an error code is returned instead.
    ///
    pub fn handle_fpu_exception(&mut self) -> Result<(), Error> {
        use crate::{
            hal::arch::x86::cpu::FpuState,
            pm::{
                process::manager::r#unsafe::{
                    CURRENT_TID,
                    FPU_OWNER_TID,
                },
                ORDER,
            },
        };

        // Clear CR0.TS to re-enable FPU/SSE instructions.
        unsafe { hal::arch::clear_task_switched() };

        let current_tid: ThreadIdentifier = CURRENT_TID.load(ORDER).into();

        let current_fpu_state: *mut FpuState =
            match self.get_running_mut().find_thread_mut(current_tid) {
                Some(mut running) => running.thread_state_mut().fpu_state_mut(),
                None => {
                    let reason: &str = "no running process";
                    error!("{reason} (tid={current_tid:?})");
                    return Err(Error::new(ErrorCode::NoSuchEntry, reason));
                },
            };

        let previous_fpu_owner: ThreadIdentifier = FPU_OWNER_TID.load(ORDER).into();

        let previous_fpu_state: Option<*mut FpuState> = if previous_fpu_owner == current_tid {
            // Current thread is already the FPU owner, nothing to do.
            return Ok(());
        } else {
            match self.find_thread_mut(previous_fpu_owner) {
                Ok(mut thread) => Some(thread.thread_state_mut().fpu_state_mut()),
                _ => None,
            }
        };

        // Save the previous thread's FPU state if there was a previous owner that used FPU.
        if let Some(prev_state) = previous_fpu_state {
            unsafe { FpuState::save(prev_state) };
        }

        // Current thread has used FPU before, restore its state.
        unsafe { FpuState::restore(current_fpu_state) };

        FPU_OWNER_TID.store(current_tid.into(), ORDER);

        Ok(())
    }

    fn interrupt_reason(&mut self) -> Option<InterruptReason> {
        self.interrupt_reason.take()
    }

    fn pop_zombie_process(
        &mut self,
    ) -> Option<(VecDeque<ZombieThread>, Box<ProcessState>, ExitStatus)> {
        if let Some(zombie) = self.zombies.pop_front() {
            let (zombie_threads, state, status): (
                NonEmptyVecDeque<ZombieThread>,
                Box<ProcessState>,
                ExitStatus,
            ) = zombie.bury();
            let (mut more_zombie_threads, zombie_thread): (VecDeque<ZombieThread>, ZombieThread) =
                zombie_threads.pop_front();
            more_zombie_threads.push_front(zombie_thread);

            // The kernel process is never reaped, so live_count must stay at least 1.
            if self.live_count <= 1 {
                unreachable!("live_count underflow: kernel process must always remain counted");
            }
            self.live_count -= 1;

            Some((more_zombie_threads, state, status))
        } else {
            None
        }
    }

    #[allow(clippy::type_complexity)]
    fn try_join_thread(
        &mut self,
        pid: ProcessIdentifier,
        tid: ThreadIdentifier,
        retval: VirtualAddress,
    ) -> Result<ZombieThread, Result<Condvar, Error>> {
        match self.find_process_mut(pid).map_err(Err)? {
            ProcessRefMut::Running(process) => process.try_join_thread(tid, retval),
            ProcessRefMut::Runnable(_) => {
                let reason: &str = "process is runnable";
                error!("{reason} (pid={pid:?}, tid={tid:?})");
                Err(Err(Error::new(ErrorCode::OperationNotPermitted, reason)))
            },
            ProcessRefMut::Sleeping(_) => {
                let reason: &str = "process is sleeping";
                error!("{reason} (pid={pid:?}, tid={tid:?})");
                Err(Err(Error::new(ErrorCode::OperationNotPermitted, reason)))
            },
            ProcessRefMut::Interrupted(_) => {
                let reason: &str = "process is interrupted";
                error!("{reason} (pid={pid:?}, tid={tid:?})");
                Err(Err(Error::new(ErrorCode::OperationNotPermitted, reason)))
            },
            ProcessRefMut::Zombie(_) => {
                let reason: &str = "process is a zombie";
                error!("{reason} (pid={pid:?}, tid={tid:?})");
                Err(Err(Error::new(ErrorCode::OperationNotPermitted, reason)))
            },
        }
    }

    ///
    /// # Description
    ///
    /// Detaches a thread in the calling process. A detached thread is auto-harvested when it exits.
    ///
    /// # Parameters
    ///
    /// - `pid`: Process identifier of the calling process.
    /// - `tid`: Thread identifier of the thread to detach.
    ///
    /// # Returns
    ///
    /// On success, returns `Ok(None)` if the thread was marked detached, or `Ok(Some(zombie))` if
    /// the thread was already a zombie and should be harvested immediately. On failure, returns an
    /// error.
    ///
    fn do_detach_thread(
        &mut self,
        pid: ProcessIdentifier,
        tid: ThreadIdentifier,
    ) -> Result<Option<ZombieThread>, Error> {
        match self.find_process_mut(pid) {
            Ok(ProcessRefMut::Running(process)) => process.detach_thread(tid),
            Ok(_process_ref) => {
                let reason: &str = "process is not running";
                error!("{reason} (pid={pid:?}, tid={tid:?})");
                Err(Error::new(ErrorCode::OperationNotPermitted, reason))
            },
            Err(error) => Err(error),
        }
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
    /// On success, the mutex that is associated with the given address is returned. If no mutex is
    /// associated with the given address, a new mutex is created and returned. On failure, an error
    /// is returned instead.
    ///
    fn lookup_mutex(&mut self, mutex_addr: MutexAddress) -> Result<Mutex, Error> {
        self.get_running_mut().state_mut().get_mutex(mutex_addr)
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
    fn lookup_cond(&mut self, cond_addr: ConditionAddress) -> Result<Condvar, Error> {
        self.get_running_mut().state_mut().get_cond(cond_addr)
    }

    ///
    /// # Description
    ///
    /// Releases a condition variable previously acquired by the calling thread.
    ///
    /// # Parameters
    ///
    /// - `cond_addr`: Address of the condition variable.
    ///
    /// # Returns
    ///
    /// Upon successful completion, empty is returned. Otherwise, an error is returned instead.
    ///
    fn release_cond(&mut self, cond_addr: ConditionAddress) -> Result<(), Error> {
        self.get_running_mut().state_mut().put_cond(cond_addr)
    }

    ///
    /// # Description
    ///
    /// Stores a mutex guard in the calling thread.
    ///
    /// # Parameters
    ///
    /// - `mutex_addr`: Address of the mutex.
    /// - `guard`: Mutex guard to store.
    ///
    fn store_mutex_guard(&mut self, mutex_addr: MutexAddress, guard: MutexGuard) {
        self.get_running_mut()
            .running_mut()
            .put_mutex_guard(mutex_addr, guard);
    }

    ///
    /// # Description
    ///
    /// Takes a mutex guard from a thread.
    ///
    /// # Parameters
    ///
    /// - `pid`: Process identifier.
    /// - `tid`: Thread identifier.
    /// - `mutex_addr`: Address of the mutex.
    ///
    /// # Returns
    ///
    /// Upon successful completion, the mutex guard is returned. Otherwise, an error is returned
    /// instead.
    ///
    fn remove_mutex_guard(
        &mut self,
        pid: ProcessIdentifier,
        tid: ThreadIdentifier,
        mutex_addr: MutexAddress,
    ) -> Result<MutexGuard, Error> {
        let mutex_guard: MutexGuard = match self
            .get_running_mut()
            .running_mut()
            .take_mutex_guard(mutex_addr)
        {
            Some(mutex_guard) => mutex_guard,
            None => {
                let reason: &str = "thread does not own mutex";
                error!("{reason} (pid={pid:?}, tid={tid:?})");
                return Err(Error::new(ErrorCode::OperationNotPermitted, reason));
            },
        };

        Ok(mutex_guard)
    }

    ///
    /// # Description
    ///
    /// Reserves the next process identifier, performing a checked increment.
    ///
    /// # Returns
    ///
    /// Upon success, this function returns a tuple containing the reserved [`ProcessIdentifier`]
    /// and the next [`ProcessIdentifier`] value. The caller must commit the next identifier by
    /// updating `self.next_pid` after all fallible operations have succeeded.
    ///
    /// # Errors
    ///
    /// This function returns an error if the process identifier would overflow.
    ///
    /// # Notes
    ///
    /// - Process identifiers are deliberately never recycled: the daemon-role registry
    ///   (`daemon_pids`), which also authorizes capability acquisition, and identifier-addressed
    ///   messages rely on an identifier never being reassigned to another process. The number of
    ///   live processes is bounded instead by [`config::kernel::MAX_PROCESSES`], which callers
    ///   enforce before reserving an identifier. Exhausting the identifier space takes about 2^31
    ///   process creations, after which creation fails rather than wrapping around.
    ///
    fn try_next_pid(&self) -> Result<(ProcessIdentifier, ProcessIdentifier), Error> {
        let pid: ProcessIdentifier = self.next_pid;
        let raw_pid: i32 = i32::from(pid);
        let next_raw_pid: i32 = match raw_pid.checked_add(1) {
            Some(val) => val,
            None => {
                let reason: &str = "process identifier overflow";
                error!("{reason} (next_pid={raw_pid:?})");
                return Err(Error::new(ErrorCode::ValueOverflow, reason));
            },
        };
        Ok((pid, ProcessIdentifier::from(next_raw_pid)))
    }

    fn take_earliest_ready(&mut self) -> RunnableProcess {
        // Select the ready process with the earliest admission time, skipping job-control *stopped*
        // processes (which remain on the ready list but must not run until continued by `SIGCONT`).
        // The kernel process is never stopped and is always runnable, so a non-stopped candidate
        // always exists.
        let mut selected: Option<(usize, SystemTime)> = None;
        for (i, process) in self.ready.iter().enumerate() {
            if process.state().is_stopped() {
                continue;
            }
            let process_admission_time: SystemTime = process.earliest_admission_time();
            match selected {
                Some((_, earliest)) if earliest <= process_admission_time => {},
                _ => selected = Some((i, process_admission_time)),
            }
        }

        let index: usize = selected
            .expect("there should always be a non-stopped process ready to run")
            .0;

        // Remove the selected process from the list of ready processes.
        self.ready.remove(index)
    }

    ///
    /// # Description
    ///
    /// Checks the running thread's kernel stack guard watermark for corruption.
    /// If corrupted, logs an error and halts the VM immediately.
    ///
    /// # Returns
    ///
    /// `true` if the watermark was checked, or `false` if the check was skipped because the running
    /// thread serves an exception.
    ///
    fn check_running_stack_guard(&self) -> bool {
        // Skip when the running thread serves an exception: its stack may already be overflowed
        // and the halt path would aggravate the situation by consuming more stack.
        if Self::is_serving_exception() {
            return false;
        }

        if let Some(ref running) = self.running {
            if let Err(_e) = running.check_guard_watermark() {
                // Do NOT panic here. A panic formats debug information via core::fmt, which
                // allocates a large stack frame. When this function is called from do_schedule
                // (invoked by the timer interrupt handler), the kernel stack is already near its
                // limit. The additional stack consumed by panic formatting can corrupt page
                // directory entries, triggering a recursive exception cascade (triple fault).
                //
                // Instead, log a fixed-size message and halt immediately. The error! macro and
                // platform::shutdown use minimal stack compared to panic! formatting.
                error!(
                    "stack overflow detected: tid={:?}, pid={:?}",
                    running.get_tid(),
                    running.state().pid(),
                );
                platform::shutdown(ExitStatus::STACK_OVERFLOW_WATERMARK.into());
            }
        }

        true
    }

    ///
    /// # Description
    ///
    /// Updates the assembly-level stack overflow guard to match the currently-active kernel stack.
    /// Called after setting `self.running` in every scheduling path.
    ///
    fn update_active_stack_guard(&self) {
        #[cfg(feature = "exception-stack-guard")]
        {
            if let Some(ref running) = self.running {
                if let Some(threshold) = running.guard_threshold() {
                    crate::mm::kstack::set_active_guard(threshold);
                    return;
                }
            }

            // When there is no running process or no guard threshold, clear the guard so that
            // a stale threshold from a previous stack does not trigger a false overflow.
            crate::mm::kstack::set_active_guard(0);
        }
    }

    ///
    /// # Description
    ///
    /// Cleans up pending rendezvous push/pull entries for a process and wakes up counterpart
    /// threads that would otherwise block forever. This is called during both voluntary exit
    /// (`do_exit`) and forced termination (`terminate`).
    ///
    /// # Parameters
    ///
    /// - `pid`: Process identifier of the exiting/terminated process.
    /// - `caller`: Label used in log messages to identify the call site.
    ///
    fn cleanup_rendezvous(&mut self, pid: ProcessIdentifier, caller: &str) {
        // SAFETY: single-core system with interrupts disabled.
        unsafe { crate::ipc::bulk_pull::cleanup_process(pid) };
        // SAFETY: single-core system with interrupts disabled.
        let orphaned_tids: ::alloc::vec::Vec<ThreadIdentifier> =
            unsafe { crate::ipc::rendezvous::cleanup_process(pid) };
        for tid in orphaned_tids {
            if !self.interrupt_rendezvous_thread(tid) {
                warn!("{caller}(): failed to interrupt orphaned rendezvous thread (tid={tid:?})");
            }
        }
    }

    ///
    /// # Description
    ///
    /// Interrupts a sleeping rendezvous thread so its kernel call returns an error.
    ///
    /// # Parameters
    ///
    /// - `tid`: Identifier of the sleeping counterpart thread.
    ///
    /// # Returns
    ///
    /// `true` is returned if the thread was interrupted. Otherwise, `false` is returned.
    ///
    fn interrupt_rendezvous_thread(&mut self, tid: ThreadIdentifier) -> bool {
        self.resume_sleeping_thread(tid, Some(InterruptReason::TimedOut))
    }

    fn take_running(&mut self) -> RunningProcess {
        // NOTE: it is safe to call unwrap because there is always a process running.
        self.running.take().expect("the kernel should be running")
    }

    fn get_running(&self) -> &RunningProcess {
        // NOTE: it is safe to call unwrap because there is always a process running.
        self.running.as_ref().expect("the kernel should be running")
    }

    fn get_running_mut(&mut self) -> &mut RunningProcess {
        // NOTE: it is safe to call unwrap because there is always a process running.
        self.running.as_mut().expect("the kernel should be running")
    }

    fn find_process(&self, pid: ProcessIdentifier) -> Result<ProcessRef<'_>, Error> {
        if self.get_running().state().pid() == pid {
            Ok(ProcessRef::Running(self.get_running()))
        } else if let Some(process) = self.ready.iter().find(|p| p.state().pid() == pid) {
            Ok(ProcessRef::Runnable(process))
        } else if let Some(process) = self.suspended.iter().find(|p| p.state().pid() == pid) {
            Ok(ProcessRef::Sleeping(process))
        } else if let Some(process) = self.interrupted.iter().find(|p| p.state().pid() == pid) {
            Ok(ProcessRef::Interrupted(process))
        } else if let Some(process) = self.zombies.iter().find(|p| p.state().pid() == pid) {
            Ok(ProcessRef::Zombie(process))
        } else {
            let reason: &str = "process not found";
            error!("{reason} (pid={pid:?})");
            Err(Error::new(ErrorCode::NoSuchProcess, reason))
        }
    }

    fn find_process_mut(&mut self, pid: ProcessIdentifier) -> Result<ProcessRefMut<'_>, Error> {
        if self.get_running_mut().state().pid() == pid {
            Ok(ProcessRefMut::Running(self.get_running_mut()))
        } else if let Some(process) = self.ready.iter_mut().find(|p| p.state().pid() == pid) {
            Ok(ProcessRefMut::Runnable(process))
        } else if let Some(process) = self.suspended.iter_mut().find(|p| p.state().pid() == pid) {
            Ok(ProcessRefMut::Sleeping(process))
        } else if let Some(process) = self.interrupted.iter_mut().find(|p| p.state().pid() == pid) {
            Ok(ProcessRefMut::Interrupted(process))
        } else if let Some(process) = self.zombies.iter_mut().find(|p| p.state().pid() == pid) {
            Ok(ProcessRefMut::Zombie(process))
        } else {
            let reason: &str = "process not found";
            error!("{reason} (pid={pid:?})");
            Err(Error::new(ErrorCode::NoSuchProcess, reason))
        }
    }

    ///
    /// # Description
    ///
    /// Finds a process by looking for a thread identifier.
    ///
    /// # Parameters
    ///
    /// - `tid`: Thread identifier to search for.
    ///
    /// # Returns
    ///
    /// Upon successful completion, a mutable reference to the process containing the thread is
    /// returned.  Otherwise, an error code is returned instead.
    ///
    fn find_process_by_tid(&mut self, tid: ThreadIdentifier) -> Result<ProcessRefMut<'_>, Error> {
        if self.get_running_mut().find_thread(tid).is_some() {
            Ok(ProcessRefMut::Running(self.get_running_mut()))
        } else if let Some(process) = self.ready.iter_mut().find(|p| p.find_thread(tid).is_some()) {
            Ok(ProcessRefMut::Runnable(process))
        } else if let Some(process) = self
            .suspended
            .iter_mut()
            .find(|p| p.find_thread(tid).is_some())
        {
            Ok(ProcessRefMut::Sleeping(process))
        } else if let Some(process) = self
            .interrupted
            .iter_mut()
            .find(|p| p.find_thread(tid).is_some())
        {
            Ok(ProcessRefMut::Interrupted(process))
        } else if let Some(process) = self
            .zombies
            .iter_mut()
            .find(|p| p.find_thread(tid).is_some())
        {
            Ok(ProcessRefMut::Zombie(process))
        } else {
            let reason: &str = "thread not found";
            error!("{reason} (tid={tid:?})");
            Err(Error::new(ErrorCode::NoSuchEntry, reason))
        }
    }

    ///
    /// # Description
    ///
    /// Ensures that a thread identifier names a live thread that can participate in a rendezvous.
    ///
    /// # Parameters
    ///
    /// - `tid`: Thread identifier to validate.
    ///
    /// # Returns
    ///
    /// Upon success, empty is returned.
    ///
    /// # Errors
    ///
    /// This function returns [`ErrorCode::NoSuchEntry`] if the thread does not exist or is a
    /// zombie.
    ///
    pub fn ensure_live_thread(&mut self, tid: ThreadIdentifier) -> Result<(), Error> {
        let mut process: ProcessRefMut = self.find_process_by_tid(tid)?;
        if matches!(&process, ProcessRefMut::Zombie(_))
            || matches!(process.find_thread_mut(tid), Some(ThreadRefMut::Zombie(_)) | None)
        {
            let reason: &str = "rendezvous destination thread is not live";
            return Err(Error::new(ErrorCode::NoSuchEntry, reason));
        }
        Ok(())
    }

    ///
    /// # Description
    ///
    /// Returns whether a thread currently sleeps inside a blocking kernel operation.
    ///
    /// # Parameters
    ///
    /// - `tid`: Thread identifier to inspect.
    ///
    /// # Returns
    ///
    /// `true` is returned if the thread is sleeping. Otherwise, `false` is returned.
    ///
    pub fn is_thread_sleeping(&self, tid: ThreadIdentifier) -> bool {
        self.find_sleeping_thread(tid).is_some()
    }

    ///
    /// # Description
    ///
    /// Finds a thread.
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
    fn find_thread_mut(&mut self, tid: ThreadIdentifier) -> Result<ThreadRefMut<'_>, Error> {
        // Search thread in the running process.
        if let Some(thread) = self.running.as_mut() {
            if let Some(thread) = thread.find_thread_mut(tid) {
                return Ok(thread);
            }
        }

        // Search thread in the list of ready processes.
        for process in self.ready.iter_mut() {
            if let Some(thread) = process.find_thread_mut(tid) {
                return Ok(thread);
            }
        }

        // Search thread in the list of sleeping processes.
        for process in self.suspended.iter_mut() {
            if let Some(thread) = process.find_thread_mut(tid) {
                return Ok(thread);
            }
        }

        // Search thread in the list of interrupted processes.
        for process in self.interrupted.iter_mut() {
            if let Some(thread) = process.find_thread_mut(tid) {
                return Ok(thread);
            }
        }

        // Search thread in the list of zombie processes.
        for process in self.zombies.iter_mut() {
            if let Some(thread) = process.find_thread_mut(tid) {
                return Ok(thread);
            }
        }

        // The thread may have already been reaped while a lookup was in flight (e.g. an FPU-owner
        // lookup after the owning thread exited). This is an expected, benign race, so it is logged
        // at TRACE rather than ERROR while still returning NoSuchEntry for callers to handle.
        let reason: &str = "thread not found";
        trace!("{reason} (tid={tid:?})");
        Err(Error::new(ErrorCode::NoSuchEntry, reason))
    }

    ///
    /// # Description
    ///
    /// Notes that a message was posted.
    ///
    /// # Parameters
    ///
    /// None.
    ///
    /// # Returns
    ///
    /// An error if and only if incrementing by one would overflow the number of buffered messages.
    ///
    pub fn note_message_posted(&mut self) -> Result<(), Error> {
        match self.number_buffered_messages.checked_add(1) {
            Some(n) => {
                self.number_buffered_messages = n;
                Ok(())
            },
            None => {
                error!("number of buffered messages overflowed");
                Err(Error::new(ErrorCode::ValueOverflow, "number of buffered messages overflowed"))
            },
        }
    }

    ///
    /// # Description
    ///
    /// Notes that a message was received.
    ///
    /// # Parameters
    ///
    /// None.
    ///
    /// # Returns
    ///
    /// An error if and only if decrementing by one would underflow the number of buffered messages.
    ///
    pub fn note_message_received(&mut self) -> Result<(), Error> {
        match self.number_buffered_messages.checked_sub(1) {
            Some(n) => {
                self.number_buffered_messages = n;
                Ok(())
            },
            None => {
                error!("number of buffered messages underflowed");
                Err(Error::new(
                    ErrorCode::InvalidArgument,
                    "number of buffered messages underflowed",
                ))
            },
        }
    }

    /// Removes purged messages from the global buffered-message count.
    fn note_messages_purged(&mut self, purged_messages: usize) {
        match self.number_buffered_messages.checked_sub(purged_messages) {
            Some(n) => self.number_buffered_messages = n,
            None => {
                error!(
                    "number of buffered messages underflowed while purging (buffered={}, \
                     purged={})",
                    self.number_buffered_messages, purged_messages
                );
                self.number_buffered_messages = 0;
            },
        }
    }

    ///
    /// # Description
    ///
    /// Returns the number of messages that have been posted but not yet received.
    ///
    /// # Parameters
    ///
    /// None.
    ///
    /// # Returns
    ///
    /// The count of buffered messages.
    ///
    #[cfg(feature = "stdio")]
    pub fn number_buffered_messages(&self) -> usize {
        self.number_buffered_messages
    }

    ///
    /// # Description
    ///
    /// Returns the ID of the calling process.
    ///
    /// # Returns
    ///
    /// The ID of the calling process.
    ///
    pub fn get_pid(&self) -> ProcessIdentifier {
        self.get_running().state().pid()
    }

    ///
    /// # Description
    ///
    /// Returns the ID of the parent of the calling process.
    ///
    /// # Returns
    ///
    /// The ID of the parent of the calling process.
    ///
    pub fn get_ppid(&self) -> ProcessIdentifier {
        self.get_running().state().ppid()
    }

    ///
    /// # Description
    ///
    /// Returns the ID of the calling thread.
    ///
    /// # Returns
    ///
    /// The ID of the calling thread.
    ///
    pub fn get_tid(&self) -> ThreadIdentifier {
        self.get_running().get_tid()
    }

    /// Returns the running thread's caught-signal delivery epoch, modulo 2^32.
    pub fn get_signal_epoch(&self) -> u32 {
        self.get_running().get_signal_epoch()
    }

    pub fn has_capability(
        &self,
        pid: ProcessIdentifier,
        capability: Capability,
    ) -> Result<bool, Error> {
        Ok(self.find_process(pid)?.state().has_capability(capability))
    }

    pub fn vmcopy_from_user(
        &mut self,
        pid: ProcessIdentifier,
        dst: VirtualAddress,
        src: VirtualAddress,
        size: usize,
    ) -> Result<(), Error> {
        self.find_process_mut(pid)?
            .state_mut()
            .copy_from_user_unaligned(dst, src, size)
    }

    pub fn vmcopy_to_user(
        &mut self,
        pid: ProcessIdentifier,
        dst: VirtualAddress,
        src: VirtualAddress,
        size: usize,
    ) -> Result<(), Error> {
        self.find_process_mut(pid)?
            .state_mut()
            .copy_to_user_unaligned(dst, src, size)
    }

    ///
    /// # Description
    ///
    /// Asserts whether a memory region lies entirely in the user space of a process, and every page
    /// that backs it is mapped and writable (see [`Vmem::is_user_region_writable`]), once the pages
    /// of the region that lie on a stack and are not mapped yet are mapped (see
    /// [`ProcessState::check_user_region_writable`]).
    ///
    /// # Parameters
    ///
    /// - `pid`: Process identifier.
    /// - `start`: Starting virtual address of the region.
    /// - `size`: Size of the region in bytes.
    ///
    /// # Returns
    ///
    /// `true` if the region is mapped and writable in the user space of the process, `false`
    /// otherwise, including when the process does not exist.
    ///
    pub fn is_user_region_writable(
        &mut self,
        pid: ProcessIdentifier,
        start: VirtualAddress,
        size: usize,
    ) -> bool {
        self.find_process_mut(pid)
            .map(|mut process: ProcessRefMut<'_>| {
                process
                    .state_mut()
                    .check_user_region_writable(start, size)
                    .is_some()
            })
            .unwrap_or(false)
    }

    ///
    /// # Description
    ///
    /// Prepares a memory region in the user space of a process to be written by the kernel, as the
    /// host I/O backend writes the reply of a bulk pull, or a kernel call writes an output buffer:
    /// checks that the region is mapped and writable (see [`Vmem::is_user_region_writable`]), once
    /// the pages of the region that lie on a stack and are not mapped yet are mapped, and gives its
    /// copy-on-write pages frames of their own, so that the write changes neither a read-only page
    /// nor a page that the process shares with another one.
    ///
    /// # Parameters
    ///
    /// - `pid`: Process identifier.
    /// - `start`: Starting virtual address of the region.
    /// - `size`: Size of the region in bytes.
    ///
    /// # Returns
    ///
    /// Upon successful completion, empty is returned. Upon failure, an error is returned instead.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::BadAddress`]: The region does not lie entirely in mapped and writable pages
    ///   of the user space of the process. Nothing is changed in this case.
    /// - [`ErrorCode::NoSuchProcess`]: The process does not exist.
    /// - Any error of [`Vmem::resolve_cow_for_region`] (for example, when a copy-on-write page of
    ///   the region cannot be resolved for lack of memory).
    ///
    pub fn prepare_user_region_for_write(
        &mut self,
        pid: ProcessIdentifier,
        start: VirtualAddress,
        size: usize,
    ) -> Result<(), Error> {
        let mut process: ProcessRefMut<'_> = self.find_process_mut(pid)?;
        let state: &mut ProcessState = process.state_mut();
        match state.check_user_region_writable(start, size) {
            Some(true) => state.vmem_mut().resolve_cow_for_region(start, size),
            Some(false) => Ok(()),
            None => {
                let reason: &str = "memory region is not mapped and writable";
                error!("{reason} (pid={pid:?}, start={start:?}, size={size:?})");
                Err(Error::new(ErrorCode::BadAddress, reason))
            },
        }
    }

    ///
    /// # Description
    ///
    /// Prepares a memory region in the user space of a process to be read through its frames, as
    /// the host I/O backend reads the buffer of a bulk push: maps the pages of the region that lie
    /// on a stack and are not mapped yet (see [`ProcessState::back_stack_pages`]), so that the
    /// translation of the region does not fail on a page that its thread never touched. The
    /// region itself is not checked, as its translation does that. For a region that lies on no
    /// stack, this costs a comparison per stack.
    ///
    /// # Parameters
    ///
    /// - `pid`: Process identifier.
    /// - `start`: Starting virtual address of the region.
    /// - `size`: Size of the region in bytes.
    ///
    /// # Returns
    ///
    /// Upon successful completion, empty is returned. Upon failure, an error is returned instead.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::NoSuchProcess`]: The process does not exist.
    ///
    pub fn prepare_user_region_for_read(
        &mut self,
        pid: ProcessIdentifier,
        start: VirtualAddress,
        size: usize,
    ) -> Result<(), Error> {
        self.find_process_mut(pid)?
            .state_mut()
            .back_stack_pages(start, size);
        Ok(())
    }

    ///
    /// # Description
    ///
    /// Copies data directly between the user spaces of two processes.
    ///
    /// The copy writes the destination through the physical alias of its frames, which bypasses
    /// the page-table permissions, so it writes only a destination that its process could write
    /// too: every page of it must be mapped and writable, or copy-on-write (see
    /// [`Vmem::is_user_region_writable`]), and every page of the source must be mapped. Both are
    /// checked before anything is written. The copy-on-write pages of the destination then get
    /// frames of their own, so that the copy does not change the process that shares them. A page
    /// of either region that lies on a stack but is not mapped yet is mapped first (see
    /// [`ProcessState::back_stack_pages`]).
    ///
    /// # Parameters
    ///
    /// - `src_pid`: Source process identifier.
    /// - `src`: Source address in `src_pid`'s user space.
    /// - `dst_pid`: Destination process identifier.
    /// - `dst`: Destination address in `dst_pid`'s user space.
    /// - `size`: Number of bytes to copy.
    ///
    /// # Returns
    ///
    /// Upon successful completion, empty is returned. On failure, an error is returned instead.
    ///
    /// # Errors
    ///
    /// This function fails with the following error codes, before it writes anything:
    /// - [`ErrorCode::InvalidArgument`]: The size of the copy is zero.
    /// - [`ErrorCode::BadAddress`]: The source region does not lie entirely in mapped pages of the
    ///   user space of its process.
    /// - [`ErrorCode::BadAddress`]: The destination region does not lie entirely in mapped and
    ///   writable pages of the user space of its process.
    /// - [`ErrorCode::NoSuchProcess`]: A process does not exist.
    /// - Any error of [`Vmem::resolve_cow_for_region`] (for example, when a copy-on-write page of
    ///   the destination cannot be resolved for lack of memory).
    ///
    pub fn vmcopy_user_to_user(
        &mut self,
        src_pid: ProcessIdentifier,
        src: VirtualAddress,
        dst_pid: ProcessIdentifier,
        dst: VirtualAddress,
        size: usize,
    ) -> Result<(), Error> {
        // Stacks are looked up only once a region turns out not to be mapped, so that copies
        // between mapped pages cost nothing more. A retry follows only a mapped page, so the
        // retries end.
        loop {
            let (pid, start, reason): (ProcessIdentifier, VirtualAddress, &str) =
                match self.try_vmcopy_user_to_user(src_pid, src, dst_pid, dst, size)? {
                    None => return Ok(()),
                    Some(UnmappedRegion::Source) => {
                        (src_pid, src, "source memory region is not mapped")
                    },
                    Some(UnmappedRegion::Destination) => {
                        (dst_pid, dst, "destination memory region is not mapped and writable")
                    },
                };
            if !self
                .find_process_mut(pid)?
                .state_mut()
                .back_stack_pages(start, size)
            {
                error!(
                    "{reason} (src_pid={src_pid:?}, src={src:?}, dst_pid={dst_pid:?}, \
                     dst={dst:?}, size={size:?})"
                );
                return Err(Error::new(ErrorCode::BadAddress, reason));
            }
        }
    }

    ///
    /// # Description
    ///
    /// Copies data directly between the user spaces of two processes, as
    /// [`Self::vmcopy_user_to_user`] does, but reports a region that is not mapped instead of
    /// failing, before it writes anything.
    ///
    /// # Parameters
    ///
    /// - `src_pid`: Source process identifier.
    /// - `src`: Source address in `src_pid`'s user space.
    /// - `dst_pid`: Destination process identifier.
    /// - `dst`: Destination address in `dst_pid`'s user space.
    /// - `size`: Number of bytes to copy.
    ///
    /// # Returns
    ///
    /// Upon successful completion, `None` is returned if the data was copied, or the region that is
    /// not mapped. On failure, an error is returned instead.
    ///
    fn try_vmcopy_user_to_user(
        &mut self,
        src_pid: ProcessIdentifier,
        src: VirtualAddress,
        dst_pid: ProcessIdentifier,
        dst: VirtualAddress,
        size: usize,
    ) -> Result<Option<UnmappedRegion>, Error> {
        {
            let src_proc: ProcessRef<'_> = self.find_process(src_pid)?;
            let dst_proc: ProcessRef<'_> = self.find_process(dst_pid)?;
            let src_vmem: &Vmem = src_proc.state().vmem();
            let dst_vmem: &Vmem = dst_proc.state().vmem();

            // A zero-length copy is left to the copy itself, which rejects it as an invalid
            // argument.
            if size == 0 {
                return Vmem::copy_user_to_user(src_vmem, src, dst_vmem, dst, size).map(|()| None);
            }

            // The copy looks up the page of a source that lies in a single page before it writes
            // anything, so only a source that spans pages needs a walk of its own. Skipping it
            // keeps small transfers as cheap as they were.
            let src_offset: usize = src.into_raw_value() % PAGE_SIZE;
            if size > PAGE_SIZE - src_offset && !src_vmem.is_user_region_mapped(src, size) {
                return Ok(Some(UnmappedRegion::Source));
            }

            // The walk of the page tables that checks the destination also finds out whether it
            // has copy-on-write pages, so that the copy skips the walk that resolves them when
            // there are none (the common case).
            match dst_vmem.check_user_region_writable(dst, size) {
                Some(false) => {
                    return Self::copy_to_checked_destination(src_vmem, src, dst_vmem, dst, size)
                },
                Some(true) => {},
                None => return Ok(Some(UnmappedRegion::Destination)),
            }
        }

        // The copy also bypasses the copy-on-write bits, so the copy-on-write pages of the
        // destination must get frames of their own here rather than on the page-fault path.
        {
            let mut dst_proc: ProcessRefMut<'_> = self.find_process_mut(dst_pid)?;
            dst_proc
                .state_mut()
                .vmem_mut()
                .resolve_cow_for_region(dst, size)?;
        }

        let src_proc: ProcessRef<'_> = self.find_process(src_pid)?;
        let dst_proc: ProcessRef<'_> = self.find_process(dst_pid)?;
        let src_vmem: &Vmem = src_proc.state().vmem();
        let dst_vmem: &Vmem = dst_proc.state().vmem();
        Self::copy_to_checked_destination(src_vmem, src, dst_vmem, dst, size)
    }

    ///
    /// # Description
    ///
    /// Copies data between the user spaces of two processes, once
    /// [`Self::try_vmcopy_user_to_user`] has checked the destination: a page that the copy does not
    /// find then belongs to the source, which is reported as not mapped.
    ///
    fn copy_to_checked_destination(
        src_vmem: &Vmem,
        src: VirtualAddress,
        dst_vmem: &Vmem,
        dst: VirtualAddress,
        size: usize,
    ) -> Result<Option<UnmappedRegion>, Error> {
        match Vmem::try_copy_user_to_user(src_vmem, src, dst_vmem, dst, size)? {
            None => Ok(None),
            Some(_) => Ok(Some(UnmappedRegion::Source)),
        }
    }

    ///
    /// # Description
    ///
    /// Translates a user-space virtual address to a guest physical address for a given process.
    ///
    /// # Parameters
    ///
    /// - `pid`: Process whose page tables should be walked.
    /// - `vaddr`: User-space virtual address to translate.
    ///
    /// # Returns
    ///
    /// Upon success, the guest physical address is returned. Upon failure, an error is returned.
    ///
    #[cfg(feature = "stdio")]
    pub fn user_vaddr_to_paddr(
        &self,
        pid: ProcessIdentifier,
        vaddr: VirtualAddress,
    ) -> Result<usize, Error> {
        let proc_ref: ProcessRef<'_> = self.find_process(pid)?;
        proc_ref.state().vmem().user_vaddr_to_paddr(vaddr)
    }

    ///
    /// # Description
    ///
    /// Commits a pending thread termination to the ordered delivery broker.
    ///
    /// # Parameters
    ///
    /// - `delivery`: Delivery broker that receives the termination record.
    /// - `pending`: Pending thread termination and its reserved capacity credit.
    ///
    /// # Panics
    ///
    /// This function panics if lifecycle delivery was disposed, the delivery sequence is exhausted,
    /// or the preallocated lifecycle queue is full.
    ///
    fn commit_thread_termination(delivery: &mut DeliveryBroker, pending: PendingThreadTermination) {
        let (info, credit) = pending.into_parts();
        delivery.commit_thread_termination(credit, info);
    }

    ///
    /// # Description
    ///
    /// Commits a process termination at zombie-process creation and returns the zombie.
    ///
    /// # Parameters
    ///
    /// - `transition`: Zombie-process transition containing the process and pending termination.
    ///
    /// # Returns
    ///
    /// The zombie process whose termination record was committed.
    ///
    /// # Panics
    ///
    /// This function panics if lifecycle delivery was disposed, the delivery sequence is exhausted,
    /// or the preallocated lifecycle queue is full.
    ///
    fn commit_zombie_process(&mut self, transition: ZombieProcessTransition) -> ZombieProcess {
        let (zombie, pending): (ZombieProcess, PendingProcessTermination) = transition.into_parts();
        let cpu_time_ns: u64 = pending.cpu_time_ns();
        let (pid, parent, status, credit) = pending.into_parts();
        let role: ProcessRole = self.classify_role(pid, parent);
        // A terminated thread-exit observer receives no further thread-termination records.
        if self.delivery.unbind_thread_exit_observer(pid) {
            info!("thread-exit observer terminated (pid={pid:?})");
        }
        self.delivery.commit_termination(
            credit,
            ProcessTerminationInfo::new(pid, status, parent, role).with_cpu_time_ns(cpu_time_ns),
        );
        zombie
    }

    ///
    /// # Description
    ///
    /// Disposes lifecycle state that cannot be delivered after terminal kernel shutdown begins.
    ///
    /// # Panics
    ///
    /// This function panics if lifecycle state was already disposed or its reservation accounting
    /// is inconsistent.
    ///
    pub(crate) fn dispose_lifecycle(&mut self) {
        let disposal: LifecycleDisposal = self.delivery.dispose();
        if disposal.undelivered_records != 0 || disposal.retained_reservations != 0 {
            warn!(
                "disposed lifecycle state at shutdown (undelivered_records={}, \
                 retained_reservations={})",
                disposal.undelivered_records, disposal.retained_reservations
            );
        }
    }

    ///
    /// # Description
    ///
    /// Reports whether lifecycle records are buffered in the delivery broker.
    ///
    /// # Returns
    ///
    /// `true` if lifecycle records are buffered, otherwise `false`.
    ///
    pub fn has_pending_lifecycle(&self) -> bool {
        self.delivery.has_lifecycle()
    }

    ///
    /// # Description
    ///
    /// Settles whether a process may ever receive lifecycle records, once the kernel spawned the
    /// processes of the boot image. Only procd claims the scheduling-event class, so if the kernel
    /// did not spawn procd, the delivery broker becomes ownerless: it releases the records queued
    /// for the boot image, and every later record releases its reservation as it commits.
    /// Otherwise, nothing changes.
    ///
    /// # Panics
    ///
    /// This function panics if lifecycle delivery was disposed or its reservation accounting is
    /// inconsistent.
    ///
    pub fn settle_lifecycle_owner(&mut self) {
        let procd_spawned: bool = self
            .daemon_pids
            .iter()
            .any(|(name, _)| *name == ::config::daemons::PROCD_NAME);
        if procd_spawned {
            return;
        }
        let released: usize = self.delivery.make_ownerless();
        info!("procd was not spawned, releasing lifecycle records (released={released})");
    }

    ///
    /// # Description
    ///
    /// Reports whether the kernel ruled out a lifecycle owner, because it did not spawn procd. No
    /// process may then own the scheduling-event class.
    ///
    /// # Returns
    ///
    /// `true` if lifecycle records release their reservations as they commit, otherwise `false`.
    ///
    pub fn lifecycle_is_ownerless(&self) -> bool {
        self.delivery.is_ownerless()
    }

    ///
    /// # Description
    ///
    /// Requests a deferred wakeup of the lifecycle owner when records are buffered.
    ///
    pub fn request_lifecycle_wakeup(&mut self) {
        self.delivery.request_lifecycle_wakeup();
    }

    ///
    /// # Description
    ///
    /// Takes the pending lifecycle-owner wakeup request, clearing it in the process.
    ///
    /// # Returns
    ///
    /// `true` if a wakeup request was pending, otherwise `false`.
    ///
    pub fn take_lifecycle_wakeup_request(&mut self) -> bool {
        self.delivery.take_lifecycle_wakeup_request()
    }

    ///
    /// # Description
    ///
    /// Requests a deferred wakeup of the thread-exit observer when thread-termination records are
    /// queued for it.
    ///
    pub fn request_thread_exit_wakeup(&mut self) {
        self.delivery.request_thread_exit_wakeup();
    }

    ///
    /// # Description
    ///
    /// Takes the pending thread-exit observer wakeup request, clearing it in the process.
    ///
    /// # Returns
    ///
    /// The identifier of the observer to wake, or [`None`] if no wakeup request was pending.
    ///
    pub fn take_thread_exit_wakeup_request(&mut self) -> Option<ProcessIdentifier> {
        self.delivery.take_thread_exit_wakeup_request()
    }

    ///
    /// # Description
    ///
    /// Reaps pending process zombies on demand to reclaim thread (and process) slots when thread
    /// admission would otherwise fail. Zombies are normally harvested lazily in the kernel idle
    /// loop ([`crate::kcall::handler::kcall_handler`]); a workload that terminates children faster
    /// than it quiesces can therefore exhaust the system-wide thread cap with
    /// terminated-but-unharvested zombies. Draining them here turns a spurious
    /// [`ErrorCode::OutOfMemory`] into successful admission.
    ///
    /// Thread slots can also be held by detached-thread zombies queued in `deferred_reap`, which
    /// are normally reclaimed by [`Self::reap_deferred`] at PM entry points once the context switch
    /// that produced them has completed. Those are drained here as well (via
    /// [`Self::reap_deferred_zombie_threads`]) so that detached threads do not reintroduce the same
    /// spurious exhaustion.
    ///
    /// The process manager daemon ([`ProcessIdentifier::PROCD`]) is never reaped here. Harvesting
    /// PROCD is the kernel's shutdown signal, which is observed only by the idle-loop harvester
    /// ([`crate::kcall::handler::kcall_handler`]). Reaping it on this path would consume that
    /// signal, buffering an ordinary termination event and leaving shutdown to never be observed.
    /// Because the zombie queue is processed in FIFO order, this stops as soon as PROCD reaches the
    /// front, leaving it (and anything queued behind it) for the idle loop.
    ///
    /// # Parameters
    ///
    /// - `mm`: Virtual memory manager, used to reclaim the zombies' address-space resources.
    ///
    /// # Returns
    ///
    /// The number of thread slots that were reclaimed, counting both process zombies and
    /// deferred detached-thread zombies.
    ///
    fn reap_pending_zombies(&mut self, mm: &mut VirtMemoryManager) -> usize {
        let mut reaped: usize = 0;
        loop {
            // Never reap the process manager daemon (PROCD) here; leave it queued so the idle loop can detect its
            // termination and shut the kernel down.
            if let Some(zombie) = self.zombies.front() {
                if zombie.state().pid() == ProcessIdentifier::PROCD {
                    break;
                }
            }
            match self.harvest_zombies(mm) {
                Ok(Some(_termination)) => reaped += 1,
                Ok(None) => break,
                Err(e) => {
                    error!("failed to harvest zombies during admission: {:?}", e);
                    break;
                },
            }
        }
        // Thread slots may also be held by detached-thread zombies whose cleanup was deferred
        // because their `ContextInformation` was still needed by an in-progress context switch.
        // Drain them on demand as well so that admission is retried instead of spuriously failing.
        reaped += self.reap_deferred_zombie_threads(mm);
        reaped
    }

    ///
    /// # Description
    ///
    /// Drains the queue of deferred detached-thread zombies, reclaiming each one's kernel and user
    /// stacks, unmapping its user-stack pages, and notifying the thread manager. This mirrors
    /// [`Self::harvest_zombie_thread`] but operates through `&mut self` and the supplied memory
    /// manager so that it can be invoked from the on-demand reap path
    /// ([`Self::reap_pending_zombies`]) rather than only at PM entry points.
    ///
    /// # Parameters
    ///
    /// - `mm`: Virtual memory manager, used to reclaim the zombies' address-space resources.
    ///
    /// # Returns
    ///
    /// The number of deferred detached-thread zombies that were reaped.
    ///
    fn reap_deferred_zombie_threads(&mut self, mm: &mut VirtMemoryManager) -> usize {
        let deferred: Vec<(ProcessIdentifier, ZombieThread)> =
            core::mem::take(&mut self.deferred_reap);
        let mut reaped: usize = 0;
        for (pid, zombie_thread) in deferred {
            // If the zombie has no user stack (kernel-only thread), the kernel stack is reclaimed
            // via KernelStack::Drop and no page unmapping is needed.
            if let (Some(_kernel_stack), Some(user_stack)) = zombie_thread.harvest() {
                // Resolve the process vmem once before the page-unmapping loop below.
                match self.find_process_mut(pid) {
                    Ok(mut process_ref) => {
                        let vmem: &mut Vmem = process_ref.state_mut().vmem_mut();
                        // Traverse pages belonging to user stack.
                        let base: usize = user_stack.base().into_raw_value();
                        let top: usize = user_stack.top().into_raw_value();
                        // TODO: Use an iterator for this.
                        for raw_addr in (base..top).step_by(PAGE_SIZE) {
                            let vaddr: PageAligned<VirtualAddress> =
                                match PageAligned::from_raw_value(raw_addr) {
                                    Ok(vaddr) => vaddr,
                                    Err(_) => {
                                        // SAFETY: the following condition is unreachable, because
                                        // pages in the user stack are always page-aligned.
                                        unreachable!("address conversion should succeed")
                                    },
                                };
                            // Attempt to unmap page.
                            match mm.try_unmap_upage(vmem, vaddr) {
                                Ok(true) => {
                                    // Page was present and has been successfully unmapped.
                                },
                                Ok(false) => {
                                    // Page was never mapped (not demand-paged). Skip silently.
                                },
                                Err(error) => {
                                    // Unexpected failure — log but continue since the address
                                    // space will be reclaimed when it is destroyed.
                                    warn!(
                                        "failed to unmap page (vaddr={:?}, error={:?})",
                                        vaddr, error
                                    );
                                },
                            }
                        }
                    },
                    Err(error) => {
                        // Unexpected failure — log but continue since the address space will be
                        // reclaimed when it is destroyed.
                        error!("failed to find process (pid={pid:?}, error={error:?})");
                    },
                }

                // Frames allocated to the user stack are freed when we exit this scope.
                // Frames allocated to the kernel stack are freed when we exit this scope.
            }

            // Notify the thread manager that this thread has been reaped.
            self.tm.on_thread_reaped();
            reaped += 1;
        }
        reaped
    }

    ///
    /// # Description
    ///
    /// Reserves the next thread identifier, reaping pending zombies on demand and retrying once if
    /// the system-wide thread cap has been reached. This makes thread admission self-healing: a
    /// terminate-heavy workload that has not yet quiesced is not spuriously refused while
    /// reclaimable thread slots are merely awaiting harvest. See [`Self::reap_pending_zombies`].
    ///
    /// # Parameters
    ///
    /// - `mm`: Virtual memory manager, used to reclaim the zombies' address-space resources.
    ///
    /// # Returns
    ///
    /// Upon success, the reserved thread identifier together with the next thread identifier to
    /// commit. Otherwise, an error is returned.
    ///
    /// # Errors
    ///
    /// This function returns an error if the system-wide thread capacity remains exhausted after
    /// reclaiming pending zombies, or if the thread identifier would overflow.
    ///
    fn try_next_tid_reaping(
        &mut self,
        mm: &mut VirtMemoryManager,
    ) -> Result<(ThreadIdentifier, ThreadIdentifier), Error> {
        match self.tm.try_next_tid() {
            Ok(ids) => Ok(ids),
            Err(e) if e.code == ErrorCode::OutOfMemory => {
                // The thread cap may be held purely by terminated-but-unharvested zombies. Reap
                // them on demand and retry admission exactly once; if nothing was reclaimable,
                // surface the original error unchanged.
                if self.reap_pending_zombies(mm) == 0 {
                    error!("thread admission failed and no zombies were reclaimable: {:?}", e);
                    return Err(e);
                }
                self.tm.try_next_tid()
            },
            Err(e) => Err(e),
        }
    }

    ///
    /// # Description
    ///
    /// Harvests the oldest zombie process and reclaims the resources owned by all of its threads.
    /// Lifecycle records are not produced here because they commit when the corresponding zombie
    /// transitions are created.
    ///
    /// # Parameters
    ///
    /// - `mm`: Virtual memory manager used to reclaim user-stack and address-space pages.
    ///
    /// # Returns
    ///
    /// `Ok(Some(termination))` if a zombie process was harvested, or `Ok(None)` if no zombie process
    /// is pending.
    ///
    /// # Errors
    ///
    /// This function currently logs resource-reclamation failures and does not return an error.
    ///
    pub(crate) fn harvest_zombies(
        &mut self,
        mm: &mut VirtMemoryManager,
    ) -> Result<Option<HarvestedProcess>, Error> {
        let (mut zombie_threads, mut state, status): (
            VecDeque<ZombieThread>,
            Box<ProcessState>,
            ExitStatus,
        ) = match self.pop_zombie_process() {
            Some((zombie_threads, state, status)) => (zombie_threads, state, status),
            None => return Ok(None),
        };

        // Traverse the list of zombie threads.
        while let Some(zombie_thread) = zombie_threads.pop_front() {
            // Harvest zombie thread.
            if let (Some(_kernel_stack), Some(user_stack)) = zombie_thread.harvest() {
                // Traverse pages belonging to user stack.
                let base: usize = user_stack.base().into_raw_value();
                let top: usize = user_stack.top().into_raw_value();
                // TODO: Use an iterator for this.
                for raw_addr in (base..top).step_by(PAGE_SIZE) {
                    let vaddr: PageAligned<VirtualAddress> =
                        match PageAligned::from_raw_value(raw_addr) {
                            Ok(vaddr) => vaddr,
                            Err(_) => {
                                // SAFETY: the following condition is unreachable, because
                                // pages in the user stack are always page-aligned.
                                unreachable!("address conversion should succeed")
                            },
                        };
                    // Attempt to unmap page.
                    match mm.try_unmap_upage(state.vmem_mut(), vaddr) {
                        Ok(true) => {
                            // Page was present and has been successfully unmapped.
                        },
                        Ok(false) => {
                            // Page was never mapped (not demand-paged). Skip silently.
                        },
                        Err(error) => {
                            // Unexpected failure — log but continue since the
                            // address space will be reclaimed when it is destroyed.
                            warn!("failed to unmap page (vaddr={:?}, error={:?})", vaddr, error);
                        },
                    }
                }

                // Frames allocated to the user stack are freed when we exit this scope.
                // Frames allocated to the kernel stack are freed when we exit this scope.
            }

            // Notify the thread manager that this thread has been reaped.
            self.tm.on_thread_reaped();
        }

        // Unmap the MMIO regions that the dying process still holds from its MMIO window, before
        // they return to the allocator when `state` is dropped.
        Self::release_mmio(&mut state);

        // Reclaim all remaining user frames of the dying process (code, data, heap, mmap, and any
        // stack pages not unmapped above). Dropping `state` frees only the address space's
        // page-table structures, not the user frames their entries map, so without this the
        // process's resident frames would leak on exit.
        if let Err(error) = state.vmem_mut().clear_user_space() {
            warn!(
                "harvest_zombies(): failed to reclaim user address space (pid={:?}, error={:?})",
                state.pid(),
                error
            );
        }

        // Destroy the memory objects that the dying process owns, and drop its grants for the
        // others. The pages that map the frames of these objects keep them.
        mm.memory_objects_mut().release_process(state.pid());

        // Preserve termination metadata for shutdown detection and diagnostics. The lifecycle
        // record was already committed when this process first transitioned to zombie state.
        let pid: ProcessIdentifier = state.pid();
        let parent: ProcessIdentifier = state.ppid();
        let role: ProcessRole = self.classify_role(pid, parent);
        let info: ProcessTerminationInfo = ProcessTerminationInfo::new(pid, status, parent, role)
            .with_cpu_time_ns(state.cpu_time_with_children_ns());
        Ok(Some(HarvestedProcess::new(info)))
    }

    ///
    /// # Description
    ///
    /// Maps one or more pages into the address space of a process.
    ///
    /// # Parameters
    ///
    /// - `mm`: Virtual memory manager.
    /// - `pid`: Process identifier.
    /// - `vaddr`: Page-aligned base virtual address to map.
    /// - `npages`: Number of pages to map.
    /// - `access`: Access permissions for the mapped pages.
    /// - `shared`: Whether the pages are shared (see [`Vmem::map_shared`]) rather than private.
    ///
    /// # Returns
    ///
    /// Upon successful completion, `Ok(())` is returned. Otherwise, an error is returned instead.
    ///
    pub fn mmap(
        &mut self,
        mm: &mut VirtMemoryManager,
        pid: ProcessIdentifier,
        vaddr: PageAligned<VirtualAddress>,
        npages: usize,
        access: AccessPermission,
        shared: bool,
    ) -> Result<(), Error> {
        let mut process: ProcessRefMut = self.find_process_mut(pid)?;
        let vmem: &mut Vmem = process.state_mut().vmem_mut();
        if shared {
            mm.alloc_shared_upages(vmem, vaddr, access, npages)
        } else {
            mm.alloc_upages_contiguous(vmem, vaddr, access, true, npages)
        }
    }

    pub fn munmap(
        &mut self,
        mm: &mut VirtMemoryManager,
        pid: ProcessIdentifier,
        vaddr: PageAligned<VirtualAddress>,
    ) -> Result<(), Error> {
        let mut process: ProcessRefMut = self.find_process_mut(pid)?;
        let vmem: &mut Vmem = process.state_mut().vmem_mut();
        if mm.try_unmap_upage(vmem, vaddr)? {
            Ok(())
        } else {
            let reason: &str = "page is not mapped";
            error!("munmap(): {reason} (pid={pid:?}, vaddr={vaddr:?})");
            Err(Error::new(ErrorCode::NoSuchEntry, reason))
        }
    }

    ///
    /// # Description
    ///
    /// Unmaps a range of pages from the address space of a process, from the lowest page up. A page
    /// that is not mapped is skipped. A page that is mapped but cannot be unmapped stops the
    /// unmapping: that page and the pages above it are left as they are, so that the pages of the
    /// range that are still mapped are always its highest ones.
    ///
    /// # Parameters
    ///
    /// - `mm`: Virtual memory manager.
    /// - `pid`: Process identifier.
    /// - `vaddr`: Page-aligned virtual address of the first page of the range.
    /// - `npages`: Number of pages of the range.
    ///
    /// # Returns
    ///
    /// Upon successful completion, empty is returned: every page of the range was mapped, and is
    /// now unmapped. Otherwise, an error is returned instead.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::InvalidArgument`]: The size of the range overflows. No page is unmapped.
    /// - [`ErrorCode::BadAddress`]: The range is empty, or it does not lie entirely in user space.
    ///   No page is unmapped.
    /// - [`ErrorCode::NoSuchEntry`]: Some pages of the range were not mapped. The other pages of
    ///   the range are unmapped.
    /// - Any error of [`VirtMemoryManager::try_unmap_upage`]: A page could not be unmapped.
    ///
    pub fn munmap_range(
        &mut self,
        mm: &mut VirtMemoryManager,
        pid: ProcessIdentifier,
        vaddr: PageAligned<VirtualAddress>,
        npages: usize,
    ) -> Result<(), Error> {
        // Check that the range lies in user space, which also keeps the address of each of its
        // pages from overflowing.
        let size: usize = match npages.checked_mul(PAGE_SIZE) {
            Some(size) => size,
            None => {
                let reason: &str = "size of range overflows";
                error!("{reason} (pid={pid:?}, vaddr={vaddr:?}, npages={npages})");
                return Err(Error::new(ErrorCode::InvalidArgument, reason));
            },
        };
        if let Err(error) = UserAddress::from_region(vaddr.into_inner(), size) {
            error!("range is not in user space (pid={pid:?}, vaddr={vaddr:?}, npages={npages})");
            return Err(error);
        }

        let mut process: ProcessRefMut = self.find_process_mut(pid)?;
        let vmem: &mut Vmem = process.state_mut().vmem_mut();
        let mut unmapped: usize = 0;
        for index in 0..npages {
            let page: PageAligned<VirtualAddress> =
                PageAligned::from_raw_value(vaddr.into_raw_value() + index * PAGE_SIZE)?;
            match mm.try_unmap_upage(vmem, page) {
                Ok(true) => unmapped += 1,
                Ok(false) => {},
                Err(error) => {
                    error!("failed to unmap page (pid={pid:?}, page={page:?}, error={error:?})");
                    return Err(error);
                },
            }
        }

        if unmapped != npages {
            // The pages of a range that the process never touched are not mapped, as with a thread
            // stack whose pages were mapped on demand, so this is no error of the kernel.
            let reason: &str = "pages are not mapped";
            debug!("{reason} (pid={pid:?}, vaddr={vaddr:?}, npages={npages}, unmapped={unmapped})");
            return Err(Error::new(ErrorCode::NoSuchEntry, reason));
        }

        Ok(())
    }

    pub fn mctrl(
        &mut self,
        mm: &mut VirtMemoryManager,
        pid: ProcessIdentifier,
        vaddr: PageAligned<VirtualAddress>,
        access: AccessPermission,
    ) -> Result<(), Error> {
        let mut process: ProcessRefMut = self.find_process_mut(pid)?;
        let vmem: &mut Vmem = process.state_mut().vmem_mut();
        mm.ctrl_upage(vmem, vaddr, access)
    }

    ///
    /// # Description
    ///
    /// Grants a process the right to map a memory object (see
    /// [`MemoryObjectTable::grant()`](crate::mm::MemoryObjectTable::grant)).
    ///
    /// # Parameters
    ///
    /// - `mm`: Virtual memory manager.
    /// - `caller`: Process that grants the right, which must own the object.
    /// - `id`: Identifier of the object.
    /// - `pid`: Process to which the right is granted.
    /// - `access`: Access permissions of the grant.
    ///
    /// # Returns
    ///
    /// Upon success, empty is returned. Upon failure, an error is returned instead.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::NoSuchProcess`]: Process `pid` does not exist.
    /// - Any error of [`MemoryObjectTable::grant()`](crate::mm::MemoryObjectTable::grant).
    ///
    pub fn grant_memory_object(
        &self,
        mm: &mut VirtMemoryManager,
        caller: ProcessIdentifier,
        id: MemoryObjectIdentifier,
        pid: ProcessIdentifier,
        access: AccessPermission,
    ) -> Result<(), Error> {
        // The grants of a process are dropped when it is harvested, so the process must exist.
        self.find_process(pid)?;
        mm.memory_objects_mut().grant(caller, id, pid, access)
    }

    ///
    /// # Description
    ///
    /// Maps pages of a memory object in the address space of a process (see
    /// [`MemoryObjectTable::map()`](crate::mm::MemoryObjectTable::map)).
    ///
    /// # Parameters
    ///
    /// - `mm`: Virtual memory manager.
    /// - `pid`: Process that maps the pages, which must own the object or hold a grant for it.
    /// - `id`: Identifier of the object.
    /// - `offset`: Index of the first page of the object to map.
    /// - `npages`: Number of pages to map.
    /// - `vaddr`: Address of the first page of the mapping.
    /// - `access`: Access permissions of the pages.
    /// - `shared`: Whether the mapping is shared rather than private.
    ///
    /// # Returns
    ///
    /// Upon success, empty is returned. Upon failure, an error is returned instead.
    ///
    #[allow(clippy::too_many_arguments)]
    pub fn map_memory_object(
        &mut self,
        mm: &mut VirtMemoryManager,
        pid: ProcessIdentifier,
        id: MemoryObjectIdentifier,
        offset: usize,
        npages: usize,
        vaddr: PageAligned<VirtualAddress>,
        access: AccessPermission,
        shared: bool,
    ) -> Result<(), Error> {
        let mut process: ProcessRefMut = self.find_process_mut(pid)?;
        let vmem: &mut Vmem = process.state_mut().vmem_mut();
        mm.memory_objects_mut()
            .map(pid, vmem, id, offset, npages, vaddr, access, shared)
    }

    ///
    /// # Description
    ///
    /// Attaches a memory-mapped I/O region to a process. The region is mapped in the MMIO window of
    /// the process, at the first range of the window that is free, with the access permissions and
    /// the cache policy of the region, so that no other process can access it. If the region cannot
    /// be mapped, it is not attached.
    ///
    /// # Parameters
    ///
    /// - `pid`: Identifier of the process to which to attach the region.
    /// - `region`: Memory-mapped I/O region to attach.
    ///
    /// # Returns
    ///
    /// Upon success, empty is returned. Upon failure, an error is returned instead.
    ///
    pub fn mmio_alloc(
        &mut self,
        pid: ProcessIdentifier,
        region: IoMemoryRegion,
    ) -> Result<(), Error> {
        let mut process: ProcessRefMut = self.find_process_mut(pid)?;
        Self::attach_mmio(process.state_mut(), region, Vmem::map_mmio)
    }

    ///
    /// # Description
    ///
    /// Attaches a memory-mapped I/O region to a process, mapping every page of the region in the
    /// MMIO window of the process. If the region cannot be mapped, it is not attached, and it is
    /// discarded with [`Self::discard_mmio`].
    ///
    /// # Parameters
    ///
    /// - `state`: State of the process to which to attach the region.
    /// - `region`: Memory-mapped I/O region to attach.
    /// - `map`: Function that maps the frames of the region in the MMIO window, as
    ///   [`Vmem::map_mmio`] does. It is a parameter so that in-kernel tests can inject failures.
    ///
    /// # Returns
    ///
    /// Upon success, empty is returned. Upon failure, an error is returned instead.
    ///
    fn attach_mmio<F>(state: &mut ProcessState, region: IoMemoryRegion, map: F) -> Result<(), Error>
    where
        F: FnOnce(
            &mut Vmem,
            PageAligned<VirtualAddress>,
            FrameAddress,
            usize,
            AccessPermission,
            MmioCachePolicy,
        ) -> Result<(), Error>,
    {
        let vaddr: PageAligned<VirtualAddress> = state.mmio_window(region.size())?;
        let attached: AttachedMmio = AttachedMmio::new(region, vaddr);

        let mapped: Result<(), Error> = attached.region().frame().and_then(|frame| {
            map(
                state.vmem_mut(),
                vaddr,
                frame,
                attached.npages(),
                attached.perm(),
                attached.region().cache_policy(),
            )
        });
        if let Err(error) = mapped {
            Self::discard_mmio(state, attached);
            return Err(error);
        }

        state.add_mmio(attached);

        Ok(())
    }

    ///
    /// # Description
    ///
    /// Discards a memory-mapped I/O region that a process does not hold anymore, or that could not
    /// be attached to it, unmapping the pages of the region from the MMIO window of the process.
    /// The region then returns to the allocator, unless some of its pages cannot be unmapped: the
    /// region is then leaked, so that it is never handed out again while the process can still
    /// access it.
    ///
    /// # Parameters
    ///
    /// - `state`: State of the process from which to discard the region.
    /// - `attached`: Memory-mapped I/O region to discard.
    ///
    fn discard_mmio(state: &mut ProcessState, attached: AttachedMmio) {
        let unmapped: Result<(), Error> = state
            .vmem_mut()
            .unmap_mmio(attached.vaddr(), attached.npages());
        if let Err(error) = unmapped {
            error!(
                "failed to unmap mmio region, leaking it (pid={:?}, region={attached:?}, \
                 error={error:?})",
                state.pid()
            );
            ::core::mem::forget(attached);
        }
    }

    ///
    /// # Description
    ///
    /// Detaches a memory-mapped I/O region identified by `tag` from the process. The region is
    /// unmapped from the MMIO window of the process before it is detached, because detaching the
    /// region returns it to the allocator, which may hand it out again. If the region cannot be
    /// unmapped, it stays attached to the process.
    ///
    /// # Parameters
    ///
    /// - `pid`: Identifier of the process from which to detach the region.
    /// - `tag`: Tag that uniquely identifies the MMIO region to detach.
    ///
    /// # Returns
    ///
    /// Upon success, empty is returned. Upon failure, an error is returned instead.
    ///
    pub fn mmio_free(&mut self, pid: ProcessIdentifier, tag: MmioTag) -> Result<(), Error> {
        let mut process: ProcessRefMut = self.find_process_mut(pid)?;
        let state: &mut ProcessState = process.state_mut();

        let (vaddr, npages): (PageAligned<VirtualAddress>, usize) = match state.mmio_info(tag) {
            Some(attached) => (attached.vaddr(), attached.npages()),
            // The process does not hold the region, so there is nothing to unmap.
            None => return Ok(()),
        };
        state.vmem_mut().unmap_mmio(vaddr, npages)?;
        state.remove_mmio(tag);

        Ok(())
    }

    ///
    /// # Description
    ///
    /// Detaches every memory-mapped I/O region from a process that is being torn down, discarding
    /// each region with [`Self::discard_mmio`].
    ///
    /// # Parameters
    ///
    /// - `state`: State of the process that is being torn down.
    ///
    fn release_mmio(state: &mut ProcessState) {
        for attached in state.take_mmio() {
            Self::discard_mmio(state, attached);
        }
    }

    ///
    /// # Description
    ///
    /// Retrieves metadata for the MMIO region identified by `tag` attached to a process.
    ///
    /// # Parameters
    ///
    /// - `pid`: Identifier of the process that owns the region.
    /// - `tag`: Tag that uniquely identifies the MMIO region.
    ///
    /// # Returns
    ///
    /// Upon success, a tuple containing the address where the region is mapped in the MMIO window
    /// of the process, the size, and the access permissions of the region is returned. Upon
    /// failure, an error is returned instead.
    ///
    pub fn mmio_info(
        &self,
        pid: ProcessIdentifier,
        tag: MmioTag,
    ) -> Result<(PageAligned<VirtualAddress>, usize, AccessPermission), Error> {
        let process: ProcessRef = self.find_process(pid)?;
        let state: &ProcessState = process.state();

        match state.mmio_info(tag) {
            Some(attached) => Ok((attached.vaddr(), attached.size(), attached.perm())),
            None => {
                let reason: &'static str = "mmio region not found";
                error!("{reason}");
                Err(Error::new(ErrorCode::NoSuchEntry, reason))
            },
        }
    }

    pub fn attach_pmio(&mut self, pid: ProcessIdentifier, port: AnyIoPort) -> Result<(), Error> {
        let mut process: ProcessRefMut = self.find_process_mut(pid)?;
        process.state_mut().add_pmio(port);
        Ok(())
    }

    pub fn detach_pmio(
        &mut self,
        pid: ProcessIdentifier,
        port_number: u16,
    ) -> Result<AnyIoPort, Error> {
        let mut process: ProcessRefMut = self.find_process_mut(pid)?;
        process.state_mut().remove_pmio(port_number)
    }

    pub fn read_pmio(
        &mut self,
        pid: ProcessIdentifier,
        port_number: u16,
        port_width: IoPortWidth,
    ) -> Result<u32, Error> {
        let process: ProcessRef = self.find_process(pid)?;
        process.state().read_pmio(port_number, port_width)
    }

    pub fn write_pmio(
        &mut self,
        pid: ProcessIdentifier,
        port_number: u16,
        port_width: IoPortWidth,
        value: u32,
    ) -> Result<(), Error> {
        let mut process: ProcessRefMut = self.find_process_mut(pid)?;
        process
            .state_mut()
            .write_pmio(port_number, port_width, value)
    }

    ///
    /// # Description
    ///
    /// Posts a message.
    ///
    /// # Parameters
    ///
    /// - `receiver`: ID of the receiver.
    /// - `message`: Message to send.
    ///
    /// # Returns
    ///
    /// Upon successful completion, empty is returned. Otherwise, an error code is returned instead.
    ///
    pub fn post_message(
        &mut self,
        receiver: MessageReceiver,
        message: Message,
    ) -> Result<(), Error> {
        // Validate the destination before allocating a sequence number, so that a rejected send
        // does not consume one. The destination is resolved again afterwards because the broker
        // and the process list cannot be borrowed mutably at the same time; nothing in between can
        // invalidate the receiver.
        {
            let mut process: ProcessRefMut = self.find_receiver_mut(receiver)?;
            if matches!(&process, ProcessRefMut::Zombie(_)) {
                let reason: &str = "cannot post a message to a zombie process";
                warn!("{reason} (receiver={receiver:?})");
                return Err(Error::new(ErrorCode::NoSuchEntry, reason));
            }
            if !receiver.tid.is_none()
                && matches!(process.find_thread_mut(receiver.tid), Some(ThreadRefMut::Zombie(_)))
            {
                let reason: &str = "cannot post a message to a zombie thread";
                warn!("{reason} (receiver={receiver:?})");
                return Err(Error::new(ErrorCode::NoSuchEntry, reason));
            }
        }

        let sequence: DeliverySequence = self.delivery.allocate_sequence();
        self.find_receiver_mut(receiver)?
            .state_mut()
            .post_message(sequence, message);

        self.note_message_posted()?;
        Ok(())
    }

    ///
    /// # Description
    ///
    /// Resolves the process that owns the mailbox addressed by a receiver.
    ///
    /// # Parameters
    ///
    /// - `receiver`: Receiver whose owning process is resolved.
    ///
    /// # Returns
    ///
    /// Upon successful completion, a mutable reference to the owning process is returned. Otherwise,
    /// an error is returned instead.
    ///
    fn find_receiver_mut(&mut self, receiver: MessageReceiver) -> Result<ProcessRefMut<'_>, Error> {
        if receiver.tid.is_none() {
            self.find_process_mut(receiver.pid)
        } else {
            self.find_process_by_tid(receiver.tid)
        }
    }

    pub fn add_event(&mut self, ownership: EventOwnership) -> Result<(), Error> {
        self.get_running_mut().state_mut().add_event(ownership);

        Ok(())
    }

    pub fn remove_event(&mut self, ev: &Event) -> Result<(), Error> {
        self.get_running_mut().state_mut().remove_event(ev);

        Ok(())
    }

    ///
    /// # Description
    ///
    /// Handles a page fault that may be caused by user-space stack growth.
    /// If the faulting address lies on a stack of the running process (see [`ThreadStacks`]) and
    /// the page is not present, a new page is demand-allocated and mapped.
    ///
    /// # Parameters
    ///
    /// - `mm`: Virtual memory manager.
    /// - `fault_addr`: Faulting virtual address.
    /// - `error_code`: Typed x86 page-fault error code.
    ///
    /// # Returns
    ///
    /// - `Ok(true)` if the fault was resolved by mapping a new stack page.
    /// - `Ok(false)` if the fault address does not lie on a stack, or the fault is not a
    ///   page-not-present fault from user mode.
    /// - `Err(...)` if page allocation failed.
    ///
    pub fn handle_stack_page_fault(
        &mut self,
        mm: &mut VirtMemoryManager,
        fault_addr: usize,
        error_code: excp::ErrorCode,
    ) -> Result<bool, Error> {
        // Only handle page-not-present faults from user mode.
        if error_code.is_present() || !error_code.is_user() {
            return Ok(false);
        }

        self.grow_user_stack(mm, fault_addr)
    }

    ///
    /// # Description
    ///
    /// Demand-allocates the page of a stack of the running process that contains `addr` (see
    /// [`ThreadStacks`]). This is the stack-growth policy shared by user stack page faults and
    /// signal-frame construction: any page of the stack region of the main thread, or of the stack
    /// of a live thread, may be allocated on demand, and nothing else.
    ///
    /// # Parameters
    ///
    /// - `mm`: Virtual memory manager.
    /// - `addr`: Address within the page to allocate, which must not be mapped yet.
    ///
    /// # Returns
    ///
    /// - `Ok(true)` if a new stack page was mapped.
    /// - `Ok(false)` if `addr` does not lie on a stack.
    /// - `Err(...)` if page allocation failed.
    ///
    fn grow_user_stack(&mut self, mm: &mut VirtMemoryManager, addr: usize) -> Result<bool, Error> {
        if !self.get_running().state().stacks().contains(addr) {
            return Ok(false);
        }

        // Page-align the address and map the page.
        let page_addr: usize = addr & !(PAGE_SIZE - 1);
        let vaddr: PageAligned<VirtualAddress> = PageAligned::from_raw_value(page_addr)?;
        let pid: ProcessIdentifier = self.get_pid();
        debug!("demand-paging stack page (pid={pid:?}, vaddr={vaddr:?})");
        self.mmap(mm, pid, vaddr, 1, AccessPermission::RDWR, false)?;

        Ok(true)
    }

    ///
    /// # Description
    ///
    /// Handles a page fault that may be caused by a copy-on-write mapping in the
    /// running process's address space.
    ///
    /// # Parameters
    ///
    /// - `mm`: Virtual memory manager.
    /// - `fault_addr`: Faulting virtual address.
    /// - `error_code`: Typed x86 page-fault error code.
    ///
    /// # Returns
    ///
    /// - `Ok(true)` if the fault was resolved as a copy-on-write fault.
    /// - `Ok(false)` if the fault is not a copy-on-write fault.
    /// - `Err(...)` if resolving the fault failed.
    ///
    pub fn handle_cow_page_fault(
        &mut self,
        mm: &mut VirtMemoryManager,
        fault_addr: usize,
        error_code: excp::ErrorCode,
    ) -> Result<bool, Error> {
        let vmem: &mut Vmem = self.get_running_mut().state_mut().vmem_mut();
        mm.try_resolve_cow_fault(vmem, fault_addr, error_code)
    }
}
