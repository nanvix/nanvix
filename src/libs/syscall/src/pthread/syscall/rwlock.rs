// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::fork_handlers::{
    lock_masked,
    MaskedGuard,
};
use ::alloc::{
    boxed::Box,
    collections::btree_map::BTreeMap,
    sync::Arc,
};
use ::spin::{
    Lazy,
    Mutex,
    MutexGuard,
};
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    kcall::pm::{
        __kcall_lock_mutex,
        __kcall_signal_cond,
        __kcall_unlock_mutex,
        __kcall_wait_cond,
    },
    pm::{
        ConditionAddress,
        MutexAddress,
    },
};
use ::sysapi::{
    pthread::{
        PTHREAD_PROCESS_PRIVATE,
        PTHREAD_PROCESS_SHARED,
    },
    sys_types::{
        pthread_rwlock_t,
        pthread_rwlockattr_t,
    },
};

//==================================================================================================
// Read-Write Lock Runtime Structure
//==================================================================================================

/// Runtime state stored for each read-write lock.
#[derive(Debug)]
pub(super) struct ReadWriteLockState {
    /// User-provided (or default) attributes.
    _attr: pthread_rwlockattr_t,
    /// Number of readers currently holding the lock.
    readers: usize,
    /// Whether a writer currently holds the lock.
    writer_active: bool,
    /// Number of writers waiting. Used to give preference to writers once they arrive.
    writers_waiting: usize,
    /// Raw allocation backing the state mutex address.
    state_mutex: *mut u8,
    /// Raw allocation backing the readers condition variable address.
    readers_cond: *mut u8,
    /// Raw allocation backing the writers condition variable address.
    writers_cond: *mut u8,
}

impl ReadWriteLockState {
    ///
    /// # Description
    ///
    /// Creates a new `ReadWriteLockState` with the given attributes.
    ///
    /// # Parameters
    ///
    /// - `attr`: The attributes to use for the read-write lock.
    ///
    /// # Return Value
    ///
    /// This function returns a new instance of `ReadWriteLockState`.
    ///
    fn new(attr: pthread_rwlockattr_t) -> Self {
        // Allocate three distinct heap cells to serve as unique stable addresses for the underlying
        // kernel synchronization primitives.
        let state_mutex: *mut u8 = Box::into_raw(Box::new(0u8));
        let readers_cond: *mut u8 = Box::into_raw(Box::new(0u8));
        let writers_cond: *mut u8 = Box::into_raw(Box::new(0u8));
        Self {
            _attr: attr,
            readers: 0,
            writer_active: false,
            writers_waiting: 0,
            state_mutex,
            readers_cond,
            writers_cond,
        }
    }
}

// SAFETY: `ReadWriteLockState` only contains primitive integers and
// `MutexAddress`/`ConditionAddress` (newtype wrappers around integers). The raw pointers were only
// used to provide stable unique addresses; they are not dereferenced after creation. Thus it is
// safe to share between threads.
unsafe impl Send for ReadWriteLockState {}
unsafe impl Sync for ReadWriteLockState {}

impl Drop for ReadWriteLockState {
    fn drop(&mut self) {
        unsafe {
            // SAFETY: Pointers were obtained from Box::into_raw in new() and we ensure drop
            // occurs exactly once when the runtime structure is removed from the global map.
            let _ = Box::from_raw(self.state_mutex);
            let _ = Box::from_raw(self.readers_cond);
            let _ = Box::from_raw(self.writers_cond);
        }
    }
}

//==================================================================================================
// Type Aliases
//==================================================================================================

/// Read-write lock.
type ReadWriteLock = Arc<Mutex<ReadWriteLockState>>;

//==================================================================================================
// Global Variables
//==================================================================================================

/// Lazily populated cache of the runtime state of read-write locks, keyed by the address of the
/// read-write lock. `fork()` takes the lock, so its holders block the signals that they could catch
/// (see [`lock_masked()`]).
///
/// The cache never decides whether a read-write lock is valid. An operation on an address that it
/// does not know registers the read-write lock with default attributes, much like the kernel lazily
/// creates the mutexes and condition variables that back the runtime state on first access, and
/// destroying such an address has nothing to evict. Presence in this cache cannot be relied upon
/// anyway: it lives in ordinary process memory, so a child created by `fork()` inherits a
/// copy-on-write snapshot of it, while the kernel drops the child's mutexes and condition variables
/// and recreates them lazily.
pub(super) static RWLOCKS: Lazy<Mutex<BTreeMap<usize, ReadWriteLock>>> =
    Lazy::new(|| Mutex::new(BTreeMap::new()));

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Releases, in a child that `fork()` created, the lock of the map of read-write locks, which
/// `fork()` took, and the lock of the state of each read-write lock, which other threads of the
/// parent may have held, because its holders do not hold the lock of the map.
///
/// # Safety
///
/// The calling process must be a child, which has a single thread, of a process whose thread that
/// called `fork()` took the lock of the map.
///
pub(super) unsafe fn unlock_in_child() {
    // SAFETY: the caller guarantees that `fork()` took the lock in the parent.
    unsafe { crate::fork_handlers::unlock_after_fork(&RWLOCKS) };
    for state in RWLOCKS.lock().values() {
        // SAFETY: the threads that held the lock of the state, if any, do not exist in the child.
        unsafe { state.force_unlock() };
    }
}

///
/// # Description
///
/// Initializes a read-write lock.
///
/// # Parameters
///
/// - `rwlock`: Read-write lock object.
/// - `attr`: Read-write lock attributes.
///
/// # Return Value
///
/// On success, this function returns empty. On failure, it returns an error describing the reason
/// for the failure.
///
/// # Errors
///
/// - `InvalidArgument`: `attr` is not initialized, or `attr` holds an invalid process-sharing
///   attribute.
/// - `OperationNotSupported`: `attr` requests a process-shared read-write lock.
///
pub fn pthread_rwlock_init(
    rwlock: &mut pthread_rwlock_t,
    attr: &pthread_rwlockattr_t,
) -> Result<(), Error> {
    // Check if the read-write lock attributes object is initialized.
    if !attr.is_initialized() {
        let reason: &str = "read-write lock attributes are not initialized";
        ::syslog::warn!("pthread_rwlock_init(): {reason}");
        return Err(Error::new(ErrorCode::InvalidArgument, reason));
    }

    // Check if the process-sharing attribute is supported.
    match attr.pshared() {
        PTHREAD_PROCESS_PRIVATE => {},
        PTHREAD_PROCESS_SHARED => {
            let reason: &str = "process-shared read-write locks are not supported";
            ::syslog::warn!("pthread_rwlock_init(): {reason}");
            return Err(Error::new(ErrorCode::OperationNotSupported, reason));
        },
        pshared => {
            let reason: &str = "invalid process-sharing attribute";
            ::syslog::warn!("pthread_rwlock_init(): {reason} (pshared={pshared})");
            return Err(Error::new(ErrorCode::InvalidArgument, reason));
        },
    }

    // Register (or re-register) the read-write lock with fresh runtime state.
    //
    // Initialization is idempotent: an existing entry for this address is replaced rather than
    // rejected, which resets the read-write lock. This is what makes `fork()` work: the registry is
    // inherited through copy-on-write memory, with the state of the read-write locks that other
    // threads of the parent held, so a child that re-initializes an inherited read-write lock would
    // otherwise observe a stale entry and fail. POSIX leaves re-initialization of an initialized
    // read-write lock undefined; Nanvix defines it as "reset", as it does for mutexes and condition
    // variables.
    lock_masked(&RWLOCKS).insert(
        rwlock as *const pthread_rwlock_t as usize,
        Arc::new(Mutex::new(ReadWriteLockState::new(*attr))),
    );
    Ok(())
}

///
/// # Description
///
/// Destroys a read-write lock.
///
/// # Parameters
///
/// - `rwlock`: Read-write lock object.
///
/// # Return Value
///
/// On success, this function returns empty. On failure, it returns an error describing the reason
/// for the failure.
///
/// # Errors
///
/// - `ResourceBusy`: `rwlock` is locked.
///
pub fn pthread_rwlock_destroy(rwlock: &mut pthread_rwlock_t) -> Result<(), Error> {
    let mut rwlocks: MaskedGuard<'_, BTreeMap<usize, ReadWriteLock>> = lock_masked(&RWLOCKS);
    let key: usize = rwlock as *const pthread_rwlock_t as usize;

    // Check if the read-write lock is busy.
    if let Some(runtime) = rwlocks.get(&key) {
        let locked_runtime_rwlock: MutexGuard<'_, ReadWriteLockState> = runtime.lock();
        if locked_runtime_rwlock.readers != 0 || locked_runtime_rwlock.writer_active {
            let reason: &str = "read-write lock is busy";
            ::syslog::warn!("pthread_rwlock_destroy(): {}", reason);
            return Err(Error::new(ErrorCode::ResourceBusy, reason));
        }
    }

    // Evict the read-write lock from the cache. A read-write lock that is not cached has nothing to
    // evict, and that is not an error: the cache cannot tell a read-write lock that was never
    // initialized from a valid one that this process has not used yet (see `RWLOCKS`). glibc and
    // musl do not report this case either.
    rwlocks.remove(&key);

    Ok(())
}

///
/// # Description
///
/// Acquires a read lock on a read-write lock. Interrupted condition waits are retried.
///
/// # Parameters
///
/// - `rwlock`: Read-write lock object.
///
/// # Return Value
///
/// On success, this function returns empty. On failure, it returns an error describing the reason
/// for the failure.
///
pub fn pthread_rwlock_rdlock(rwlock: &mut pthread_rwlock_t) -> Result<(), Error> {
    let runtime_rwlock: ReadWriteLock = get_runtime_rwlock(rwlock);

    let (mutex_addr, readers_cond_addr): (MutexAddress, ConditionAddress) = {
        let locked_runtime_rwlock: MutexGuard<'_, ReadWriteLockState> = runtime_rwlock.lock();
        let mutex_addr: MutexAddress =
            MutexAddress::from(locked_runtime_rwlock.state_mutex as usize);
        let readers_cond_addr: ConditionAddress =
            ConditionAddress::from(locked_runtime_rwlock.readers_cond as usize);
        (mutex_addr, readers_cond_addr)
    };

    // Protect state.
    __kcall_lock_mutex(mutex_addr, None)?;

    loop {
        let should_wait: bool = {
            let mut locked_runtime_rwlock: MutexGuard<'_, ReadWriteLockState> =
                runtime_rwlock.lock();
            if !locked_runtime_rwlock.writer_active && locked_runtime_rwlock.writers_waiting == 0 {
                locked_runtime_rwlock.readers += 1;
                false
            } else {
                true
            }
        };

        if !should_wait {
            __kcall_unlock_mutex(mutex_addr)?;
            break Ok(());
        }
        if let Err(error) = __kcall_wait_cond(readers_cond_addr, mutex_addr, None) {
            if error.code == ErrorCode::Interrupted {
                continue;
            }
            ::syslog::warn!("pthread_rwlock_rdlock(): condition wait failed (error={error:?})");
            __kcall_unlock_mutex(mutex_addr)?;
            return Err(error);
        }
    }
}

///
/// # Description
///
/// Acquires a write lock on a read-write lock. Interrupted condition waits are retried.
///
/// # Parameters
///
/// - `rwlock`: Read-write lock object.
///
/// # Return Value
///
/// On success, this function returns empty. On failure, it returns an error describing the reason
/// for the failure.
///
pub fn pthread_rwlock_wrlock(rwlock: &mut pthread_rwlock_t) -> Result<(), Error> {
    let runtime_rwlock: ReadWriteLock = get_runtime_rwlock(rwlock);

    let (mutex_addr, writers_cond_addr): (MutexAddress, ConditionAddress) = {
        let locked_runtime_rwlock: MutexGuard<'_, ReadWriteLockState> = runtime_rwlock.lock();
        let mutex_addr: MutexAddress =
            MutexAddress::from(locked_runtime_rwlock.state_mutex as usize);
        let writers_cond_addr: ConditionAddress =
            ConditionAddress::from(locked_runtime_rwlock.writers_cond as usize);
        (mutex_addr, writers_cond_addr)
    };

    __kcall_lock_mutex(mutex_addr, None)?;

    {
        let mut runtime: MutexGuard<'_, ReadWriteLockState> = runtime_rwlock.lock();
        runtime.writers_waiting += 1;
    }

    loop {
        let mut acquired: bool = false;
        {
            let mut runtime: MutexGuard<'_, ReadWriteLockState> = runtime_rwlock.lock();
            if !runtime.writer_active && runtime.readers == 0 {
                runtime.writer_active = true;
                runtime.writers_waiting -= 1;
                acquired = true;
            }
        }

        if acquired {
            __kcall_unlock_mutex(mutex_addr)?;
            break Ok(());
        }
        if let Err(error) = __kcall_wait_cond(writers_cond_addr, mutex_addr, None) {
            if error.code == ErrorCode::Interrupted {
                continue;
            }
            ::syslog::warn!("pthread_rwlock_wrlock(): condition wait failed (error={error:?})");
            let (readers_cond_addr, wake_readers, wake_writer): (ConditionAddress, bool, bool) = {
                let mut runtime: MutexGuard<'_, ReadWriteLockState> = runtime_rwlock.lock();
                runtime.writers_waiting -= 1;
                (
                    ConditionAddress::from(runtime.readers_cond as usize),
                    !runtime.writer_active && runtime.writers_waiting == 0,
                    !runtime.writer_active && runtime.readers == 0 && runtime.writers_waiting > 0,
                )
            };
            // Removing the last queued writer can make blocked readers eligible.
            let wake_result: Result<(), Error> = if wake_writer {
                __kcall_signal_cond(writers_cond_addr, false).map(|_| ())
            } else if wake_readers {
                __kcall_signal_cond(readers_cond_addr, true).map(|_| ())
            } else {
                Ok(())
            };
            let unlock_result: Result<(), Error> = __kcall_unlock_mutex(mutex_addr);
            wake_result.and(unlock_result)?;
            return Err(error);
        }
    }
}

///
/// # Description
///
/// Releases a read or write lock held on a read-write lock.
///
/// # Parameters
///
/// - `rwlock`: Read-write lock object.
///
/// # Return Value
///
/// On success, this function returns empty. On failure, it returns an error describing the reason
/// for the failure.
///
pub fn pthread_rwlock_unlock(rwlock: &mut pthread_rwlock_t) -> Result<(), Error> {
    let runtime_rwlock: ReadWriteLock = get_runtime_rwlock(rwlock);

    let (mutex_addr, readers_cond_addr, writers_cond_addr): (
        MutexAddress,
        ConditionAddress,
        ConditionAddress,
    ) = {
        let locked_runtime_rwlock: MutexGuard<'_, ReadWriteLockState> = runtime_rwlock.lock();
        let mutex_addr: MutexAddress =
            MutexAddress::from(locked_runtime_rwlock.state_mutex as usize);
        let readers_cond_addr: ConditionAddress =
            ConditionAddress::from(locked_runtime_rwlock.readers_cond as usize);
        let writers_cond_addr: ConditionAddress =
            ConditionAddress::from(locked_runtime_rwlock.writers_cond as usize);
        (mutex_addr, readers_cond_addr, writers_cond_addr)
    };

    __kcall_lock_mutex(mutex_addr, None)?;

    let (wake_readers, wake_writer): (bool, bool) = {
        let mut locked_runtime: MutexGuard<'_, ReadWriteLockState> = runtime_rwlock.lock();
        if locked_runtime.writer_active {
            locked_runtime.writer_active = false;
            if locked_runtime.writers_waiting > 0 {
                (false, true)
            } else {
                // No waiting writers; wake all readers.
                (true, false)
            }
        } else {
            // Must be a reader.
            if locked_runtime.readers == 0 {
                // Release the protection mutex, which this call took, or later operations on the
                // read-write lock would wait for it forever.
                drop(locked_runtime);
                let reason: &str = "unlock on unlocked read-write lock";
                ::syslog::warn!("pthread_rwlock_unlock(): {reason}");
                __kcall_unlock_mutex(mutex_addr)?;
                return Err(Error::new(ErrorCode::InvalidArgument, reason));
            }
            locked_runtime.readers -= 1;
            if locked_runtime.readers == 0 && locked_runtime.writers_waiting > 0 {
                (false, true)
            } else {
                (false, false)
            }
        }
    };

    // Wake appropriate waiters while still holding protection mutex so they observe state.
    if wake_writer {
        let _ = __kcall_signal_cond(writers_cond_addr, false);
    } else if wake_readers {
        let _ = __kcall_signal_cond(readers_cond_addr, true); // broadcast to all readers
    }

    __kcall_unlock_mutex(mutex_addr)
}

///
/// # Description
///
/// Gets the runtime structure for a read-write lock, registering the read-write lock with default
/// attributes if the table of read-write locks does not know it (see `RWLOCKS`).
///
/// # Parameters
///
/// - `rwlock`: Read-write lock object.
///
/// # Return Value
///
/// This function returns the runtime structure for the read-write lock.
///
fn get_runtime_rwlock(rwlock: &pthread_rwlock_t) -> ReadWriteLock {
    lock_masked(&RWLOCKS)
        .entry(rwlock as *const pthread_rwlock_t as usize)
        .or_insert_with(|| {
            Arc::new(Mutex::new(ReadWriteLockState::new(pthread_rwlockattr_t::default())))
        })
        .clone()
}
