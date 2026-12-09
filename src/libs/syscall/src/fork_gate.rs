// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Gate that lets `fork()` take the locks of its fork guards ahead of the other threads.
//!
//! Spin locks are not fair: a thread that takes a lock back to back, such as one that changes the
//! protection of a large mapping in a loop, can take the lock again right after it releases it, so
//! a `fork()` that waits for the lock could starve. `fork()` therefore announces itself before it
//! takes the locks of its fork guards, and the operations that hold these locks across kernel calls
//! wait while a fork is pending before they take them. A pending `fork()` thus waits only for the
//! operations that already hold the locks.
//!
//! A thread may wait at the gate only while it holds none of the locks that the fork guards take,
//! otherwise the fork would wait for the thread while the thread waits for the fork.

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

/// Number of calls to `fork()` that announced themselves and did not release their locks yet. The
/// gate only steers which thread takes a lock next, and the lock itself synchronizes the data that
/// it protects, so relaxed ordering suffices.
static PENDING_FORKS: AtomicUsize = AtomicUsize::new(0);

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Announces that the calling thread is about to take the locks of the fork guards.
///
pub(crate) fn announce() {
    PENDING_FORKS.fetch_add(1, Ordering::Relaxed);
}

///
/// # Description
///
/// Withdraws an announcement of the calling thread, once it released the locks of the fork guards
/// in the parent.
///
pub(crate) fn withdraw() {
    PENDING_FORKS.fetch_sub(1, Ordering::Relaxed);
}

///
/// # Description
///
/// Clears the announcements that a child inherited. The only thread of the child is the one that
/// called `fork()`, so no fork is pending in the child.
///
pub(crate) fn reset() {
    PENDING_FORKS.store(0, Ordering::Relaxed);
}

///
/// # Description
///
/// Waits until no fork is pending, yielding the processor meanwhile. The calling thread must hold
/// none of the locks that the fork guards take.
///
pub(crate) fn wait() {
    while PENDING_FORKS.load(Ordering::Relaxed) != 0 {
        if let Err(_error) = ::sys::kcall::sched::__kcall_sched_yield() {
            ::syslog::warn!("wait(): failed to yield ({_error:?})");
        }
    }
}
