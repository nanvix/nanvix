// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use super::*;

//==================================================================================================
// Unit Tests
//==================================================================================================

/// Tests that the lock records the token of its holder until the guard releases it, and that no
/// other holder can take it meanwhile.
#[test]
fn lock_records_its_holder() {
    let lock: OwnerLock<u32> = OwnerLock::new(0);
    let first: NonZeroUsize = NonZeroUsize::new(1).expect("1 is not zero");
    let second: NonZeroUsize = NonZeroUsize::new(2).expect("2 is not zero");

    let mut guard: OwnerLockGuard<'_, u32> = lock.lock(first);
    *guard += 1;
    assert_eq!(lock.holder(), first.get(), "the lock must record its holder");
    assert!(lock.try_lock(second).is_none(), "another holder must not take a held lock");
    assert!(lock.try_lock(first).is_none(), "the holder must not take its lock twice");

    drop(guard);
    assert_eq!(lock.holder(), 0, "a released lock must have no holder");
    let guard: OwnerLockGuard<'_, u32> = lock.try_lock(second).expect("a free lock can be taken");
    assert_eq!(*guard, 1, "the data must outlive the guards");
}

/// Tests that a forgotten guard keeps the lock until it is forced open, as the fork handlers do.
#[test]
fn force_unlock_releases_a_forgotten_guard() {
    let lock: OwnerLock<()> = OwnerLock::new(());
    ::core::mem::forget(lock.lock(stack_token()));
    assert_ne!(lock.holder(), 0, "a forgotten guard must keep the lock");

    // SAFETY: the forgotten guard does not access the data.
    unsafe { lock.force_unlock() };
    assert!(lock.try_lock(stack_token()).is_some(), "a forced lock must be free");
}
