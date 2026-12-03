// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    fork_handlers::lock_masked,
    pthread::syscall::mutex::lazy_register_mutex,
};
use ::alloc::collections::btree_map::BTreeMap;
use ::spin::{
    Lazy,
    Mutex,
};
use ::sys::{
    error::Error,
    kcall::pm::{
        __kcall_signal_cond,
        __kcall_wait_cond,
    },
    pm::{
        ConditionAddress,
        MutexAddress,
    },
    time::SystemTime,
};
use ::sysapi::sys_types::{
    pthread_cond_t,
    pthread_condattr_t,
    pthread_mutex_t,
};

//==================================================================================================
// Globals
//==================================================================================================

/// Lazily populated cache of condition variable attributes, keyed by the address of the condition
/// variable. `fork()` takes the lock, so its holders block the signals that they could catch (see
/// [`lock_masked()`]).
///
/// Like the cache of mutexes, it never decides whether a condition variable is valid: an operation
/// on an address that it does not know registers the condition variable with default attributes,
/// much like the kernel lazily creates its condition variables on first access
/// (`Process::get_cond`), and destroying such an address has nothing to evict.
pub(super) static CONDITIONS: Lazy<Mutex<BTreeMap<usize, pthread_condattr_t>>> =
    Lazy::new(|| Mutex::new(BTreeMap::new()));

//==================================================================================================
// Standalone Functions
//==================================================================================================

pub fn pthread_cond_broadcast(cond: &pthread_cond_t) -> Result<(), Error> {
    lazy_register_cond(cond);

    let _awakened: usize =
        __kcall_signal_cond(ConditionAddress::from(cond as *const pthread_cond_t as usize), true)?;

    Ok(())
}

pub fn pthread_cond_init(
    cond: &mut pthread_cond_t,
    attr: &pthread_condattr_t,
) -> Result<(), Error> {
    // Register (or re-register) the condition variable's attributes.
    //
    // Initialization is idempotent for the same reasons as `pthread_mutex_init`: it matches the
    // kernel's lazy, per-process recreation model and keeps the userspace registry consistent
    // across `fork()`, where the child inherits this map through copy-on-write memory while the
    // kernel deliberately drops and lazily recreates the underlying objects.
    lock_masked(&CONDITIONS).insert(cond as *const pthread_cond_t as usize, *attr);
    Ok(())
}

pub fn pthread_cond_destroy(cond: &mut pthread_cond_t) -> Result<(), Error> {
    // Evict the condition variable from the cache. As for mutexes, a condition variable that is not
    // cached has nothing to evict, and that is not an error.
    lock_masked(&CONDITIONS).remove(&(cond as *const pthread_cond_t as usize));
    Ok(())
}

pub fn pthread_cond_signal(cond: &pthread_cond_t) -> Result<(), Error> {
    lazy_register_cond(cond);

    let _awakened: usize =
        __kcall_signal_cond(ConditionAddress::from(cond as *const pthread_cond_t as usize), false)?;

    Ok(())
}

pub fn pthread_cond_timedwait(
    cond: &pthread_cond_t,
    mutex: &pthread_mutex_t,
    timeout: Option<SystemTime>,
) -> Result<(), Error> {
    lazy_register_cond(cond);
    lazy_register_mutex(mutex);

    __kcall_wait_cond(
        ConditionAddress::from(cond as *const pthread_cond_t as usize),
        MutexAddress::from(mutex as *const pthread_mutex_t as usize),
        timeout,
    )
}

pub fn pthread_cond_wait(cond: &pthread_cond_t, mutex: &pthread_mutex_t) -> Result<(), Error> {
    lazy_register_cond(cond);
    lazy_register_mutex(mutex);

    __kcall_wait_cond(
        ConditionAddress::from(cond as *const pthread_cond_t as usize),
        MutexAddress::from(mutex as *const pthread_mutex_t as usize),
        None,
    )
}

///
/// # Description
///
/// Registers a condition variable with default attributes, unless it is already registered.
///
/// # Parameters
///
/// - `cond`: Condition variable object.
///
fn lazy_register_cond(cond: &pthread_cond_t) {
    lock_masked(&CONDITIONS)
        .entry(cond as *const pthread_cond_t as usize)
        .or_default();
}
