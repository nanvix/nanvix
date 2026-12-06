// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use super::ProcessState;
use crate::{
    mm::{
        VirtMemoryManager,
        Vmem,
    },
    pm::{
        sync::{
            condvar::Condvar,
            mutex::Mutex,
        },
        ProcessManager,
    },
};
use ::config::kernel::{
    COND_OPEN_MAX,
    MUTEX_OPEN_MAX,
};
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    pm::{
        ConditionAddress,
        MutexAddress,
        ProcessIdentifier,
    },
};

//==================================================================================================
// Constants
//==================================================================================================

/// First user address that keys a synchronization object. The kernel never dereferences it.
const BASE: usize = 0x1000;

//==================================================================================================
// Test Helpers
//==================================================================================================

/// Creates a process state backed by a fresh virtual memory space.
fn make_process_state() -> Option<ProcessState> {
    // SAFETY: the process and virtual memory managers are initialized before these in-kernel tests
    // run, and access is synchronized during single-threaded kernel startup.
    let pm: &ProcessManager = unsafe { ProcessManager::get() };
    let mm: &VirtMemoryManager = unsafe { VirtMemoryManager::get() };
    let vmem: Vmem = match mm.new_vmem(pm.current_vmem()) {
        Ok(vmem) => vmem,
        Err(error) => {
            error!("failed to create sync-table test address space (error={error:?})");
            return None;
        },
    };
    Some(ProcessState::new(ProcessIdentifier::from(1002), ProcessIdentifier::KERNEL, None, vmem))
}

/// Reports whether a result is an error with the given code.
fn failed_with<T>(result: Result<T, Error>, code: ErrorCode) -> bool {
    matches!(result, Err(error) if error.code == code)
}

//==================================================================================================
// Tests
//==================================================================================================

///
/// # Description
///
/// Verifies that a full table rejects an object at a new address, but still serves every object
/// that it holds, whatever the order in which the objects were created.
///
/// # Returns
///
/// `true` if the full tables reject new objects and serve the objects that they hold, otherwise
/// `false`.
///
fn test_full_tables_serve_held_objects() -> bool {
    let Some(mut state) = make_process_state() else {
        return false;
    };

    // Create the objects in descending address order, so that each one goes first in its table.
    for offset in (0..MUTEX_OPEN_MAX).rev() {
        if state.get_mutex(MutexAddress::from(BASE + offset)).is_err() {
            error!("failed to create a mutex (offset={offset})");
            return false;
        }
    }
    for offset in (0..COND_OPEN_MAX).rev() {
        if state
            .get_cond(ConditionAddress::from(BASE + offset))
            .is_err()
        {
            error!("failed to create a condition variable (offset={offset})");
            return false;
        }
    }

    let new_mutex: MutexAddress = MutexAddress::from(BASE + MUTEX_OPEN_MAX);
    if !failed_with(state.get_mutex(new_mutex), ErrorCode::OutOfMemory) {
        error!("a full mutex table accepted a new mutex");
        return false;
    }
    let new_cond: ConditionAddress = ConditionAddress::from(BASE + COND_OPEN_MAX);
    if !failed_with(state.get_cond(new_cond), ErrorCode::OutOfMemory) {
        error!("a full condition-variable table accepted a new condition variable");
        return false;
    }

    // A full table can only serve an object that it finds, since it has no room to create one.
    for offset in 0..MUTEX_OPEN_MAX {
        if state.get_mutex(MutexAddress::from(BASE + offset)).is_err() {
            error!("a full mutex table did not serve a mutex that it holds (offset={offset})");
            return false;
        }
    }
    for offset in 0..COND_OPEN_MAX {
        if state
            .get_cond(ConditionAddress::from(BASE + offset))
            .is_err()
        {
            error!(
                "a full condition-variable table did not serve a condition variable that it holds \
                 (offset={offset})"
            );
            return false;
        }
    }

    true
}

///
/// # Description
///
/// Verifies that releasing an object frees its entry only once nothing else than the table and the
/// releasing caller references the object, and that releasing an object that the table does not
/// hold fails.
///
/// # Returns
///
/// `true` if the tables free exactly the unreferenced objects, otherwise `false`.
///
fn test_put_frees_unreferenced_objects() -> bool {
    let Some(mut state) = make_process_state() else {
        return false;
    };
    let mutex_addr: MutexAddress = MutexAddress::from(BASE);
    let cond_addr: ConditionAddress = ConditionAddress::from(BASE);

    if !failed_with(state.put_mutex(mutex_addr), ErrorCode::NoSuchEntry)
        || !failed_with(state.put_cond(cond_addr), ErrorCode::NoSuchEntry)
    {
        error!("released an object that the tables do not hold");
        return false;
    }

    // The caller of `put_mutex()` holds a reference to the mutex: another one keeps the entry, so a
    // second release still finds it.
    let Ok(mutex): Result<Mutex, Error> = state.get_mutex(mutex_addr) else {
        error!("failed to create a mutex");
        return false;
    };
    let other: Mutex = mutex.clone();
    if state.put_mutex(mutex_addr).is_err() || state.put_mutex(mutex_addr).is_err() {
        error!("released a mutex that another reference holds");
        return false;
    }
    drop(other);
    if state.put_mutex(mutex_addr).is_err()
        || !failed_with(state.put_mutex(mutex_addr), ErrorCode::NoSuchEntry)
    {
        error!("kept a mutex that only the caller references");
        return false;
    }
    drop(mutex);

    // The caller of `put_cond()` holds no reference to the condition variable: any reference keeps
    // the entry.
    let Ok(cond): Result<Condvar, Error> = state.get_cond(cond_addr) else {
        error!("failed to create a condition variable");
        return false;
    };
    if state.put_cond(cond_addr).is_err() || state.put_cond(cond_addr).is_err() {
        error!("released a condition variable that another reference holds");
        return false;
    }
    drop(cond);
    if state.put_cond(cond_addr).is_err()
        || !failed_with(state.put_cond(cond_addr), ErrorCode::NoSuchEntry)
    {
        error!("kept a condition variable that nothing references");
        return false;
    }

    true
}

//==================================================================================================
// Test Aggregator
//==================================================================================================

///
/// # Description
///
/// Runs the in-kernel tests of the mutex and condition-variable tables of a process.
///
/// # Returns
///
/// `true` if all tests passed, otherwise `false`.
///
pub(super) fn test() -> bool {
    let mut passed: bool = true;
    passed &= run_test!(test_full_tables_serve_held_objects);
    passed &= run_test!(test_put_frees_unreferenced_objects);
    passed
}
