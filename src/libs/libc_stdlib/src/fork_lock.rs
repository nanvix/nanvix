// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Process-wide locks of the C library that `fork()` takes.
//!
//! The fork handlers of the system call library take these locks before the kernel duplicates the
//! process, so that the child, which has a single thread, does not inherit a lock that another
//! thread of the parent holds. A signal handler may call `fork()`, which would then wait forever
//! for a lock that the thread that it interrupted holds, so the holders of these locks block the
//! signals that they could catch until they release them.

//==================================================================================================
// Imports
//==================================================================================================

use ::core::ops::{
    Deref,
    DerefMut,
};
use ::spin::{
    Mutex,
    MutexGuard,
};
use ::sys::pm::SigSet;

//==================================================================================================
// Structures
//==================================================================================================

/// Guard of a process-wide lock that `fork()` takes, which keeps the signals that the calling
/// thread could catch blocked until the lock is released.
pub(crate) struct MaskedGuard<'a, T> {
    /// Guard of the lock. It is declared first so that it is dropped first: the lock is released
    /// before the signal mask is restored.
    guard: MutexGuard<'a, T>,
    /// Signal mask of the calling thread, which is restored once it is dropped.
    _signal_mask: SignalMask,
}

/// Previous signal mask of the calling thread, or `None` if the signals could not be blocked, which
/// is restored once it is dropped.
struct SignalMask(Option<SigSet>);

//==================================================================================================
// Trait Implementations
//==================================================================================================

impl<T> Deref for MaskedGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.guard
    }
}

impl<T> DerefMut for MaskedGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.guard
    }
}

impl Drop for SignalMask {
    fn drop(&mut self) {
        if let Some(previous) = self.0 {
            set_signal_mask(previous);
        }
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Locks a process-wide lock that `fork()` takes. The signals that the calling thread could catch
/// are blocked from before the lock is taken until after it is released.
///
/// # Parameters
///
/// - `lock`: Lock to take.
///
/// # Returns
///
/// A guard of the lock, which releases it and then restores the signal mask once it is dropped.
///
pub(crate) fn lock_masked<T>(lock: &Mutex<T>) -> MaskedGuard<'_, T> {
    let signal_mask: SignalMask = SignalMask(block_signals());
    MaskedGuard {
        guard: lock.lock(),
        _signal_mask: signal_mask,
    }
}

/// Blocks the signals that the calling thread could catch, and returns its previous signal mask, or
/// `None` if they could not be blocked.
#[cfg(not(feature = "std"))]
fn block_signals() -> Option<SigSet> {
    let blocked: SigSet = !0;
    let mut previous: SigSet = 0;
    // SAFETY: both masks are valid for the duration of the kernel call.
    let result: Result<(), ::sys::error::Error> = unsafe {
        ::sys::kcall::pm::__kcall_sigprocmask(::sys::pm::SIG_SETMASK, &blocked, &mut previous)
    };
    match result {
        Ok(()) => Some(previous),
        Err(_error) => {
            warn!("block_signals(): failed to block signals ({_error:?})");
            None
        },
    }
}

/// Restores a signal mask that [`block_signals()`] returned.
#[cfg(not(feature = "std"))]
fn set_signal_mask(mask: SigSet) {
    // SAFETY: the mask is valid for the duration of the kernel call.
    let result: Result<(), ::sys::error::Error> = unsafe {
        ::sys::kcall::pm::__kcall_sigprocmask(
            ::sys::pm::SIG_SETMASK,
            &mask,
            ::core::ptr::null_mut(),
        )
    };
    if let Err(_error) = result {
        warn!("set_signal_mask(): failed to restore the signal mask ({_error:?})");
    }
}

/// Blocks no signal, as host builds have none to catch.
#[cfg(feature = "std")]
fn block_signals() -> Option<SigSet> {
    None
}

/// Restores no signal mask, as host builds block none.
#[cfg(feature = "std")]
fn set_signal_mask(_mask: SigSet) {}
