// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Gates that let `fork()` take some of the locks of the library ahead of the other threads.
//!
//! Spin locks are not fair: a thread that takes a lock back to back, such as one that changes the
//! protection of a large mapping in a loop, can take the lock again right after it releases it, so
//! a `fork()` that waits for the lock could starve. `fork()` therefore announces itself before it
//! takes these locks, and the operations that hold them across kernel calls wait while a fork is
//! pending before they take them. A pending `fork()` thus waits only for the operations that
//! already hold the locks.
//!
//! There are two gates, in the lock order (see `crate::fork_handlers`):
//!
//! - The gate of the dynamic loader comes before its registry of libraries, the first lock that
//!   `fork()` takes. `dlopen()` and `dlclose()` hold the registry across kernel calls, such as those
//!   that read the files of libraries and map them.
//! - The gate of the thread registry and of the `mmap()` family comes right before these locks,
//!   after the locks whose holders may allocate memory, and thus map it.
//!
//! A thread may wait at a gate only while it holds none of the locks that `fork()` takes,
//! otherwise the fork would wait for the thread while the thread waits for the fork. `fork()` takes
//! the locks that come before a gate in the lock order before it announces itself at the gate, so
//! the gate is only raised once no other thread holds them.

//==================================================================================================
// Imports
//==================================================================================================

use ::core::sync::atomic::{
    AtomicUsize,
    Ordering,
};

//==================================================================================================
// Global Variables
//==================================================================================================

/// Number of calls to `fork()` that announced themselves at the gate of the thread registry and of
/// the `mmap()` family, and did not release these locks yet. A gate only steers which thread takes
/// a lock next, and the lock itself synchronizes the data that it protects, so relaxed ordering
/// suffices.
static PENDING_FORKS: AtomicUsize = AtomicUsize::new(0);

/// Number of calls to `fork()` that announced themselves at the gate of the dynamic loader, and did
/// not release its registry of libraries yet.
#[cfg(feature = "dlfcn")]
static PENDING_LOADER_FORKS: AtomicUsize = AtomicUsize::new(0);

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Announces that the calling thread is about to take the locks of the thread registry and of the
/// `mmap()` family. This is the `prepare` fork handler of the gate.
///
pub(crate) fn announce() {
    PENDING_FORKS.fetch_add(1, Ordering::Relaxed);
}

///
/// # Description
///
/// Withdraws an announcement of the calling thread, once it released these locks in the parent.
/// This is the `parent` fork handler of the gate.
///
pub(crate) fn withdraw() {
    PENDING_FORKS.fetch_sub(1, Ordering::Relaxed);
}

///
/// # Description
///
/// Clears the announcements that a child inherited. The only thread of the child is the one that
/// called `fork()`, so no fork is pending in the child. This is the `child` fork handler of the
/// gate.
///
pub(crate) fn reset() {
    PENDING_FORKS.store(0, Ordering::Relaxed);
}

///
/// # Description
///
/// Waits until no fork is pending, yielding the processor meanwhile. The calling thread must hold
/// none of the locks that `fork()` takes.
///
pub(crate) fn wait() {
    wait_while_pending(&PENDING_FORKS);
}

///
/// # Description
///
/// Announces that the calling thread is about to take the registry of the dynamic loader. The
/// `prepare` fork handler of the loader calls it before it takes the registry.
///
#[cfg(feature = "dlfcn")]
pub(crate) fn announce_to_loader() {
    PENDING_LOADER_FORKS.fetch_add(1, Ordering::Relaxed);
}

///
/// # Description
///
/// Withdraws an announcement of the calling thread at the gate of the dynamic loader, once it
/// released the registry in the parent. The `parent` fork handler of the loader calls it.
///
#[cfg(feature = "dlfcn")]
pub(crate) fn withdraw_from_loader() {
    PENDING_LOADER_FORKS.fetch_sub(1, Ordering::Relaxed);
}

///
/// # Description
///
/// Clears the announcements at the gate of the dynamic loader that a child inherited, as
/// [`reset()`] does. The `child` fork handler of the loader calls it.
///
#[cfg(feature = "dlfcn")]
pub(crate) fn reset_loader() {
    PENDING_LOADER_FORKS.store(0, Ordering::Relaxed);
}

///
/// # Description
///
/// Waits until no fork is pending at the gate of the dynamic loader, yielding the processor
/// meanwhile. The calling thread must hold none of the locks that `fork()` takes.
///
#[cfg(feature = "dlfcn")]
pub(crate) fn wait_for_loader() {
    wait_while_pending(&PENDING_LOADER_FORKS);
}

/// Waits until a number of pending forks drops to zero, yielding the processor meanwhile.
fn wait_while_pending(pending: &AtomicUsize) {
    while pending.load(Ordering::Relaxed) != 0 {
        if let Err(_error) = ::sys::kcall::sched::__kcall_sched_yield() {
            ::syslog::warn!("wait_while_pending(): failed to yield ({_error:?})");
        }
    }
}
