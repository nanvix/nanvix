// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::fork_handlers::lock_masked;
use ::alloc::collections::btree_map::BTreeMap;
use ::spin::{
    Lazy,
    Mutex,
};
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    kcall::pm::{
        __kcall_lock_mutex,
        __kcall_unlock_mutex,
    },
    pm::MutexAddress,
    time::SystemTime,
};
use ::sysapi::sys_types::{
    pthread_mutex_t,
    pthread_mutexattr_t,
};

//==================================================================================================
// Global Variables
//==================================================================================================

/// Lazily populated cache of mutex attributes, keyed by the address of the mutex. `fork()` takes the
/// lock, so its holders block the signals that they could catch (see [`lock_masked()`]).
///
/// The cache never decides whether a mutex is valid. An operation on an address that it does not
/// know registers the mutex with default attributes, much like the kernel lazily creates mutexes on
/// first access (`Process::get_mutex`), and destroying such an address has nothing to evict.
/// Presence in this cache cannot be relied upon anyway: it lives in ordinary process memory, so a
/// child created by `fork()` inherits a copy-on-write snapshot of it, while the kernel drops the
/// child's mutexes and recreates them lazily.
pub(super) static MUTEXES: Lazy<Mutex<BTreeMap<usize, pthread_mutexattr_t>>> =
    Lazy::new(|| Mutex::new(BTreeMap::new()));

//==================================================================================================
// Standalone Functions
//==================================================================================================

pub fn pthread_mutex_init(
    mutex: &mut pthread_mutex_t,
    attr: &pthread_mutexattr_t,
) -> Result<(), Error> {
    // Register (or re-register) the mutex's attributes.
    //
    // Initialization is idempotent: an existing entry for this address is overwritten rather than
    // rejected. This mirrors the kernel, which keeps mutexes in a per-process table and lazily
    // (re)creates them on access (`Process::get_mutex` uses `or_insert_with`). It is also what
    // makes `fork()` work: the kernel intentionally drops the child's inherited mutexes and
    // recreates them lazily, but this userspace registry is inherited through copy-on-write
    // memory, so a child that re-initializes a mutex (e.g. CPython rebuilding its GIL in
    // `PyOS_AfterFork_Child`) would otherwise observe a stale, already-registered entry and fail.
    // POSIX leaves re-initialization of an initialized mutex undefined and glibc/musl tolerate it;
    // Nanvix defines it as "reset", consistent with its lazy, kernel-backed model.
    lock_masked(&MUTEXES).insert(mutex as *const pthread_mutex_t as usize, *attr);
    Ok(())
}

pub fn pthread_mutex_destroy(mutex: &mut pthread_mutex_t) -> Result<(), Error> {
    // Evict the mutex from the cache. A mutex that is not cached has nothing to evict, and that is
    // not an error: the cache cannot tell a mutex that was never initialized from a valid one that
    // this process has not used yet (see `MUTEXES`). glibc and musl do not report this case either.
    lock_masked(&MUTEXES).remove(&(mutex as *const pthread_mutex_t as usize));
    Ok(())
}

pub fn pthread_mutex_lock(mutex: &mut pthread_mutex_t) -> Result<(), Error> {
    pthread_mutex_timedlock(mutex, None)
}

pub fn pthread_mutex_timedlock(
    mutex: &mut pthread_mutex_t,
    timeout: Option<SystemTime>,
) -> Result<(), Error> {
    lazy_register_mutex(mutex);

    // POSIX forbids `EINTR`, so the lock is waited for again once a caught signal, such as the one
    // that carries cancellation requests, is handled. The timeout is an absolute time.
    loop {
        match __kcall_lock_mutex(
            MutexAddress::from(mutex as *const pthread_mutex_t as usize),
            timeout,
        ) {
            Err(error) if error.code == ErrorCode::Interrupted => continue,
            result => return result,
        }
    }
}

pub fn pthread_mutex_trylock(mutex: &mut pthread_mutex_t) -> Result<(), Error> {
    lazy_register_mutex(mutex);

    // Try to lock the mutex and parse the result.
    match __kcall_lock_mutex(
        MutexAddress::from(mutex as *const pthread_mutex_t as usize),
        Some(SystemTime::default()),
    ) {
        // Success.
        Ok(()) => Ok(()),
        // Failure.
        Err(error) => {
            // Check if we have to interpose the error.
            if error.code == ErrorCode::OperationTimedOut {
                ::syslog::warn!("pthread_mutex_trylock(): mutex is already locked");
                // Mutex is already locked.
                Err(Error::new(ErrorCode::ResourceBusy, "mutex is already locked"))
            } else {
                ::syslog::warn!(
                    "pthread_mutex_trylock(): failed to lock mutex (error={:?})",
                    error
                );
                // Some other error occurred.
                Err(error)
            }
        },
    }
}

pub fn pthread_mutex_unlock(mutex: &mut pthread_mutex_t) -> Result<(), Error> {
    lazy_register_mutex(mutex);

    __kcall_unlock_mutex(MutexAddress::from(mutex as *const pthread_mutex_t as usize))
}

///
/// # Description
///
/// Registers a mutex with default attributes, unless it is already registered.
///
/// # Parameters
///
/// - `mutex`: Mutex object.
///
pub(super) fn lazy_register_mutex(mutex: &pthread_mutex_t) {
    lock_masked(&MUTEXES)
        .entry(mutex as *const pthread_mutex_t as usize)
        .or_default();
}
