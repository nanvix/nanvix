// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Spin lock that records a token of its holder.
//!
//! A signal handler may interrupt a thread that holds a lock, and then try to take the same lock,
//! which would wait forever, because only the interrupted thread can release it. An
//! [`OwnerLock`] stores a token of its holder, such as its thread identifier or a stack address, in
//! its lock word, so that a thread can tell that it holds the lock already, and fail fast instead.

//==================================================================================================
// Imports
//==================================================================================================

use ::core::{
    cell::UnsafeCell,
    num::NonZeroUsize,
    ops::{
        Deref,
        DerefMut,
    },
    sync::atomic::{
        AtomicUsize,
        Ordering,
    },
};

//==================================================================================================
// Structures
//==================================================================================================

/// Spin lock whose lock word is a token of its holder, or zero if it is free.
pub struct OwnerLock<T> {
    /// Token of the holder, or zero if the lock is free.
    holder: AtomicUsize,
    /// Data that the lock protects.
    data: UnsafeCell<T>,
}

/// Guard of an [`OwnerLock`], which releases it once it is dropped.
pub struct OwnerLockGuard<'a, T> {
    /// Lock that the guard holds.
    lock: &'a OwnerLock<T>,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl<T> OwnerLock<T> {
    /// Creates a free lock that protects `data`.
    pub const fn new(data: T) -> Self {
        Self {
            holder: AtomicUsize::new(0),
            data: UnsafeCell::new(data),
        }
    }

    ///
    /// # Description
    ///
    /// Takes the lock on behalf of the holder that `token` identifies, if it is free.
    ///
    /// # Parameters
    ///
    /// - `token`: Token of the holder.
    ///
    /// # Returns
    ///
    /// A guard of the lock, or `None` if another holder has it.
    ///
    pub fn try_lock(&self, token: NonZeroUsize) -> Option<OwnerLockGuard<'_, T>> {
        self.holder
            .compare_exchange(0, token.get(), Ordering::Acquire, Ordering::Relaxed)
            .ok()
            .map(|_| OwnerLockGuard { lock: self })
    }

    ///
    /// # Description
    ///
    /// Takes the lock on behalf of the holder that `token` identifies, spinning while another
    /// holder has it.
    ///
    /// # Parameters
    ///
    /// - `token`: Token of the holder.
    ///
    /// # Returns
    ///
    /// A guard of the lock.
    ///
    pub fn lock(&self, token: NonZeroUsize) -> OwnerLockGuard<'_, T> {
        loop {
            if let Some(guard) = self.try_lock(token) {
                return guard;
            }
            ::core::hint::spin_loop();
        }
    }

    /// Returns the token of the holder of the lock, or zero if it is free.
    pub fn holder(&self) -> usize {
        self.holder.load(Ordering::Relaxed)
    }

    ///
    /// # Description
    ///
    /// Releases the lock without a guard, such as one that was forgotten.
    ///
    /// # Safety
    ///
    /// The lock must be held through a guard that was forgotten (see [`core::mem::forget()`]), so
    /// that no guard releases the lock again once another holder has taken it, and no reference to
    /// the data that the lock protects, obtained through that guard, may be used afterwards. The
    /// fork handlers do so: `fork()` forgets the guards of the locks that it takes, and the parent
    /// and the child each release them once.
    ///
    pub unsafe fn force_unlock(&self) {
        self.holder.store(0, Ordering::Release);
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Returns a token of the calling thread for an [`OwnerLock`]: an address on its stack. No other
/// thread has the same token, and the thread can tell that a token is its own if it knows the
/// bounds of its stack, even from a signal handler that interrupted the holder of the lock.
///
/// # Returns
///
/// An address on the stack of the calling thread.
///
#[inline(never)]
pub fn stack_token() -> NonZeroUsize {
    let marker: u8 = 0;
    let address: usize = ::core::hint::black_box(&marker) as *const u8 as usize;
    NonZeroUsize::new(address).unwrap_or(NonZeroUsize::MAX)
}

//==================================================================================================
// Trait Implementations
//==================================================================================================

// SAFETY: the lock serializes the accesses to the data, which a holder may move to its thread.
unsafe impl<T: Send> Sync for OwnerLock<T> {}

// SAFETY: a shared guard gives shared access to the data only, which other threads may share if the
// data is `Sync`. Without this, the guard would be `Sync` whenever the lock is, even for data that
// is not `Sync`.
unsafe impl<T: Sync> Sync for OwnerLockGuard<'_, T> {}

impl<T> Deref for OwnerLockGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        // SAFETY: the guard holds the lock, so no other reference to the data exists.
        unsafe { &*self.lock.data.get() }
    }
}

impl<T> DerefMut for OwnerLockGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        // SAFETY: the guard holds the lock, so no other reference to the data exists.
        unsafe { &mut *self.lock.data.get() }
    }
}

impl<T> Drop for OwnerLockGuard<'_, T> {
    fn drop(&mut self) {
        self.lock.holder.store(0, Ordering::Release);
    }
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(test)]
mod tests;
