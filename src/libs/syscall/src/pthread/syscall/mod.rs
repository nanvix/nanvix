// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Modules
//==================================================================================================

/// Cancellation requests.
mod cancel;

/// Cancellation cleanup handlers.
mod cleanup;

/// Condition variables.
mod cond;

/// Mutexes.
mod mutex;

/// Read-write locks.
mod rwlock;

/// Semaphores.
mod sem;

/// Thread-specific data area.
mod tda;

/// Implementation of `pthread_attr_destroy()` system call.
mod pthread_attr_destroy;

/// Implementation of `pthread_attr_init()` system call.
mod pthread_attr_init;

/// Implementation of `pthread_attr_getstack()` system call.
mod pthread_attr_getstack;

/// Implementation of `pthread_attr_setstacksize()` system call.
mod pthread_attr_setstacksize;

/// Implementation of `pthread_getattr_np()` system call.
mod pthread_getattr_np;

/// Implementation of `pthread_getschedparam()` system call.
mod pthread_getschedparam;

/// Registry of the threads that `pthread_create()` created.
mod threads;

//==================================================================================================
// Imports
//==================================================================================================

use self::threads::PendingStack;
use crate::fork_handlers::{
    lock_for_fork,
    unlock_after_fork,
};
use ::alloc::boxed::Box;
use ::core::sync::atomic::{
    AtomicBool,
    Ordering,
};
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    kcall::{
        arch,
        pm::{
            __kcall_create_thread,
            __kcall_detach_thread,
            __kcall_exit_thread,
            __kcall_get_thread_data_area,
            __kcall_gettid,
            __kcall_join_thread,
            __kcall_sigprocmask,
        },
        sched::__kcall_sched_yield,
    },
    mm::{
        Address,
        VirtualAddress,
    },
    pm::{
        SigSet,
        ThreadCreateArgs,
        ThreadIdentifier,
        SIG_SETMASK,
    },
};
use ::sysalloc::tda::{
    TDA_TID_OFFSET,
    TDA_TID_UNSET,
};
use ::sysapi::sys_types::pthread_t;

//==================================================================================================
// Exports
//==================================================================================================

pub use cancel::{
    act_if_asynchronous,
    pthread_cancel,
    testcancel,
    testcancel_after_cond_wait,
    testcancel_if_interrupted,
};
pub(crate) use cancel::{
    disable as disable_cancellation,
    must_act as cancellation_pending,
    reset as reset_cancellation,
};
pub use cleanup::{
    pthread_cleanup_pop,
    pthread_cleanup_push,
};
pub use cond::*;
pub use mutex::*;
pub use pthread_attr_destroy::*;
pub use pthread_attr_getstack::*;
pub use pthread_attr_init::*;
pub use pthread_attr_setstacksize::*;
pub use pthread_getattr_np::*;
pub use pthread_getschedparam::*;
pub use rwlock::*;
pub use sem::*;
pub use tda::*;
pub(crate) use threads::{
    lock_for_fork as lock_threads_for_fork,
    unlock_after_fork as unlock_threads_after_fork,
};

//==================================================================================================
// Structures
//==================================================================================================

/// Arguments of [`pthread_start()`].
struct ThreadStartArgs {
    /// Start routine of the thread.
    func: extern "C" fn(usize) -> usize,
    /// Argument of the start routine.
    arg: usize,
    /// Signal mask that the thread restores once it is registered: the one of its creator, but for
    /// [`SIGCANCEL`](::sysapi::signal::SIGCANCEL), which a new thread never has blocked.
    mask: SigSet,
    /// Whether the creator of the thread registered it, which the thread waits for before running.
    registered: AtomicBool,
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

extern "C" fn pthread_start(arg: usize) -> usize {
    let start_args: *mut ThreadStartArgs = arg as *mut ThreadStartArgs;

    // Wait until the creator registers this thread, so that the thread finds itself in the
    // registry, for instance when it detaches itself or finishes. The thread inherited the mask of
    // its creator, which blocks the signals that it could catch, so that no handler runs before.
    // SAFETY: `start_args` stays valid until this thread takes ownership of it below.
    while !unsafe { &(*start_args).registered }.load(Ordering::Acquire) {
        if let Err(_error) = __kcall_sched_yield() {
            ::syslog::warn!("pthread_start(): failed to yield ({_error:?})");
        }
    }

    // SAFETY: the creator no longer accesses `start_args` once it registered this thread.
    let start_args: Box<ThreadStartArgs> = unsafe { Box::from_raw(start_args) };
    let (func, arg): (extern "C" fn(usize) -> usize, usize) = (start_args.func, start_args.arg);
    // A thread that calls `pthread_exit()` never returns here, so the arguments are freed first.
    restore_signals(start_args.mask);
    drop(start_args);
    let retval: usize = func(arg);

    // The thread exits as if it called `pthread_exit()`, which disables cancellation first.
    cancel::disable();

    // Handlers left pending on a normal return are discarded rather than run, because their
    // arguments commonly point into the start routine's stack frame, which is already gone.
    cleanup::discard();

    tda::run_destructors();

    finish_thread(retval);

    if let Err(error) = ::sysalloc::tda::cleanup() {
        ::syslog::warn!("pthread_start(): failed to cleanup thread data area ({error:?})");
    }

    retval
}

///
/// # Description
///
/// Records that the calling thread finished, so that its stack is released once it terminated. If
/// the calling thread is the last thread of the process, the process exits instead, as if the
/// thread called `exit(0)`: the handlers of `atexit()` run, the standard I/O streams are flushed,
/// and the shared mappings of files are written back, before the process exits with status zero.
/// Otherwise, `pthread_join()` reports the whole exit status that the thread records.
///
/// # Parameters
///
/// - `status`: Exit status of the calling thread.
///
fn finish_thread(status: usize) {
    // From here on, the thread only tears itself down, and other threads may wait for it to
    // terminate. Block the signals that it could catch, so that no handler runs on it and waits for
    // one of these threads. The mask is not restored, because the thread terminates, unless it is
    // the last thread, which exits the process instead.
    let mask: Result<SigSet, Error> = block_signals();

    if threads::leave() {
        // No other thread runs, so none waits for this one, and the handlers of `atexit()` must not
        // run with the signals blocked. A handler of a signal that ends the thread from here on
        // makes it leave again, as the thread that exits the process, which it then exits from
        // there.
        if let Ok(mask) = mask {
            restore_signals(mask);
        }
        // SAFETY: the calling thread is the last thread of the process, which exits.
        unsafe { ::libc_stdlib::exit(0) }
    }

    // Release the stacks of detached threads that finished before, so that they do not pile up.
    threads::reap();

    match try_pthread_self() {
        Ok(thread) => threads::finish(thread, status),
        Err(_error) => {
            ::syslog::warn!("finish_thread(): failed to resolve thread identifier ({_error:?})");
        },
    }
}

///
/// # Description
///
/// Blocks the signals that the calling thread could catch.
///
/// # Return Value
///
/// On success, the previous signal mask of the calling thread is returned. On failure, an error is
/// returned instead.
///
fn block_signals() -> Result<SigSet, Error> {
    // The kernel leaves the signals that cannot be blocked unblocked.
    let blocked: SigSet = !0;
    let mut previous: SigSet = 0;
    // SAFETY: `blocked` and `previous` are valid signal sets.
    match unsafe { __kcall_sigprocmask(SIG_SETMASK, &blocked, &mut previous) } {
        Ok(()) => Ok(previous),
        Err(error) => {
            ::syslog::warn!("block_signals(): failed to block signals ({error:?})");
            Err(error)
        },
    }
}

///
/// # Description
///
/// Restores the signal mask of the calling thread that [`block_signals()`] returned.
///
/// # Parameters
///
/// - `mask`: Signal mask to restore.
///
fn restore_signals(mask: SigSet) {
    // SAFETY: `mask` is a valid signal set, and no previous mask is requested.
    if let Err(_error) = unsafe { __kcall_sigprocmask(SIG_SETMASK, &mask, ::core::ptr::null_mut()) }
    {
        ::syslog::warn!("restore_signals(): failed to restore signal mask ({_error:?})");
    }
}

///
/// # Description
///
/// Creates a new thread, with a guard area of the default size below its stack.
///
/// # Parameters
///
/// - `start_routine`: Function to be executed by the thread.
/// - `arg`: Argument passed to the thread function.
/// - `stack_size`: Size of the stack for the new thread.
///
/// # Return Value
///
/// On successful completion, this function returns an identifier for the newly created thread. On
/// failure, this function returns an error that contains the reason for the failure.
///
pub fn pthread_create(
    func: extern "C" fn(usize) -> usize,
    arg: usize,
    stack_size: usize,
) -> Result<pthread_t, Error> {
    pthread_create_with_guard(
        func,
        arg,
        stack_size,
        ::config::memory_layout::USER_THREAD_GUARD_SIZE,
    )
}

///
/// # Description
///
/// Creates a new thread, with an inaccessible guard area below its stack. The guard size is
/// rounded up to whole pages, and the guard area takes no space from the stack.
///
/// # Parameters
///
/// - `start_routine`: Function to be executed by the thread.
/// - `arg`: Argument passed to the thread function.
/// - `stack_size`: Size of the stack for the new thread.
/// - `guard_size`: Size of the guard area. If zero, the new thread gets no guard area.
///
/// # Return Value
///
/// On successful completion, this function returns an identifier for the newly created thread. On
/// failure, this function returns an error that contains the reason for the failure.
///
pub fn pthread_create_with_guard(
    func: extern "C" fn(usize) -> usize,
    arg: usize,
    stack_size: usize,
    guard_size: usize,
) -> Result<pthread_t, Error> {
    ::syslog::trace!(
        "pthread_create_with_guard(): func={:?}, arg={arg:?}, stack_size={stack_size}, \
         guard_size={guard_size}",
        ::core::ptr::addr_of!(func)
    );

    // Release the stacks of detached threads that finished, before allocating a new one.
    threads::reap();

    // Reject undersized stacks, consistent with pthread_attr_setstacksize(). Otherwise
    // `Stack::new()` could succeed with a zero-sized (or too small) stack and the kernel
    // thread-create path would receive an invalid `user_stack_size`.
    if stack_size < ::config::memory_layout::USER_STACK_MIN_SIZE {
        let reason: &'static str = "stack size is smaller than the minimum thread stack size";
        ::syslog::warn!("pthread_create_with_guard(): {reason} (stack_size={stack_size})");
        return Err(Error::new(ErrorCode::InvalidArgument, reason));
    }

    // Block the signals that the calling thread could catch until the new thread is registered.
    // The new thread inherits this mask, and restores the previous one once it is registered.
    // Otherwise, a handler could run on the new thread before, and fork a child in which the
    // thread waits forever for its creator, which does not exist in the child. Nor can a handler
    // of the calling thread fork while the stack of the new thread is pending (see
    // `threads::reserve_stack()`).
    let mask: SigSet = block_signals()?;

    // Create a new stack, right above its guard area, which the registry holds until the thread is
    // registered.
    let stack: PendingStack = match threads::reserve_stack(stack_size, guard_size) {
        Ok(stack) => stack,
        Err(error) => {
            restore_signals(mask);
            return Err(error);
        },
    };

    let user_tda_ptr: Option<*mut u8> =
        match ::sysalloc::tda::alloc(stack.base().into_raw_value(), stack.size()) {
            Ok(user_tda_ptr) => user_tda_ptr,
            Err(error) => {
                threads::release_stack(stack);
                restore_signals(mask);
                return Err(error);
            },
        };
    let user_tda: Option<VirtualAddress> =
        user_tda_ptr.map(|tda_ptr| VirtualAddress::new(tda_ptr as usize));

    let start_args: *mut ThreadStartArgs = Box::into_raw(Box::new(ThreadStartArgs {
        func,
        arg,
        // A thread that acted upon its cancellation request in the handler of `SIGCANCEL` keeps the
        // signal blocked while it runs its cleanup handlers, which may create threads: these must
        // not inherit it blocked, or a request could not interrupt them, as in glibc.
        mask: mask & !cancel::SIGCANCEL_SET,
        registered: AtomicBool::new(false),
    }));
    let mut args: ThreadCreateArgs = ThreadCreateArgs {
        // Placeholder for user wrapper function, it will be overridden by the kernel call interface.
        user_fn: ThreadCreateArgs::NULL_USER_FN,
        user_fn_arg0: pthread_start as *const () as usize,
        user_fn_arg1: start_args as usize,
        user_stack_base: stack.base(),
        user_stack_size: stack.size(),
        user_tda,
    };

    let tid: ThreadIdentifier = match __kcall_create_thread(&mut args) {
        Ok(tid) => tid,
        Err(error) => {
            // Release the stack, and the memory that the thread would have owned, before the signal
            // mask is restored, so that no handler of the calling thread forks meanwhile.
            unsafe {
                drop(Box::from_raw(start_args));
            }
            if let Some(tda_ptr) = user_tda_ptr {
                if let Err(cleanup_error) = unsafe { ::sysalloc::tda::dealloc(tda_ptr) } {
                    ::syslog::warn!(
                        "pthread_create_with_guard(): failed to cleanup thread data area \
                         ({cleanup_error:?})"
                    );
                }
            }
            threads::release_stack(stack);
            restore_signals(mask);
            return Err(error);
        },
    };
    let thread: pthread_t = match tid.try_into() {
        Ok(thread) => thread,
        Err(error) => {
            // The kernel call only returns non-negative thread identifiers, so conversion to
            // `pthread_t` cannot fail. The stack of the live thread stays pending if this invariant
            // is broken.
            unreachable!("pthread_create_with_guard(): invalid thread identifier ({error:?})");
        },
    };

    // Register the thread, which takes over its stack, and let the thread run.
    threads::register(thread, tid, stack, user_tda_ptr.map_or(0, |tda_ptr| tda_ptr as usize));
    // SAFETY: the thread does not free `start_args` before it observes this store.
    unsafe { &(*start_args).registered }.store(true, Ordering::Release);
    restore_signals(mask);

    Ok(thread)
}

///
/// # Description
///
/// Joins a thread.
///
/// # Parameters
///
/// - `thread`: Thread identifier.
///
/// # Return Value
///
/// On successful completion, this function returns the return value of the joined thread. On
/// failure, this function returns an error that contains the reason for the failure.
///
pub fn pthread_join(thread: pthread_t) -> Result<usize, Error> {
    ::syslog::trace!("pthread_join(): thread={thread:?}");

    // Attempt to convert thread identifier.
    let tid: ThreadIdentifier = match thread.try_into() {
        Ok(tid) => tid,
        Err(error) => {
            ::syslog::warn!("pthread_join(): {error:?} (thread={thread:?})");
            return Err(error);
        },
    };

    threads::reap();

    // Threads that are detached in user space are still joinable in the kernel. The thread that
    // survived `fork()` has another identifier in the kernel than the one that it keeps.
    let tid: ThreadIdentifier = threads::joinable(thread)?.unwrap_or(tid);

    let mut retval: usize = 0;
    __kcall_join_thread(tid, &mut retval)?;

    // Release the stack of the thread, which terminated. The kernel keeps only 32 bits of the exit
    // status of a thread, such as `PTHREAD_CANCELED`, so report the whole one that the thread
    // recorded, if `pthread_create()` created it.
    Ok(threads::unregister(thread).unwrap_or(retval))
}

///
/// # Description
///
/// Detaches a thread, so that its resources are released once it terminates, without joining it.
///
/// # Parameters
///
/// - `thread`: Thread identifier.
///
/// # Return Value
///
/// On successful completion, this function returns empty. On failure, this function returns an
/// error that contains the reason for the failure.
///
/// # Errors
///
/// - [`ErrorCode::InvalidArgument`]: The thread is already detached.
/// - [`ErrorCode::NoSuchProcess`]: No thread with the identifier `thread` exists.
///
pub fn pthread_detach(thread: pthread_t) -> Result<(), Error> {
    ::syslog::trace!("pthread_detach(): thread={thread:?}");

    // A thread that pthread_create() created is detached in user space, which joins it once it
    // finished, to release its stack.
    if threads::detach(thread)? {
        threads::reap();
        return Ok(());
    }

    // Let the kernel reap other threads, whose stacks it manages.
    let tid: ThreadIdentifier = match thread.try_into() {
        Ok(tid) => tid,
        Err(error) => {
            ::syslog::warn!("pthread_detach(): {error:?} (thread={thread:?})");
            return Err(error);
        },
    };
    __kcall_detach_thread(tid)
}

///
/// # Description
///
/// Waits until a detached thread that `pthread_create()` created terminated, and releases the
/// stacks of the detached threads that finished, its own included. The library waits so for the
/// threads that it detaches so that `pthread_detach()` and `pthread_join()` reject them.
///
/// # Parameters
///
/// - `thread`: Thread identifier.
///
/// # Return Value
///
/// On successful completion, this function returns empty. On failure, this function returns an
/// error that contains the reason for the failure.
///
pub(crate) fn join_detached(thread: pthread_t) -> Result<(), Error> {
    ::syslog::trace!("join_detached(): thread={thread:?}");

    // The thread that survived `fork()` has another identifier in the kernel than the one that it
    // keeps. A thread that is no longer registered was reaped: the kernel then no longer knows it,
    // and the wait ends at once.
    let tid: ThreadIdentifier = match threads::tid_of(thread) {
        Some(tid) => tid,
        None => thread.try_into()?,
    };
    threads::join_finished(tid)?;

    // Release the stack of the thread, unless another thread that reaps it does.
    threads::reap();

    Ok(())
}

///
/// # Description
///
/// Releases the stacks of the detached threads that finished. The kernel counts these threads as
/// threads of the process until then, so `execv()` calls this function before it replaces the
/// image of the process, which the kernel does for a process that has a single thread only.
///
pub(crate) fn reap_detached() {
    threads::reap();
}

///
/// # Description
///
/// Exits the calling thread. If it is the last thread of the process, the process exits instead,
/// as if the thread called `exit(0)` (see `finish_thread()`). Cancellation is disabled for the
/// thread first, so that no cancellation request is acted upon while it runs its cleanup handlers
/// and the destructors of its thread-specific data.
///
/// # Parameters
///
/// - `retval`: Return value of the thread.
///
/// # Return Value
///
/// On successful completion, this function does not return. On failure, this function returns an
/// error that contains the reason for the failure.
///
pub fn pthread_exit(retval: usize) -> Result<!, Error> {
    ::syslog::trace!("pthread_exit(): retval={:?}", retval);

    cancel::disable();

    cleanup::run();

    tda::run_destructors();

    finish_thread(retval);

    // Attempt to clean up thread data area and check for errors.
    if let Err(error) = ::sysalloc::tda::cleanup() {
        // Log warning and continue exiting, as we are about to terminate the thread anyway.
        ::syslog::warn!("pthread_exit(): failed to cleanup thread data area ({error:?})");
    }

    __kcall_exit_thread(retval)
}

///
/// # Description
///
/// Tells whether the calling thread has a thread data area, which keeps its cached identifier and
/// its cancellation state.
///
/// # Return Value
///
/// `true` if the calling thread has a thread data area, or `false` otherwise.
///
fn has_thread_data_area() -> bool {
    // `is_initialized()` indicates that TDA support was initialized for the process, and
    // `__kcall_get_thread_data_area()` verifies that the calling thread has a valid segment base.
    ::sysalloc::tda::is_initialized()
        && __kcall_get_thread_data_area().is_ok_and(|tda_ptr| !tda_ptr.is_null())
}

///
/// # Description
///
/// Resolves the identifier of the calling thread, preferring the TDA cache over a kernel call.
///
/// # Return Value
///
/// On successful completion, the identifier of the calling thread is returned. On failure, an error
/// that contains the reason for the failure is returned instead.
///
fn try_pthread_self() -> Result<pthread_t, Error> {
    // Fast path: read the cached thread ID from the TDA via segment register.
    if has_thread_data_area() {
        let tid: u32 = unsafe { arch::read_tda_u32(TDA_TID_OFFSET as u32) };

        // Check if the TDA slot contains a valid thread ID.
        if tid != TDA_TID_UNSET {
            return Ok(tid as pthread_t);
        }

        // Cache miss: the TDA slot still holds the TDA_TID_UNSET sentinel because tda::alloc()
        // cannot know the child's TID at allocation time. Resolve via kcall and cache for future
        // calls.
        let real_tid: pthread_t = __kcall_gettid()?.try_into()?;

        unsafe {
            arch::write_tda_u32(TDA_TID_OFFSET as u32, real_tid);
        }

        return Ok(real_tid);
    }

    // Fallback: TDA not yet initialized (early startup).
    __kcall_gettid()?.try_into()
}

///
/// # Description
///
/// Drops, in a child that `fork()` created, the thread-specific data and the cancellation cleanup
/// handlers of the threads of its parent but the one that forked, which do not exist in the child.
/// This state is indexed by the identifier that [`pthread_self()`] returns, which a thread caches
/// before it sets any of this state, and which the only thread of the child inherits from the
/// thread that forked, so the child keeps the state of that thread. The child calls it from
/// [`unlock_registries_in_child()`], once the locks of these registries are released.
///
fn forget_other_threads() {
    match try_pthread_self() {
        Ok(thread) => {
            tda::retain_thread(thread);
            cleanup::retain_thread(thread);
        },
        Err(_error) => {
            ::syslog::warn!(
                "forget_other_threads(): failed to resolve thread identifier ({_error:?})"
            );
        },
    }
}

///
/// # Description
///
/// Returns the identifier of the calling thread.
///
/// # Return Value
///
/// The identifier of the calling thread.
///
/// # Safety Notes
///
/// This function panics if the calling thread is unable to resolve its own identifier. POSIX
/// reserves no return value to report such a failure.
///
pub fn pthread_self() -> pthread_t {
    try_pthread_self().expect("pthread_self(): failed to resolve thread identifier")
}

///
/// # Description
///
/// Takes the locks of the registries of the cleanup handlers, of the condition variables, of the
/// mutexes, of the read-write locks, and of the thread-specific data, in this order, before the
/// calling process is duplicated. This is the `prepare` fork handler of the registries.
///
pub(crate) fn lock_registries_for_fork() {
    lock_for_fork(&cleanup::CLEANUP_HANDLERS);
    lock_for_fork(&cond::CONDITIONS);
    lock_for_fork(&mutex::MUTEXES);
    lock_for_fork(&rwlock::RWLOCKS);
    lock_for_fork(&tda::THREAD_DATA);
}

///
/// # Description
///
/// Releases the locks of the registries that [`lock_registries_for_fork()`] took, in the parent.
/// This is the `parent` fork handler of the registries.
///
/// # Safety
///
/// [`lock_registries_for_fork()`] must have taken the locks in the calling process.
///
pub(crate) unsafe fn unlock_registries_in_parent() {
    // SAFETY: the caller guarantees that `lock_registries_for_fork()` took the locks.
    unsafe {
        unlock_after_fork(&tda::THREAD_DATA);
        unlock_after_fork(&rwlock::RWLOCKS);
        unlock_after_fork(&mutex::MUTEXES);
        unlock_after_fork(&cond::CONDITIONS);
        unlock_after_fork(&cleanup::CLEANUP_HANDLERS);
    }
}

///
/// # Description
///
/// Releases, in the child, the locks of the registries that [`lock_registries_for_fork()`] took in
/// the parent, and the lock of the state of each read-write lock. Then drops the thread-specific
/// data and the cleanup handlers of the threads of the parent that do not exist in the child (see
/// [`forget_other_threads()`]), and the cancellation request pending for the thread that forked.
/// This is the `child` fork handler of the registries.
///
/// # Safety
///
/// The calling process must be a child, which has a single thread, of a process whose thread that
/// called `fork()` took the locks with [`lock_registries_for_fork()`].
///
pub(crate) unsafe fn unlock_registries_in_child() {
    // SAFETY: the caller guarantees that `lock_registries_for_fork()` took the locks in the parent.
    unsafe {
        unlock_after_fork(&tda::THREAD_DATA);
        rwlock::unlock_in_child();
        unlock_after_fork(&mutex::MUTEXES);
        unlock_after_fork(&cond::CONDITIONS);
        unlock_after_fork(&cleanup::CLEANUP_HANDLERS);
    }
    forget_other_threads();
    cancel::forget_request();
}
