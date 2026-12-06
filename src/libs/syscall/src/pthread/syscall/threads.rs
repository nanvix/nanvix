// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::safe::mem::stack::Stack;
use ::alloc::{
    collections::btree_map::{
        BTreeMap,
        Entry,
    },
    vec::Vec,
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
}

/// A registered thread.
struct ThreadRecord {
    /// Stack of the thread.
    stack: Stack,
    /// State of the thread.
    state: ThreadState,
}

/// Registry of the threads that `pthread_create()` created, which owns their stacks.
///
/// A stack is released once its thread terminated, which joining the thread waits for. A joinable
/// thread is joined by `pthread_join()`. A detached thread is not detached in the kernel: once it
/// finished, the next thread that creates, joins, detaches, or exits a thread joins it and releases
/// its stack.
struct Threads {
    /// Process that registered the threads, which tells a forked child that they are its parent's.
    owner: Option<ProcessIdentifier>,
    /// Threads that were neither joined nor reaped, indexed by identifier.
    records: BTreeMap<pthread_t, ThreadRecord>,
    /// Detached threads that finished, along with their stacks, which wait to be joined.
    finished: Vec<(pthread_t, Stack)>,
}

//==================================================================================================
// Global Variables
//==================================================================================================

/// Registry of the threads of the calling process.
static THREADS: Mutex<Threads> = Mutex::new(Threads::new());

//==================================================================================================
// Implementations
//==================================================================================================

impl Threads {
    /// Creates an empty registry.
    const fn new() -> Self {
        Self {
            owner: None,
            records: BTreeMap::new(),
            finished: Vec::new(),
        }
    }

    ///
    /// # Description
    ///
    /// Takes the registry over for the calling process. In a child that `fork()` created, only the
    /// thread that called `fork()` survives, so this releases the stacks of the other threads of
    /// the parent. The stack that the surviving thread runs on stays mapped for the lifetime of the
    /// child.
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

        let marker: u8 = 0;
        let stack_pointer: usize = ::core::ptr::addr_of!(marker) as usize;
        for (_thread, record) in ::core::mem::take(&mut self.records) {
            let base: usize = record.stack.base().into_raw_value();
            // Keep the stack that the surviving thread runs on, and release the others.
            if stack_pointer.wrapping_sub(base) < record.stack.size() {
                ::core::mem::forget(record.stack);
            } else {
                drop(record);
            }
        }
        self.finished.clear();
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Locks the registry, after taking it over for the calling process.
///
/// # Return Value
///
/// A guard of the registry.
///
fn lock() -> MutexGuard<'static, Threads> {
    let pid: Result<ProcessIdentifier, Error> = getpid();
    let mut threads: MutexGuard<'static, Threads> = THREADS.lock();
    match pid {
        Ok(pid) => threads.adopt(pid),
        Err(_error) => ::syslog::warn!("lock(): failed to get process identifier ({_error:?})"),
    }
    threads
}

///
/// # Description
///
/// Registers a thread that `pthread_create()` created.
///
/// # Parameters
///
/// - `thread`: Identifier of the thread.
/// - `stack`: Stack of the thread, which the registry releases once the thread terminated.
///
pub(super) fn register(thread: pthread_t, stack: Stack) {
    let record: ThreadRecord = ThreadRecord {
        stack,
        state: ThreadState::Joinable,
    };
    let previous: Option<ThreadRecord> = lock().records.insert(thread, record);
    debug_assert!(previous.is_none(), "thread should not be registered twice");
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
/// The base address and size of the stack of the thread, or `None` if the thread is not
/// registered.
///
pub(super) fn stack_of(thread: pthread_t) -> Option<(VirtualAddress, usize)> {
    lock()
        .records
        .get(&thread)
        .map(|record| (record.stack.base(), record.stack.size()))
}

///
/// # Description
///
/// Checks whether a thread is registered as detached.
///
/// # Parameters
///
/// - `thread`: Identifier of the thread.
///
/// # Return Value
///
/// `true` if the thread is registered as detached, and `false` otherwise.
///
pub(super) fn is_detached(thread: pthread_t) -> bool {
    lock()
        .records
        .get(&thread)
        .is_some_and(|record| record.state == ThreadState::Detached)
}

///
/// # Description
///
/// Unregisters a thread that was joined, releasing its stack.
///
/// # Parameters
///
/// - `thread`: Identifier of the thread.
///
pub(super) fn unregister(thread: pthread_t) {
    // Release the stack after unlocking the registry.
    let record: Option<ThreadRecord> = lock().records.remove(&thread);
    drop(record);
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
    let mut guard: MutexGuard<'static, Threads> = lock();
    let threads: &mut Threads = &mut guard;
    let Entry::Occupied(mut entry) = threads.records.entry(thread) else {
        return Ok(false);
    };
    match entry.get().state {
        ThreadState::Joinable => entry.get_mut().state = ThreadState::Detached,
        ThreadState::Finished => {
            let record: ThreadRecord = entry.remove();
            threads.finished.push((thread, record.stack));
        },
        ThreadState::Detached => {
            let reason: &str = "thread is already detached";
            ::syslog::warn!("detach(): {reason} (thread={thread:?})");
            return Err(Error::new(ErrorCode::InvalidArgument, reason));
        },
    }
    Ok(true)
}

///
/// # Description
///
/// Records that a registered thread finished. The calling thread must be that thread.
///
/// # Parameters
///
/// - `thread`: Identifier of the calling thread.
///
pub(super) fn finish(thread: pthread_t) {
    let mut guard: MutexGuard<'static, Threads> = lock();
    let threads: &mut Threads = &mut guard;
    let Entry::Occupied(mut entry) = threads.records.entry(thread) else {
        return;
    };
    match entry.get().state {
        ThreadState::Joinable => entry.get_mut().state = ThreadState::Finished,
        ThreadState::Detached => {
            let record: ThreadRecord = entry.remove();
            threads.finished.push((thread, record.stack));
        },
        ThreadState::Finished => {},
    }
}

///
/// # Description
///
/// Joins the detached threads that finished, and releases their stacks. Joining such a thread only
/// waits for it to complete its exit.
///
pub(super) fn reap() {
    let finished: Vec<(pthread_t, Stack)> = ::core::mem::take(&mut lock().finished);
    for (thread, stack) in finished {
        match join_finished(thread) {
            Ok(()) => drop(stack),
            Err(_error) => {
                // The thread may still run on its stack, so keep the stack mapped.
                ::syslog::warn!(
                    "reap(): failed to join thread {thread:?}, leaking stack ({_error:?})"
                );
                ::core::mem::forget(stack);
            },
        }
    }
}

///
/// # Description
///
/// Waits until a thread that finished terminated, so that it no longer runs on its stack.
///
/// # Parameters
///
/// - `thread`: Identifier of the thread.
///
/// # Return Value
///
/// On success, empty is returned. On failure, an error is returned instead.
///
fn join_finished(thread: pthread_t) -> Result<(), Error> {
    let tid: ThreadIdentifier = thread.try_into()?;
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
