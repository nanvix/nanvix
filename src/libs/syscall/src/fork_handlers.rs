// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Handlers that keep the process-wide locks of the library consistent across `fork()`.
//!
//! The child of `fork()` has a single thread, so a lock that another thread of the parent held when
//! the kernel duplicated the process would stay held in the child, with no thread left to release
//! it. Each process-wide lock of the library thus has three fork handlers, like the ones that
//! applications register with `pthread_atfork()`:
//!
//! - `prepare` takes the lock before the kernel duplicates the process, so that no other thread
//!   changes the state that the lock protects while the kernel copies it;
//! - `parent` releases the lock in the parent, whether the kernel duplicated the process or not;
//! - `child` releases the lock in the child, or reinitializes the state that it protects.
//!
//! `fork()` runs the `prepare` handlers in the reverse order of registration, and then the `parent`
//! or `child` handlers in the order of registration, as POSIX specifies for `pthread_atfork()`.
//!
//! # Lock Order
//!
//! [`REGISTRY`] lists the fork handlers of the library in the order of registration, so `fork()`
//! takes the locks in the reverse order, which is the lock order of the library: a thread that
//! holds one of these locks only takes locks that come after it.
//!
//! 1. The fork gate, which is not a lock (see `crate::fork_gate`). `fork()` announces itself only
//!    once it holds the locks that come before the gate, so that no thread waits at the gate while
//!    it holds one of them.
//! 2. The thread registry. Its holders release the stacks of threads, which takes the virtual
//!    address allocator, and allocate memory.
//! 3. The map of memory segments. Its holders reserve address space, which takes the virtual
//!    address allocator, and allocate memory. Its `child` handler also finishes the unmapping of the
//!    ranges that other threads of the parent were unmapping, which takes the virtual address
//!    allocator and the heap, whose `child` handlers run before it.
//! 4. The virtual address allocator. Its holders take no other lock.
//! 5. The request state. Its holders allocate memory.
//! 6. The heap. Its holders take no other lock.
//!
//! A lock that comes after the gate is held across kernel calls, or is taken by threads that hold
//! such locks. The holders of the locks that `fork()` takes block the signals that they could catch,
//! because a handler may call `fork()`, which would wait forever for the lock that the interrupted
//! thread holds. The heap and the request state are the exception, because they are taken too
//! often to block signals around them.

//==================================================================================================
// Structures
//==================================================================================================

/// Fork handlers of a process-wide lock.
struct ForkHandlers {
    /// Takes the lock before the kernel duplicates the process.
    prepare: unsafe fn(),
    /// Releases the lock in the parent.
    parent: unsafe fn(),
    /// Releases the lock in the child, or reinitializes the state that it protects.
    child: unsafe fn(),
}

//==================================================================================================
// Global Variables
//==================================================================================================

/// Fork handlers of the process-wide locks of the library, in the order of registration, which is
/// the reverse of the lock order (see the documentation of this module).
#[cfg(feature = "syscall")]
static REGISTRY: &[ForkHandlers] = &[
    ForkHandlers::releasing_alike(
        ::sysalloc::lock_heap_for_fork,
        ::sysalloc::unlock_heap_after_fork,
    ),
    ForkHandlers::releasing_alike(
        ::sys::ipc::lock_request_states_for_fork,
        ::sys::ipc::unlock_request_states_after_fork,
    ),
    ForkHandlers::releasing_alike(
        ::sysalloc::vaddr::lock_for_fork,
        ::sysalloc::vaddr::unlock_after_fork,
    ),
    ForkHandlers {
        prepare: crate::sys::mman::lock_segments_for_fork,
        parent: crate::sys::mman::unlock_segments_after_fork,
        child: crate::sys::mman::unlock_segments_in_child,
    },
    ForkHandlers::releasing_alike(
        crate::pthread::lock_threads_for_fork,
        crate::pthread::unlock_threads_after_fork,
    ),
    ForkHandlers {
        prepare: crate::fork_gate::announce,
        parent: crate::fork_gate::withdraw,
        child: crate::fork_gate::reset,
    },
];

//==================================================================================================
// Implementations
//==================================================================================================

impl ForkHandlers {
    /// Creates the fork handlers of a lock that the parent and the child release alike.
    const fn releasing_alike(prepare: unsafe fn(), release: unsafe fn()) -> Self {
        Self {
            prepare,
            parent: release,
            child: release,
        }
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Runs the `prepare` handlers of `handlers`, in the reverse order.
///
/// # Safety
///
/// The calling thread must hold none of the locks of `handlers`, and signal delivery must be
/// blocked.
unsafe fn run_prepare(handlers: &[ForkHandlers]) {
    for entry in handlers.iter().rev() {
        // SAFETY: the caller guarantees the preconditions of the handler.
        unsafe { (entry.prepare)() };
    }
}

/// Runs the `parent` handlers of `handlers`, in order.
///
/// # Safety
///
/// [`run_prepare()`] must have run the `prepare` handlers of `handlers` in the calling process.
unsafe fn run_parent(handlers: &[ForkHandlers]) {
    for entry in handlers {
        // SAFETY: the caller guarantees that the `prepare` handler ran.
        unsafe { (entry.parent)() };
    }
}

/// Runs the `child` handlers of `handlers`, in order.
///
/// # Safety
///
/// [`run_prepare()`] must have run the `prepare` handlers of `handlers` in the parent of the calling
/// process, which has a single thread.
unsafe fn run_child(handlers: &[ForkHandlers]) {
    for entry in handlers {
        // SAFETY: the caller guarantees that the `prepare` handler ran in the parent.
        unsafe { (entry.child)() };
    }
}

///
/// # Description
///
/// Takes the process-wide locks of the library, in the lock order, before the calling process is
/// duplicated.
///
/// # Safety
///
/// The calling thread must hold none of these locks, signal delivery must be blocked, and the
/// thread must not use the library until [`parent()`] or [`child()`] releases the locks.
///
#[cfg(feature = "syscall")]
pub(crate) unsafe fn prepare() {
    // SAFETY: the caller guarantees the preconditions.
    unsafe { run_prepare(REGISTRY) };
}

///
/// # Description
///
/// Releases the locks that [`prepare()`] took, in the parent.
///
/// # Safety
///
/// [`prepare()`] must have taken the locks in the calling process.
///
#[cfg(feature = "syscall")]
pub(crate) unsafe fn parent() {
    // SAFETY: the caller guarantees that `prepare()` took the locks.
    unsafe { run_parent(REGISTRY) };
}

///
/// # Description
///
/// Releases in the child the locks that [`prepare()`] took in the parent, or reinitializes the state
/// that they protect.
///
/// # Safety
///
/// The calling process must be a child, which has a single thread, of a process whose thread that
/// called `fork()` took the locks with [`prepare()`].
///
#[cfg(feature = "syscall")]
pub(crate) unsafe fn child() {
    // SAFETY: the caller guarantees that `prepare()` took the locks in the parent.
    unsafe { run_child(REGISTRY) };
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(test)]
mod tests;
