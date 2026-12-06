// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::pm::sync::{
    condvar::Condvar,
    mutex::Mutex,
};
use ::config::kernel::{
    COND_OPEN_MAX,
    MAX_SLAB_SIZE,
    MUTEX_OPEN_MAX,
};
use ::core::{
    cmp::Ordering,
    mem,
};
use ::sys::pm::{
    ConditionAddress,
    MutexAddress,
};

//==================================================================================================
// Structures
//==================================================================================================

///
/// # Description
///
/// An entry of a synchronization-object table of a process: an object that is identified, and
/// ordered, by its user address.
///
pub(super) struct SyncEntry<A, O> {
    /// User address that identifies the object.
    address: A,
    /// Synchronization object.
    object: O,
}

/// An entry of the mutex table of a process.
pub(super) type MutexEntry = SyncEntry<MutexAddress, Mutex>;

/// An entry of the condition-variable table of a process.
pub(super) type CondEntry = SyncEntry<ConditionAddress, Condvar>;

// A table keeps its entries in one buffer, which at most doubles its capacity when it fills up. A
// table at its limit thus has a buffer of less than twice the limit in entries, which must fit in the
// kernel heap's largest slab.
::static_assert::assert_eq!(2 * MUTEX_OPEN_MAX * mem::size_of::<MutexEntry>() <= MAX_SLAB_SIZE);
::static_assert::assert_eq!(2 * COND_OPEN_MAX * mem::size_of::<CondEntry>() <= MAX_SLAB_SIZE);

//==================================================================================================
// Implementations
//==================================================================================================

impl<A: Copy, O> SyncEntry<A, O> {
    ///
    /// # Description
    ///
    /// Creates an entry.
    ///
    /// # Parameters
    ///
    /// - `address`: User address that identifies the object.
    /// - `object`: Synchronization object.
    ///
    /// # Returns
    ///
    /// The new entry.
    ///
    pub(super) fn new(address: A, object: O) -> Self {
        Self { address, object }
    }

    ///
    /// # Description
    ///
    /// Returns the user address that identifies the object of the entry, which is the key that
    /// orders the entries of a table.
    ///
    /// # Returns
    ///
    /// The user address of the object.
    ///
    pub(super) fn address(&self) -> A {
        self.address
    }

    ///
    /// # Description
    ///
    /// Returns the synchronization object of the entry.
    ///
    /// # Returns
    ///
    /// A reference to the object.
    ///
    pub(super) fn object(&self) -> &O {
        &self.object
    }
}

//==================================================================================================
// Trait Implementations
//==================================================================================================

impl<A: Ord, O> PartialEq for SyncEntry<A, O> {
    fn eq(&self, other: &Self) -> bool {
        self.address == other.address
    }
}

impl<A: Ord, O> Eq for SyncEntry<A, O> {}

impl<A: Ord, O> PartialOrd for SyncEntry<A, O> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl<A: Ord, O> Ord for SyncEntry<A, O> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.address.cmp(&other.address)
    }
}
