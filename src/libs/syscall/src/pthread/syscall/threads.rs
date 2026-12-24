// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    rpc::SignalMaskGuard,
    safe::mem::stack::Stack,
};
use ::alloc::{
    collections::btree_map::BTreeMap,
    vec::Vec,
};
use ::core::ops::{
    Deref,
    DerefMut,
};
use ::spin::{
    Mutex,
    MutexGuard,
};
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    kcall::pm::{
        __kcall_get_thread_data_area,
        __kcall_gettid,
        __kcall_join_thread,
        getpid,
    },
    mm::{
        Address,
        VirtualAddress,
    },
    pm::{
        ProcessIdentifier,
        ThreadIdentifier,
    },
};
use ::sysapi::sys_types::pthread_t;

//==================================================================================================
// Structures
//==================================================================================================

/// State of a registered thread.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ThreadState {
    /// The thread runs, and is joinable.
    Joinable,
    /// The thread runs, and is detached.
    Detached,
    /// The thread finished, and is joinable.
    Finished,
    /// The thread finished, and is detached: it waits to be reaped.
    Reapable,
    /// A thread reaps the thread.
    Reaping,
}

impl ThreadState {
    /// Returns whether the thread is detached.
    fn is_detached(self) -> bool {
        matches!(self, Self::Detached | Self::Reapable | Self::Reaping)
    }
}

/// A registered thread.
struct ThreadRecord {
    /// Identifier of the thread in the kernel, which joining the thread uses.
    tid: ThreadIdentifier,
    /// Stack of the thread.
    stack: Stack,
    /// State of the thread.
    state: ThreadState,
    /// Address of the thread data area of the thread, or zero if it has none.
    tda: usize,
    /// Exit status of the thread once it finished. The kernel keeps only 32 bits of it.
    status: Option<usize>,
}

/// A running thread that `pthread_create()` did not create, such as the main thread, but which
/// created a thread, so that the threads that it created can cancel it.
struct Creator {
    /// Identifier of the thread in the kernel.
    tid: ThreadIdentifier,
    /// Address of the thread data area of the thread.
    tda: usize,
}

/// Registry of the threads that `pthread_create()` created, which owns their stacks.
///
/// A stack is released once its thread terminated, which joining the thread waits for. A joinable
/// thread is joined by `pthread_join()`. A detached thread is not detached in the kernel: once it
/// finished, the next thread that creates, joins, detaches, or exits a thread joins it and releases
/// its stack. A thread stays registered until its stack is released, so that a forked child finds
/// every stack that it inherits. For the same reason, the registry owns the stack of a thread from
/// the moment that `pthread_create()` reserves it: the stack is pending until the thread is
/// registered.
///
/// The registry also counts the threads of the process that did not start to exit, the initial
/// thread included, which it does not register, so that the last thread to exit exits the process
/// (see [`leave()`]).
struct Threads {
    /// Process that registered the threads, which tells a forked child that they are its parent's.
    owner: Option<ProcessIdentifier>,
    /// Registered threads, indexed by identifier.
    records: BTreeMap<pthread_t, ThreadRecord>,
    /// Running threads that `pthread_create()` did not create but which created threads, indexed by
    /// identifier.
    creators: BTreeMap<pthread_t, Creator>,
    /// Stacks of the threads that `pthread_create()` creates, which are not registered yet.
    pending: Vec<Stack>,
    /// Number of threads of the process that did not start to exit.
    live: usize,
    /// Whether the last thread to exit exits the process, so that no thread that a handler of
    /// `atexit()` creates meanwhile exits it again.
    exiting: bool,
    /// Thread that exits the process, if it is known, which exits it again from a handler of one of
    /// its signals that ends it meanwhile.
    exit_owner: Option<ThreadIdentifier>,
}

/// Stack that [`reserve_stack()`] reserved for a thread that the calling thread creates, which the
/// registry holds as pending until [`register()`] or [`release_stack()`] takes it.
#[must_use]
pub(super) struct PendingStack {
    /// Base address of the stack, which identifies it among the pending stacks.
    base: VirtualAddress,
    /// Size of the stack.
    size: usize,
}

/// Registry that the calling thread locked, which keeps the signals that the thread could catch
/// blocked until the registry is unlocked.
struct LockedThreads {
    /// Guard of the registry. It is declared first so that it is dropped first: the registry is
    /// unlocked before the signal mask is restored.
    threads: MutexGuard<'static, Threads>,
    /// Guard of the signal mask of the calling thread, or `None` if the signals could not be
    /// blocked.
    _signal_mask: Option<SignalMaskGuard>,
}

//==================================================================================================
// Global Variables
//==================================================================================================

/// Registry of the threads of the calling process. Lock it with [`lock()`].
static THREADS: Mutex<Threads> = Mutex::new(Threads::new());

//==================================================================================================
// Implementations
//==================================================================================================

impl Threads {
    /// Creates an empty registry, for a process whose only thread is its initial one.
    const fn new() -> Self {
        Self {
            owner: None,
            records: BTreeMap::new(),
            creators: BTreeMap::new(),
            pending: Vec::new(),
            live: 1,
            exiting: false,
            exit_owner: None,
        }
    }

    ///
    /// # Description
    ///
    /// Takes the registry over for the calling process. In a child that `fork()` created, only the
    /// thread that called `fork()` survives, so this releases the stacks of the other threads of
    /// the parent, and the pending stacks of the threads that they were creating. The surviving
    /// thread keeps running on its stack, which stays registered under the identifier that
    /// `pthread_self()` returns in the child. This identifier is the one of the thread in the
    /// parent if the thread cached it, but the kernel identifies the thread differently in the
    /// child. The kernel never recycles thread identifiers, so no thread that the child creates
    /// gets this identifier. The surviving thread has no pending stack: it keeps the signals that
    /// it could catch blocked while it creates a thread, so none of its handlers called `fork()`.
    /// It is the only thread of the child, and no other thread exits the child.
    /// The threads that `pthread_create()` did not create are forgotten: the surviving thread is
    /// recorded again as such once it creates a thread.
    ///
    /// # Parameters
    ///
    /// - `pid`: Identifier of the calling process.
    ///
    fn adopt(&mut self, pid: ProcessIdentifier) {
        let inherited: bool = self.owner.replace(pid).is_some_and(|owner| owner != pid);
        if !inherited {
            return;
        }

        self.live = 1;
        self.exiting = false;
        self.exit_owner = None;
        drop(::core::mem::take(&mut self.pending));
        drop(::core::mem::take(&mut self.creators));

        let marker: u8 = 0;
        let stack_pointer: usize = ::core::ptr::addr_of!(marker) as usize;
        let mut survivor: Option<ThreadRecord> = None;
        for (_thread, record) in ::core::mem::take(&mut self.records) {
            let base: usize = record.stack.base().into_raw_value();
            if stack_pointer.wrapping_sub(base) < record.stack.size() {
                survivor = Some(record);
            } else {
                drop(record);
            }
        }

        let Some(mut record) = survivor else {
            return;
        };
        match (super::try_pthread_self(), __kcall_gettid()) {
            (Ok(thread), Ok(tid)) => {
                record.tid = tid;
                self.records.insert(thread, record);
            },
            (Err(_error), _) | (_, Err(_error)) => {
                // The surviving thread runs on its stack, so keep the stack mapped.
                ::syslog::warn!("adopt(): failed to resolve thread identifier ({_error:?})");
                ::core::mem::forget(record.stack);
            },
        }
    }

    ///
    /// # Description
    ///
    /// Removes a pending stack from the registry.
    ///
    /// # Parameters
    ///
    /// - `stack`: Pending stack to remove.
    ///
    /// # Return Value
    ///
    /// The stack, or `None` if it is not pending.
    ///
    fn take_pending(&mut self, stack: &PendingStack) -> Option<Stack> {
        let index: usize = self
            .pending
            .iter()
            .position(|pending| pending.base() == stack.base)?;
        Some(self.pending.swap_remove(index))
    }
}

impl PendingStack {
    ///
    /// # Description
    ///
    /// Returns the base address of the stack.
    ///
    /// # Return Value
    ///
    /// The base address of the stack.
    ///
    pub(super) fn base(&self) -> VirtualAddress {
        self.base
    }

    ///
    /// # Description
    ///
    /// Returns the size of the stack.
    ///
    /// # Return Value
    ///
    /// The size of the stack in bytes.
    ///
    pub(super) fn size(&self) -> usize {
        self.size
    }
}

//==================================================================================================
// Trait Implementations
//==================================================================================================

impl Deref for LockedThreads {
    type Target = Threads;

    fn deref(&self) -> &Self::Target {
        &self.threads
    }
}

impl DerefMut for LockedThreads {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.threads
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Locks the registry before the calling process is duplicated. This is the `prepare` fork handler
/// of the registry. The lock is taken directly, rather than through [`lock()`]: the child takes the
/// registry over on its next [`lock()`], because the parent owns it.
///
/// # Safety
///
/// Signal delivery must be blocked, and the caller must not create, join, detach, or exit threads
/// until [`unlock_after_fork()`] runs in both the parent and child.
///
pub(crate) unsafe fn lock_for_fork() {
    ::core::mem::forget(THREADS.lock());
}

///
/// # Description
///
/// Unlocks the registry that [`lock_for_fork()`] locked. This is the `parent` and `child` fork
/// handler of the registry.
///
/// # Safety
///
/// [`lock_for_fork()`] must have locked the registry of the calling process.
///
pub(crate) unsafe fn unlock_after_fork() {
    // SAFETY: `lock_for_fork()` forgot the unique guard that locked this process's copy. After
    // fork, the parent and child each unlock their own private copy exactly once.
    unsafe {
        THREADS.force_unlock();
    }
}

///
/// # Description
///
/// Locks the registry, after taking it over for the calling process.
///
/// The lock is held across kernel calls, which map the top pages of the stacks of threads, and
/// unmap the stacks, so the signals that the calling thread could catch stay blocked until the
/// registry is unlocked: a handler may call `fork()`, which takes the lock. The calling thread also
/// waits for pending forks before it takes the lock, so that a fork does not starve behind threads
/// that take the lock back to back.
///
/// # Return Value
///
/// A guard of the registry.
///
fn lock() -> LockedThreads {
    // The calling thread holds none of the locks that `fork()` takes.
    crate::fork_gate::wait();
    let pid: Result<ProcessIdentifier, Error> = getpid();
    let signal_mask: Option<SignalMaskGuard> = match SignalMaskGuard::block_all() {
        Ok(signal_mask) => Some(signal_mask),
        Err(_error) => {
            ::syslog::warn!("lock(): failed to block signals ({_error:?})");
            None
        },
    };
    let mut threads: MutexGuard<'static, Threads> = THREADS.lock();
    match pid {
        Ok(pid) => threads.adopt(pid),
        Err(_error) => ::syslog::warn!("lock(): failed to get process identifier ({_error:?})"),
    }
    LockedThreads {
        threads,
        _signal_mask: signal_mask,
    }
}

///
/// # Description
///
/// Reserves the stack of a thread that the calling thread creates, right above an inaccessible
/// guard area, maps its top page, and holds the stack as pending until [`register()`] or
/// [`release_stack()`] takes it. The kernel maps the other pages of the stack on demand once the
/// thread runs on it. The stack is reserved and recorded with the registry locked, so that a child
/// that `fork()` creates meanwhile releases it (see [`Threads::adopt()`]), as the calling thread
/// does not exist in the child.
///
/// The signals that the calling thread could catch must stay blocked until the stack is taken.
/// Otherwise, a handler could call `fork()`, and then the creation of the thread would resume in the
/// child, on a stack that the child released.
///
/// # Parameters
///
/// - `size`: Minimum size of the stack.
/// - `guard_size`: Minimum size of the guard area. If zero, the stack has no guard area.
///
/// # Return Value
///
/// On success, the pending stack is returned. On failure, an error is returned instead.
///
/// # Errors
///
/// - [`ErrorCode::OutOfMemory`]: There is not enough memory to record the stack.
/// - Any error of [`Stack::with_guard()`].
///
pub(super) fn reserve_stack(size: usize, guard_size: usize) -> Result<PendingStack, Error> {
    let mut threads: LockedThreads = lock();
    // Make room for the record first, so that recording the stack cannot fail once it is mapped.
    if let Err(_error) = threads.pending.try_reserve(1) {
        let reason: &str = "cannot record pending stack";
        ::syslog::warn!("reserve_stack(): {reason} ({_error:?})");
        return Err(Error::new(ErrorCode::OutOfMemory, reason));
    }
    let stack: Stack = Stack::with_guard(size, guard_size)?;
    let pending: PendingStack = PendingStack {
        base: stack.base(),
        size: stack.size(),
    };
    threads.pending.push(stack);
    Ok(pending)
}

///
/// # Description
///
/// Registers a thread that `pthread_create()` created, which takes over the pending stack of the
/// thread. If `pthread_create()` did not create the calling thread, such as the main thread, the
/// calling thread is recorded as well, so that the threads that it creates can cancel it.
///
/// # Parameters
///
/// - `thread`: Identifier of the thread.
/// - `tid`: Identifier of the thread in the kernel.
/// - `stack`: Pending stack of the thread, which the registry releases once the thread terminated.
/// - `tda`: Address of the thread data area of the thread, or zero if it has none.
///
pub(super) fn register(thread: pthread_t, tid: ThreadIdentifier, stack: PendingStack, tda: usize) {
    let mut threads: LockedThreads = lock();
    // The thread runs once it is registered, and only then may it exit.
    threads.live = threads.live.saturating_add(1);
    // Only a child of `fork()` releases pending stacks, and the calling thread does not exist in a
    // child that has the stack.
    let Some(stack) = threads.take_pending(&stack) else {
        ::syslog::error!("register(): stack is not pending (thread={thread:?})");
        return;
    };
    let record: ThreadRecord = ThreadRecord {
        tid,
        stack,
        state: ThreadState::Joinable,
        tda,
        status: None,
    };
    let previous: Option<ThreadRecord> = threads.records.insert(thread, record);
    debug_assert!(previous.is_none(), "thread should not be registered twice");
    record_creator(&mut threads);
}

///
/// # Description
///
/// Records the calling thread as a creator of threads, unless `pthread_create()` created it or it
/// is recorded already.
///
/// # Parameters
///
/// - `threads`: Registry, which the calling thread locked.
///
fn record_creator(threads: &mut Threads) {
    let creator: pthread_t = match super::try_pthread_self() {
        Ok(creator) => creator,
        Err(_error) => {
            ::syslog::warn!("record_creator(): failed to resolve thread identifier ({_error:?})");
            return;
        },
    };
    if threads.records.contains_key(&creator) || threads.creators.contains_key(&creator) {
        return;
    }
    match (__kcall_gettid(), __kcall_get_thread_data_area()) {
        (Ok(tid), Ok(tda)) if !tda.is_null() => {
            let tda: usize = tda as usize;
            threads.creators.insert(creator, Creator { tid, tda });
        },
        (Ok(_), Ok(_)) => ::syslog::warn!("record_creator(): thread data area is not configured"),
        (Err(_error), _) | (_, Err(_error)) => {
            ::syslog::warn!("record_creator(): failed to identify the calling thread ({_error:?})");
        },
    }
}

///
/// # Description
///
/// Releases the pending stack of a thread that `pthread_create()` failed to create.
///
/// # Parameters
///
/// - `stack`: Pending stack of the thread.
///
pub(super) fn release_stack(stack: PendingStack) {
    let mut threads: LockedThreads = lock();
    // Release the stack before unlocking, so that the stack stays pending until it is released.
    drop(threads.take_pending(&stack));
}

///
/// # Description
///
/// Returns the stack of a registered thread.
///
/// # Parameters
///
/// - `thread`: Identifier of the thread.
///
/// # Return Value
///
/// The base address and size of the stack of the thread, and the size of the guard area below
/// it, or `None` if the thread is not registered.
///
pub(super) fn stack_of(thread: pthread_t) -> Option<(VirtualAddress, usize, usize)> {
    lock()
        .records
        .get(&thread)
        .map(|record| (record.stack.base(), record.stack.size(), record.stack.guard_size()))
}

///
/// # Description
///
/// Checks that a thread can be joined, and looks up its identifier in the kernel.
///
/// # Parameters
///
/// - `thread`: Identifier of the thread.
///
/// # Return Value
///
/// On success, the identifier of the thread in the kernel is returned if the thread is registered,
/// and `None` otherwise. On failure, an error is returned instead.
///
/// # Errors
///
/// - [`ErrorCode::InvalidArgument`]: The thread is detached.
///
pub(super) fn joinable(thread: pthread_t) -> Result<Option<ThreadIdentifier>, Error> {
    let threads: LockedThreads = lock();
    let Some(record) = threads.records.get(&thread) else {
        return Ok(None);
    };
    if record.state.is_detached() {
        let reason: &str = "cannot join a detached thread";
        ::syslog::warn!("joinable(): {reason} (thread={thread:?})");
        return Err(Error::new(ErrorCode::InvalidArgument, reason));
    }
    Ok(Some(record.tid))
}

///
/// # Description
///
/// Looks up the identifier in the kernel of a registered thread.
///
/// # Parameters
///
/// - `thread`: Identifier of the thread.
///
/// # Return Value
///
/// The identifier of the thread in the kernel, or `None` if the thread is not registered.
///
pub(super) fn tid_of(thread: pthread_t) -> Option<ThreadIdentifier> {
    lock().records.get(&thread).map(|record| record.tid)
}

///
/// # Description
///
/// Unregisters a thread that terminated, and releases its stack.
///
/// # Parameters
///
/// - `thread`: Identifier of the thread.
///
/// # Return Value
///
/// The whole exit status of the thread, or `None` if the thread is not registered or did not
/// record its exit status.
///
pub(super) fn unregister(thread: pthread_t) -> Option<usize> {
    let mut threads: LockedThreads = lock();
    let record: Option<ThreadRecord> = threads.records.remove(&thread);
    let status: Option<usize> = record.as_ref().and_then(|record| record.status);
    // Release the stack before unlocking, so that the stack stays registered until it is released.
    drop(record);
    status
}

///
/// # Description
///
/// Detaches a registered thread.
///
/// # Parameters
///
/// - `thread`: Identifier of the thread.
///
/// # Return Value
///
/// On success, `true` is returned if the thread is registered, and `false` otherwise. On failure,
/// an error is returned instead.
///
/// # Errors
///
/// - [`ErrorCode::InvalidArgument`]: The thread is already detached.
///
pub(super) fn detach(thread: pthread_t) -> Result<bool, Error> {
    let mut threads: LockedThreads = lock();
    let Some(record) = threads.records.get_mut(&thread) else {
        return Ok(false);
    };
    record.state = match record.state {
        ThreadState::Joinable => ThreadState::Detached,
        ThreadState::Finished => ThreadState::Reapable,
        ThreadState::Detached | ThreadState::Reapable | ThreadState::Reaping => {
            let reason: &str = "thread is already detached";
            ::syslog::warn!("detach(): {reason} (thread={thread:?})");
            return Err(Error::new(ErrorCode::InvalidArgument, reason));
        },
    };
    Ok(true)
}

///
/// # Description
///
/// Records a cancellation request for a thread other than the calling one.
///
/// # Parameters
///
/// - `thread`: Identifier of the thread.
///
/// # Return Value
///
/// On success, the identifier of the thread in the kernel is returned if the thread runs with
/// cancellation enabled, in which case a signal must interrupt it, and `None` otherwise. A thread
/// that finished is left alone, as its outcome is settled. On failure, an error is returned instead.
///
/// # Errors
///
/// - [`ErrorCode::NoSuchProcess`]: No running or finished thread with the identifier `thread` is
///   known.
///
pub(super) fn request_cancel(thread: pthread_t) -> Result<Option<ThreadIdentifier>, Error> {
    // A thread releases its thread data area once it finished, which takes the lock, so the area
    // stays valid while the lock is held.
    let threads: LockedThreads = lock();
    let (tid, tda): (ThreadIdentifier, usize) = match threads.records.get(&thread) {
        Some(record) if matches!(record.state, ThreadState::Joinable | ThreadState::Detached) => {
            (record.tid, record.tda)
        },
        Some(_) => return Ok(None),
        None => match threads.creators.get(&thread) {
            Some(creator) => (creator.tid, creator.tda),
            None => {
                let reason: &str = "no such thread";
                ::syslog::warn!("request_cancel(): {reason} (thread={thread:?})");
                return Err(Error::new(ErrorCode::NoSuchProcess, reason));
            },
        },
    };
    if tda == 0 {
        let reason: &str = "thread has no thread data area";
        ::syslog::warn!("request_cancel(): {reason} (thread={thread:?})");
        return Err(Error::new(ErrorCode::NoSuchProcess, reason));
    }
    // SAFETY: the thread runs, and keeps its thread data area while the lock is held.
    let enabled: bool = unsafe { super::cancel::request(tda as *mut u8) };
    Ok(enabled.then_some(tid))
}

///
/// # Description
///
/// Records that a thread finished, which is the calling thread: a registered thread can now be
/// reaped, and keeps its whole exit status for `pthread_join()`, and a creator is forgotten.
///
/// # Parameters
///
/// - `thread`: Identifier of the calling thread.
/// - `status`: Exit status of the calling thread.
///
pub(super) fn finish(thread: pthread_t, status: usize) {
    let mut threads: LockedThreads = lock();
    if let Some(record) = threads.records.get_mut(&thread) {
        record.state = match record.state {
            ThreadState::Joinable => ThreadState::Finished,
            ThreadState::Detached => ThreadState::Reapable,
            state => state,
        };
        record.status = Some(status);
    } else {
        // A creator is forgotten, as it is about to release its thread data area.
        threads.creators.remove(&thread);
    }
}

///
/// # Description
///
/// Records that the calling thread starts to exit, the initial thread included, and tells whether
/// it is the last thread of the process to do so, which must then exit the process. A thread calls
/// this function once, with the signals that it could catch blocked, so that no handler of the
/// thread exits it twice. Only the last thread unblocks them, while it exits the process, and it
/// stays the last thread: if a handler of one of its signals ends it meanwhile, as soon as the
/// signals are unblocked or while the handlers of `atexit()` run, this function tells it again
/// that it is the last thread, so that it still exits the process from there. A thread that a
/// handler of `atexit()` creates meanwhile is not the last thread when it exits, so that the
/// process does not exit twice.
///
/// # Return Value
///
/// `true` if the calling thread was the last thread of the process that ran, or is the thread that
/// exits the process, and `false` otherwise.
///
pub(super) fn leave() -> bool {
    let caller: Option<ThreadIdentifier> = __kcall_gettid().ok();
    let mut threads: LockedThreads = lock();
    if threads.exiting {
        if caller.is_some() && caller == threads.exit_owner {
            return true;
        }
        threads.live = threads.live.saturating_sub(1);
        return false;
    }
    let last: bool = threads.live == 1;
    threads.live = threads.live.saturating_sub(1);
    if last {
        threads.exiting = true;
        threads.exit_owner = caller;
    }
    last
}

///
/// # Description
///
/// Joins the detached threads that finished, and releases their stacks. Joining such a thread only
/// waits for it to complete its exit. The signals that the calling thread could catch stay blocked
/// from the moment that it claims such a thread until the thread is joined, so that no handler of
/// the calling thread, which may call `execv()`, finds the thread claimed but not joined: the
/// kernel replaces the image of a process that has a single thread only.
///
pub(super) fn reap() {
    loop {
        // Claim a detached thread that finished, so that no other thread reaps it.
        let LockedThreads {
            mut threads,
            _signal_mask: signal_mask,
        }: LockedThreads = lock();
        let reapable: Option<(&pthread_t, &mut ThreadRecord)> = threads
            .records
            .iter_mut()
            .find(|(_, record)| record.state == ThreadState::Reapable);
        let Some((thread, record)) = reapable else {
            // Unlock the registry before the signal mask is restored.
            drop(threads);
            return;
        };
        record.state = ThreadState::Reaping;
        let (thread, tid): (pthread_t, ThreadIdentifier) = (*thread, record.tid);
        drop(threads);

        match join_finished(tid) {
            Ok(()) => {
                // A detached thread has no joiner for its exit status.
                let _status: Option<usize> = unregister(thread);
            },
            Err(_error) => {
                // The thread may still run on its stack, so keep the stack mapped.
                ::syslog::warn!(
                    "reap(): failed to join thread {thread:?}, leaking stack ({_error:?})"
                );
            },
        }
        drop(signal_mask);
    }
}

///
/// # Description
///
/// Waits until a thread terminated, so that it no longer runs on its stack.
///
/// # Parameters
///
/// - `tid`: Identifier of the thread in the kernel.
///
/// # Return Value
///
/// On success, empty is returned. On failure, an error is returned instead.
///
pub(super) fn join_finished(tid: ThreadIdentifier) -> Result<(), Error> {
    loop {
        let mut retval: usize = 0;
        match __kcall_join_thread(tid, &mut retval) {
            Ok(()) => return Ok(()),
            // A signal interrupted the wait, so wait again.
            Err(error) if error.code == ErrorCode::Interrupted => continue,
            // The thread no longer exists, so it terminated.
            Err(error) if error.code == ErrorCode::NoSuchProcess => return Ok(()),
            Err(error) => return Err(error),
        }
    }
}
