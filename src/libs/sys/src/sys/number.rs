// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Constants
//==================================================================================================

///
/// # Description
///
/// IDT vector used for the user→kernel call trap.
///
/// This vector is deliberately **not** `0x80`, because `0x80` collides with Linux's i386 syscall
/// gate. Using `0x80` makes Nanvix user binaries accidentally "executable" on an x86_64 Linux host,
/// where each `kcall*` turns into an arbitrary Linux syscall and the process exits in undefined
/// ways. `0x81` is unused on Linux (and Windows), so a Nanvix binary run on such a host
/// deterministically faults (`#GP` → `SIGSEGV`) instead of behaving unpredictably.
///
/// This constant is shared between the kernel IDT setup and the user-space kcall assembly so the
/// two sides cannot drift apart.
///
pub const KCALL_VECTOR: u8 = 0x81;

//==================================================================================================
// Enums
//==================================================================================================

///
/// # Description
///
/// An enumeration of kernel call numbers.
///
#[repr(u32)]
#[derive(Debug, Copy, Clone, PartialEq)]
pub enum KcallNumber {
    /// Debug.
    Debug = KcallNumber::NR_DEBUG_SYSCALL,
    /// Get process identifier.
    GetPid = KcallNumber::NR_GET_PID_SYSCALL,
    /// Get parent process identifier.
    GetPpid = KcallNumber::NR_GET_PPID_SYSCALL,
    /// Get thread identifier.
    GetTid = KcallNumber::NR_GET_TID_SYSCALL,
    /// Terminate the calling process.
    Exit = KcallNumber::NR_EXIT_SYSCALL,
    /// Control capabilities.
    CapCtl = KcallNumber::NR_CAP_CTL_SYSCALL,
    /// Resumes an interrupted process.
    Resume = KcallNumber::NR_RESUME_SYSCALL,
    /// Terminates a process.
    Terminate = KcallNumber::NR_TERMINATE_SYSCALL,
    /// Controls events.
    EventCtrl = KcallNumber::NR_EVENT_CTRL_SYSCALL,
    /// Sends a message.
    Send = KcallNumber::NR_SEND_SYSCALL,
    /// Receives a message.
    Recv = KcallNumber::NR_RECV_SYSCALL,
    /// Map memory page.
    MemoryMap = KcallNumber::NR_MEMORY_MAP_SYSCALL,
    /// Unmap memory page.
    MemoryUnmap = KcallNumber::NR_MEMORY_UNMAP_SYSCALL,
    /// Unmaps a range of memory pages.
    MemoryUnmapRange = KcallNumber::NR_MEMORY_UNMAP_RANGE_SYSCALL,
    /// Controls a memory page.
    MemoryCtrl = KcallNumber::NR_MEMORY_CTRL_SYSCALL,
    /// Copies a memory page.
    MemoryCopy = KcallNumber::NR_MEMORY_COPY_SYSCALL,
    /// Allocates a memory-mapped I/O region.
    AllocMmio = KcallNumber::NR_ALLOC_MMIO_SYSCALL,
    /// Releases a memory-mapped I/O region.
    FreeMmio = KcallNumber::NR_FREE_MMIO_SYSCALL,
    /// Retrieves metadata for a memory-mapped I/O region.
    MmioInfo = KcallNumber::NR_MMIO_INFO_SYSCALL,
    /// Allocates a port-mapped I/O port.
    AllocPmio = KcallNumber::NR_ALLOC_PMIO_SYSCALL,
    /// Frees a port-mapped I/O port.
    FreePmio = KcallNumber::NR_FREE_PMIO_SYSCALL,
    /// Reads a value from a port-mapped I/O port.
    ReadPmio = KcallNumber::NR_READ_PMIO_SYSCALL,
    /// Writes a value to a port-mapped I/O port.
    WritePmio = KcallNumber::NR_WRITE_PMIO_SYSCALL,
    /// Yields the processor.
    SchedulerYield = KcallNumber::NR_SCHEDULER_YIELD_SYSCALL,
    /// Create a new thread.
    CreateThread = KcallNumber::NR_CREATE_THREAD_SYSCALL,
    /// Terminates the calling thread.
    ExitThread = KcallNumber::NR_EXIT_THREAD_SYSCALL,
    /// Joins with a terminated thread.
    JoinThread = KcallNumber::NR_JOIN_THREAD_SYSCALL,
    /// Locks a mutex.
    MutexLock = KcallNumber::NR_MUTEX_LOCK_SYSCALL,
    /// Unlocks a mutex.
    MutexUnlock = KcallNumber::NR_MUTEX_UNLOCK_SYSCALL,
    /// Signals a condition variable.
    CondSignal = KcallNumber::NR_COND_SIGNAL_SYSCALL,
    /// Waits on a condition variable.
    CondWait = KcallNumber::NR_COND_WAIT_SYSCALL,
    /// Gets the current system time.
    GetTime = KcallNumber::NR_GET_TIME_SYSCALL,
    /// Puts the calling thread to sleep, reporting the time left if a signal interrupts it.
    Sleep = KcallNumber::NR_SLEEP_SYSCALL,
    /// Sets the thread-local storage.
    SetThreadDataArea = KcallNumber::NR_SET_TDA_SYSCALL,
    /// Gets the thread-local storage.
    GetThreadDataArea = KcallNumber::NR_GET_TDA_SYSCALL,
    /// Initiates a rendezvous send transfer.
    Push = KcallNumber::NR_PUSH_SYSCALL,
    /// Initiates a rendezvous receive transfer.
    Pull = KcallNumber::NR_PULL_SYSCALL,
    /// Creates a snapshot of the virtual machine.
    Snapshot = KcallNumber::NR_SNAPSHOT_SYSCALL,
    /// Detaches a thread so it is auto-harvested on exit.
    DetachThread = KcallNumber::NR_DETACH_THREAD_SYSCALL,
    /// Duplicates the calling process.
    Duplicate = KcallNumber::NR_DUPLICATE_SYSCALL,
    /// Replaces the image of the calling process.
    Execv = KcallNumber::NR_EXECV_SYSCALL,
    /// Gets and/or sets the disposition of a signal.
    Sigaction = KcallNumber::NR_SIGACTION_SYSCALL,
    /// Gets and/or modifies the calling thread's blocked signal mask.
    Sigprocmask = KcallNumber::NR_SIGPROCMASK_SYSCALL,
    /// Posts a signal to a target process.
    Kill = KcallNumber::NR_KILL_SYSCALL,
    /// Restores the calling thread's context after a signal handler returns.
    Sigreturn = KcallNumber::NR_SIGRETURN_SYSCALL,
    /// Retrieves the set of pending-but-blocked signals.
    Sigpending = KcallNumber::NR_SIGPENDING_SYSCALL,
    /// Atomically sets the signal mask and blocks until a signal is delivered.
    Sigsuspend = KcallNumber::NR_SIGSUSPEND_SYSCALL,
    /// Registers the calling process's user-space signal-return trampoline (restorer).
    SigRestorer = KcallNumber::NR_SIG_RESTORER_SYSCALL,
    /// Schedules or cancels the calling process's SIGALRM timer.
    Alarm = KcallNumber::NR_ALARM_SYSCALL,
    /// Replaces the calling thread's signal mask and snapshots its caught-signal delivery epoch.
    Sigcheckpoint = KcallNumber::NR_SIGCHECKPOINT_SYSCALL,
    /// Receives a message while atomically restoring the calling thread's signal mask.
    RecvRestoringSignals = KcallNumber::NR_RECV_RESTORING_SIGNALS_SYSCALL,
    /// Posts a signal to a thread in the calling process.
    KillThread = KcallNumber::NR_KILL_THREAD_SYSCALL,
    /// Gets monotonic time since VM boot.
    GetMonotonicTime = KcallNumber::NR_GET_MONOTONIC_TIME_SYSCALL,
    /// Gets the CPU time consumed by the calling process.
    GetProcessCpuTime = KcallNumber::NR_GET_PROCESS_CPU_TIME_SYSCALL,
    /// Gets the CPU time consumed by the calling thread.
    GetThreadCpuTime = KcallNumber::NR_GET_THREAD_CPU_TIME_SYSCALL,
    /// Gets the CPU time consumed by the terminated children that the calling process waited for.
    GetChildrenCpuTime = KcallNumber::NR_GET_CHILDREN_CPU_TIME_SYSCALL,
    /// Adds the CPU time of a terminated child to the process that waited for it.
    AddChildrenCpuTime = KcallNumber::NR_ADD_CHILDREN_CPU_TIME_SYSCALL,
    /// Creates a per-process timer.
    TimerCreate = KcallNumber::NR_TIMER_CREATE_SYSCALL,
    /// Arms or disarms a per-process timer.
    TimerSettime = KcallNumber::NR_TIMER_SETTIME_SYSCALL,
    /// Gets the time until the next expiration of a per-process timer and its period.
    TimerGettime = KcallNumber::NR_TIMER_GETTIME_SYSCALL,
    /// Deletes a per-process timer.
    TimerDelete = KcallNumber::NR_TIMER_DELETE_SYSCALL,
    /// Gets the overrun count of a per-process timer.
    TimerGetoverrun = KcallNumber::NR_TIMER_GETOVERRUN_SYSCALL,
    /// Waits for the notifications of the per-process timers that notify a thread.
    TimerWait = KcallNumber::NR_TIMER_WAIT_SYSCALL,
    /// Takes a pending signal of a set, waiting until one is generated or a timeout expires.
    Sigtimedwait = KcallNumber::NR_SIGTIMEDWAIT_SYSCALL,
    /// Fills a buffer with random bytes.
    GetEntropy = KcallNumber::NR_GET_ENTROPY_SYSCALL,
    /// Receives a message unless a guard word of the caller is nonzero.
    RecvGuarded = KcallNumber::NR_RECV_GUARDED_SYSCALL,
    /// Creates a memory object owned by the calling process.
    MemoryObjectCreate = KcallNumber::NR_MEMORY_OBJECT_CREATE_SYSCALL,
    /// Resizes a memory object that the calling process owns.
    MemoryObjectResize = KcallNumber::NR_MEMORY_OBJECT_RESIZE_SYSCALL,
    /// Grants a process the right to map a memory object that the calling process owns.
    MemoryObjectGrant = KcallNumber::NR_MEMORY_OBJECT_GRANT_SYSCALL,
    /// Maps pages of a memory object in the address space of the calling process.
    MemoryObjectMap = KcallNumber::NR_MEMORY_OBJECT_MAP_SYSCALL,
    /// Destroys a memory object that the calling process owns.
    MemoryObjectDestroy = KcallNumber::NR_MEMORY_OBJECT_DESTROY_SYSCALL,
    /// Posts a signal with information to a process.
    Sigqueue = KcallNumber::NR_SIGQUEUE_SYSCALL,
    /// Invalid kernel call.
    Invalid = KcallNumber::NR_INVALID_SYSCALL,
}

impl KcallNumber {
    const NR_DEBUG_SYSCALL: u32 = 0;
    const NR_GET_PID_SYSCALL: u32 = 1;
    const NR_GET_TID_SYSCALL: u32 = 2;
    const NR_EXIT_SYSCALL: u32 = 3;
    const NR_CAP_CTL_SYSCALL: u32 = 4;
    const NR_RESUME_SYSCALL: u32 = 5;
    const NR_TERMINATE_SYSCALL: u32 = 6;
    const NR_EVENT_CTRL_SYSCALL: u32 = 7;
    const NR_SEND_SYSCALL: u32 = 8;
    const NR_RECV_SYSCALL: u32 = 9;
    const NR_MEMORY_MAP_SYSCALL: u32 = 10;
    const NR_MEMORY_UNMAP_SYSCALL: u32 = 11;
    const NR_MEMORY_CTRL_SYSCALL: u32 = 12;
    const NR_MEMORY_COPY_SYSCALL: u32 = 13;
    const NR_ALLOC_MMIO_SYSCALL: u32 = 14;
    const NR_FREE_MMIO_SYSCALL: u32 = 15;
    const NR_MMIO_INFO_SYSCALL: u32 = 32;
    const NR_ALLOC_PMIO_SYSCALL: u32 = 16;
    const NR_FREE_PMIO_SYSCALL: u32 = 17;
    const NR_READ_PMIO_SYSCALL: u32 = 18;
    const NR_WRITE_PMIO_SYSCALL: u32 = 19;
    const NR_SCHEDULER_YIELD_SYSCALL: u32 = 20;
    const NR_CREATE_THREAD_SYSCALL: u32 = 21;
    const NR_EXIT_THREAD_SYSCALL: u32 = 22;
    const NR_JOIN_THREAD_SYSCALL: u32 = 23;
    const NR_MUTEX_LOCK_SYSCALL: u32 = 24;
    const NR_MUTEX_UNLOCK_SYSCALL: u32 = 25;
    const NR_COND_SIGNAL_SYSCALL: u32 = 26;
    const NR_COND_WAIT_SYSCALL: u32 = 27;
    const NR_GET_TIME_SYSCALL: u32 = 28;
    const NR_SLEEP_SYSCALL: u32 = 29;
    const NR_SET_TDA_SYSCALL: u32 = 30;
    const NR_GET_TDA_SYSCALL: u32 = 31;
    // NOTE: number 32 is already used by NR_MMIO_INFO_SYSCALL (assigned out of order above).
    const NR_PUSH_SYSCALL: u32 = 33;
    const NR_PULL_SYSCALL: u32 = 34;
    const NR_SNAPSHOT_SYSCALL: u32 = 35;
    const NR_DETACH_THREAD_SYSCALL: u32 = 36;
    const NR_DUPLICATE_SYSCALL: u32 = 37;
    const NR_GET_PPID_SYSCALL: u32 = 38;
    const NR_EXECV_SYSCALL: u32 = 39;
    const NR_SIG_RESTORER_SYSCALL: u32 = 40;
    const NR_SIGACTION_SYSCALL: u32 = 41;
    const NR_SIGPROCMASK_SYSCALL: u32 = 42;
    const NR_KILL_SYSCALL: u32 = 43;
    const NR_SIGRETURN_SYSCALL: u32 = 44;
    const NR_SIGPENDING_SYSCALL: u32 = 45;
    const NR_SIGSUSPEND_SYSCALL: u32 = 46;
    const NR_ALARM_SYSCALL: u32 = 47;
    const NR_SIGCHECKPOINT_SYSCALL: u32 = 48;
    const NR_RECV_RESTORING_SIGNALS_SYSCALL: u32 = 49;
    const NR_KILL_THREAD_SYSCALL: u32 = 50;
    const NR_GET_MONOTONIC_TIME_SYSCALL: u32 = 51;
    const NR_GET_PROCESS_CPU_TIME_SYSCALL: u32 = 52;
    const NR_GET_THREAD_CPU_TIME_SYSCALL: u32 = 53;
    const NR_GET_CHILDREN_CPU_TIME_SYSCALL: u32 = 54;
    const NR_ADD_CHILDREN_CPU_TIME_SYSCALL: u32 = 55;
    const NR_TIMER_CREATE_SYSCALL: u32 = 56;
    const NR_TIMER_SETTIME_SYSCALL: u32 = 57;
    const NR_TIMER_GETTIME_SYSCALL: u32 = 58;
    const NR_TIMER_DELETE_SYSCALL: u32 = 59;
    const NR_TIMER_GETOVERRUN_SYSCALL: u32 = 60;
    const NR_GET_ENTROPY_SYSCALL: u32 = 61;
    const NR_MEMORY_UNMAP_RANGE_SYSCALL: u32 = 62;
    const NR_RECV_GUARDED_SYSCALL: u32 = 63;
    const NR_TIMER_WAIT_SYSCALL: u32 = 64;
    const NR_SIGTIMEDWAIT_SYSCALL: u32 = 65;
    const NR_MEMORY_OBJECT_CREATE_SYSCALL: u32 = 66;
    const NR_MEMORY_OBJECT_RESIZE_SYSCALL: u32 = 67;
    const NR_MEMORY_OBJECT_GRANT_SYSCALL: u32 = 68;
    const NR_MEMORY_OBJECT_MAP_SYSCALL: u32 = 69;
    const NR_MEMORY_OBJECT_DESTROY_SYSCALL: u32 = 70;
    const NR_SIGQUEUE_SYSCALL: u32 = 71;
    const NR_INVALID_SYSCALL: u32 = u32::MAX;
}

// Manual conversion from u32 to KcallNumber
impl From<u32> for KcallNumber {
    fn from(value: u32) -> Self {
        match value {
            Self::NR_DEBUG_SYSCALL => KcallNumber::Debug,
            Self::NR_GET_PID_SYSCALL => KcallNumber::GetPid,
            Self::NR_GET_PPID_SYSCALL => KcallNumber::GetPpid,
            Self::NR_GET_TID_SYSCALL => KcallNumber::GetTid,
            Self::NR_EXIT_SYSCALL => KcallNumber::Exit,
            Self::NR_CAP_CTL_SYSCALL => KcallNumber::CapCtl,
            Self::NR_RESUME_SYSCALL => KcallNumber::Resume,
            Self::NR_TERMINATE_SYSCALL => KcallNumber::Terminate,
            Self::NR_EVENT_CTRL_SYSCALL => KcallNumber::EventCtrl,
            Self::NR_SEND_SYSCALL => KcallNumber::Send,
            Self::NR_RECV_SYSCALL => KcallNumber::Recv,
            Self::NR_MEMORY_MAP_SYSCALL => KcallNumber::MemoryMap,
            Self::NR_MEMORY_UNMAP_SYSCALL => KcallNumber::MemoryUnmap,
            Self::NR_MEMORY_UNMAP_RANGE_SYSCALL => KcallNumber::MemoryUnmapRange,
            Self::NR_MEMORY_CTRL_SYSCALL => KcallNumber::MemoryCtrl,
            Self::NR_MEMORY_COPY_SYSCALL => KcallNumber::MemoryCopy,
            Self::NR_ALLOC_MMIO_SYSCALL => KcallNumber::AllocMmio,
            Self::NR_FREE_MMIO_SYSCALL => KcallNumber::FreeMmio,
            Self::NR_MMIO_INFO_SYSCALL => KcallNumber::MmioInfo,
            Self::NR_ALLOC_PMIO_SYSCALL => KcallNumber::AllocPmio,
            Self::NR_FREE_PMIO_SYSCALL => KcallNumber::FreePmio,
            Self::NR_READ_PMIO_SYSCALL => KcallNumber::ReadPmio,
            Self::NR_WRITE_PMIO_SYSCALL => KcallNumber::WritePmio,
            Self::NR_SCHEDULER_YIELD_SYSCALL => KcallNumber::SchedulerYield,
            Self::NR_CREATE_THREAD_SYSCALL => KcallNumber::CreateThread,
            Self::NR_EXIT_THREAD_SYSCALL => KcallNumber::ExitThread,
            Self::NR_JOIN_THREAD_SYSCALL => KcallNumber::JoinThread,
            Self::NR_MUTEX_LOCK_SYSCALL => KcallNumber::MutexLock,
            Self::NR_MUTEX_UNLOCK_SYSCALL => KcallNumber::MutexUnlock,
            Self::NR_COND_SIGNAL_SYSCALL => KcallNumber::CondSignal,
            Self::NR_COND_WAIT_SYSCALL => KcallNumber::CondWait,
            Self::NR_GET_TIME_SYSCALL => KcallNumber::GetTime,
            Self::NR_SLEEP_SYSCALL => KcallNumber::Sleep,
            Self::NR_SET_TDA_SYSCALL => KcallNumber::SetThreadDataArea,
            Self::NR_GET_TDA_SYSCALL => KcallNumber::GetThreadDataArea,
            Self::NR_PUSH_SYSCALL => KcallNumber::Push,
            Self::NR_PULL_SYSCALL => KcallNumber::Pull,
            Self::NR_SNAPSHOT_SYSCALL => KcallNumber::Snapshot,
            Self::NR_DETACH_THREAD_SYSCALL => KcallNumber::DetachThread,
            Self::NR_DUPLICATE_SYSCALL => KcallNumber::Duplicate,
            Self::NR_EXECV_SYSCALL => KcallNumber::Execv,
            Self::NR_SIG_RESTORER_SYSCALL => KcallNumber::SigRestorer,
            Self::NR_SIGACTION_SYSCALL => KcallNumber::Sigaction,
            Self::NR_SIGPROCMASK_SYSCALL => KcallNumber::Sigprocmask,
            Self::NR_KILL_SYSCALL => KcallNumber::Kill,
            Self::NR_SIGRETURN_SYSCALL => KcallNumber::Sigreturn,
            Self::NR_SIGPENDING_SYSCALL => KcallNumber::Sigpending,
            Self::NR_SIGSUSPEND_SYSCALL => KcallNumber::Sigsuspend,
            Self::NR_ALARM_SYSCALL => KcallNumber::Alarm,
            Self::NR_SIGCHECKPOINT_SYSCALL => KcallNumber::Sigcheckpoint,
            Self::NR_RECV_RESTORING_SIGNALS_SYSCALL => KcallNumber::RecvRestoringSignals,
            Self::NR_KILL_THREAD_SYSCALL => KcallNumber::KillThread,
            Self::NR_GET_MONOTONIC_TIME_SYSCALL => KcallNumber::GetMonotonicTime,
            Self::NR_GET_PROCESS_CPU_TIME_SYSCALL => KcallNumber::GetProcessCpuTime,
            Self::NR_GET_THREAD_CPU_TIME_SYSCALL => KcallNumber::GetThreadCpuTime,
            Self::NR_GET_CHILDREN_CPU_TIME_SYSCALL => KcallNumber::GetChildrenCpuTime,
            Self::NR_ADD_CHILDREN_CPU_TIME_SYSCALL => KcallNumber::AddChildrenCpuTime,
            Self::NR_TIMER_CREATE_SYSCALL => KcallNumber::TimerCreate,
            Self::NR_TIMER_SETTIME_SYSCALL => KcallNumber::TimerSettime,
            Self::NR_TIMER_GETTIME_SYSCALL => KcallNumber::TimerGettime,
            Self::NR_TIMER_DELETE_SYSCALL => KcallNumber::TimerDelete,
            Self::NR_TIMER_GETOVERRUN_SYSCALL => KcallNumber::TimerGetoverrun,
            Self::NR_TIMER_WAIT_SYSCALL => KcallNumber::TimerWait,
            Self::NR_SIGTIMEDWAIT_SYSCALL => KcallNumber::Sigtimedwait,
            Self::NR_GET_ENTROPY_SYSCALL => KcallNumber::GetEntropy,
            Self::NR_RECV_GUARDED_SYSCALL => KcallNumber::RecvGuarded,
            Self::NR_MEMORY_OBJECT_CREATE_SYSCALL => KcallNumber::MemoryObjectCreate,
            Self::NR_MEMORY_OBJECT_RESIZE_SYSCALL => KcallNumber::MemoryObjectResize,
            Self::NR_MEMORY_OBJECT_GRANT_SYSCALL => KcallNumber::MemoryObjectGrant,
            Self::NR_MEMORY_OBJECT_MAP_SYSCALL => KcallNumber::MemoryObjectMap,
            Self::NR_MEMORY_OBJECT_DESTROY_SYSCALL => KcallNumber::MemoryObjectDestroy,
            Self::NR_SIGQUEUE_SYSCALL => KcallNumber::Sigqueue,
            _ => KcallNumber::Invalid,
        }
    }
}

// Manual conversion from KcallNumber to u32
impl From<KcallNumber> for u32 {
    fn from(k: KcallNumber) -> Self {
        match k {
            KcallNumber::Debug => KcallNumber::NR_DEBUG_SYSCALL,
            KcallNumber::GetPid => KcallNumber::NR_GET_PID_SYSCALL,
            KcallNumber::GetPpid => KcallNumber::NR_GET_PPID_SYSCALL,
            KcallNumber::GetTid => KcallNumber::NR_GET_TID_SYSCALL,
            KcallNumber::Exit => KcallNumber::NR_EXIT_SYSCALL,
            KcallNumber::CapCtl => KcallNumber::NR_CAP_CTL_SYSCALL,
            KcallNumber::Resume => KcallNumber::NR_RESUME_SYSCALL,
            KcallNumber::Terminate => KcallNumber::NR_TERMINATE_SYSCALL,
            KcallNumber::EventCtrl => KcallNumber::NR_EVENT_CTRL_SYSCALL,
            KcallNumber::Send => KcallNumber::NR_SEND_SYSCALL,
            KcallNumber::Recv => KcallNumber::NR_RECV_SYSCALL,
            KcallNumber::MemoryMap => KcallNumber::NR_MEMORY_MAP_SYSCALL,
            KcallNumber::MemoryUnmap => KcallNumber::NR_MEMORY_UNMAP_SYSCALL,
            KcallNumber::MemoryUnmapRange => KcallNumber::NR_MEMORY_UNMAP_RANGE_SYSCALL,
            KcallNumber::MemoryCtrl => KcallNumber::NR_MEMORY_CTRL_SYSCALL,
            KcallNumber::MemoryCopy => KcallNumber::NR_MEMORY_COPY_SYSCALL,
            KcallNumber::AllocMmio => KcallNumber::NR_ALLOC_MMIO_SYSCALL,
            KcallNumber::FreeMmio => KcallNumber::NR_FREE_MMIO_SYSCALL,
            KcallNumber::MmioInfo => KcallNumber::NR_MMIO_INFO_SYSCALL,
            KcallNumber::AllocPmio => KcallNumber::NR_ALLOC_PMIO_SYSCALL,
            KcallNumber::FreePmio => KcallNumber::NR_FREE_PMIO_SYSCALL,
            KcallNumber::ReadPmio => KcallNumber::NR_READ_PMIO_SYSCALL,
            KcallNumber::WritePmio => KcallNumber::NR_WRITE_PMIO_SYSCALL,
            KcallNumber::SchedulerYield => KcallNumber::NR_SCHEDULER_YIELD_SYSCALL,
            KcallNumber::CreateThread => KcallNumber::NR_CREATE_THREAD_SYSCALL,
            KcallNumber::ExitThread => KcallNumber::NR_EXIT_THREAD_SYSCALL,
            KcallNumber::JoinThread => KcallNumber::NR_JOIN_THREAD_SYSCALL,
            KcallNumber::MutexLock => KcallNumber::NR_MUTEX_LOCK_SYSCALL,
            KcallNumber::MutexUnlock => KcallNumber::NR_MUTEX_UNLOCK_SYSCALL,
            KcallNumber::CondSignal => KcallNumber::NR_COND_SIGNAL_SYSCALL,
            KcallNumber::CondWait => KcallNumber::NR_COND_WAIT_SYSCALL,
            KcallNumber::GetTime => KcallNumber::NR_GET_TIME_SYSCALL,
            KcallNumber::Sleep => KcallNumber::NR_SLEEP_SYSCALL,
            KcallNumber::SetThreadDataArea => KcallNumber::NR_SET_TDA_SYSCALL,
            KcallNumber::GetThreadDataArea => KcallNumber::NR_GET_TDA_SYSCALL,
            KcallNumber::Push => KcallNumber::NR_PUSH_SYSCALL,
            KcallNumber::Pull => KcallNumber::NR_PULL_SYSCALL,
            KcallNumber::Snapshot => KcallNumber::NR_SNAPSHOT_SYSCALL,
            KcallNumber::DetachThread => KcallNumber::NR_DETACH_THREAD_SYSCALL,
            KcallNumber::Duplicate => KcallNumber::NR_DUPLICATE_SYSCALL,
            KcallNumber::Execv => KcallNumber::NR_EXECV_SYSCALL,
            KcallNumber::SigRestorer => KcallNumber::NR_SIG_RESTORER_SYSCALL,
            KcallNumber::Sigaction => KcallNumber::NR_SIGACTION_SYSCALL,
            KcallNumber::Sigprocmask => KcallNumber::NR_SIGPROCMASK_SYSCALL,
            KcallNumber::Kill => KcallNumber::NR_KILL_SYSCALL,
            KcallNumber::Sigreturn => KcallNumber::NR_SIGRETURN_SYSCALL,
            KcallNumber::Sigpending => KcallNumber::NR_SIGPENDING_SYSCALL,
            KcallNumber::Sigsuspend => KcallNumber::NR_SIGSUSPEND_SYSCALL,
            KcallNumber::Alarm => KcallNumber::NR_ALARM_SYSCALL,
            KcallNumber::Sigcheckpoint => KcallNumber::NR_SIGCHECKPOINT_SYSCALL,
            KcallNumber::RecvRestoringSignals => KcallNumber::NR_RECV_RESTORING_SIGNALS_SYSCALL,
            KcallNumber::KillThread => KcallNumber::NR_KILL_THREAD_SYSCALL,
            KcallNumber::GetMonotonicTime => KcallNumber::NR_GET_MONOTONIC_TIME_SYSCALL,
            KcallNumber::GetProcessCpuTime => KcallNumber::NR_GET_PROCESS_CPU_TIME_SYSCALL,
            KcallNumber::GetThreadCpuTime => KcallNumber::NR_GET_THREAD_CPU_TIME_SYSCALL,
            KcallNumber::GetChildrenCpuTime => KcallNumber::NR_GET_CHILDREN_CPU_TIME_SYSCALL,
            KcallNumber::AddChildrenCpuTime => KcallNumber::NR_ADD_CHILDREN_CPU_TIME_SYSCALL,
            KcallNumber::TimerCreate => KcallNumber::NR_TIMER_CREATE_SYSCALL,
            KcallNumber::TimerSettime => KcallNumber::NR_TIMER_SETTIME_SYSCALL,
            KcallNumber::TimerGettime => KcallNumber::NR_TIMER_GETTIME_SYSCALL,
            KcallNumber::TimerDelete => KcallNumber::NR_TIMER_DELETE_SYSCALL,
            KcallNumber::TimerGetoverrun => KcallNumber::NR_TIMER_GETOVERRUN_SYSCALL,
            KcallNumber::TimerWait => KcallNumber::NR_TIMER_WAIT_SYSCALL,
            KcallNumber::Sigtimedwait => KcallNumber::NR_SIGTIMEDWAIT_SYSCALL,
            KcallNumber::GetEntropy => KcallNumber::NR_GET_ENTROPY_SYSCALL,
            KcallNumber::RecvGuarded => KcallNumber::NR_RECV_GUARDED_SYSCALL,
            KcallNumber::MemoryObjectCreate => KcallNumber::NR_MEMORY_OBJECT_CREATE_SYSCALL,
            KcallNumber::MemoryObjectResize => KcallNumber::NR_MEMORY_OBJECT_RESIZE_SYSCALL,
            KcallNumber::MemoryObjectGrant => KcallNumber::NR_MEMORY_OBJECT_GRANT_SYSCALL,
            KcallNumber::MemoryObjectMap => KcallNumber::NR_MEMORY_OBJECT_MAP_SYSCALL,
            KcallNumber::MemoryObjectDestroy => KcallNumber::NR_MEMORY_OBJECT_DESTROY_SYSCALL,
            KcallNumber::Sigqueue => KcallNumber::NR_SIGQUEUE_SYSCALL,
            KcallNumber::Invalid => KcallNumber::NR_INVALID_SYSCALL,
        }
    }
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(test)]
mod tests;
