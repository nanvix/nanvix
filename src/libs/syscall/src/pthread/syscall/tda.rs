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
use ::sys::error::{
    Error,
    ErrorCode,
};
use ::sysapi::{
    ffi::c_void,
    limits::{
        PTHREAD_DESTRUCTOR_ITERATIONS,
        PTHREAD_KEYS_MAX,
    },
    sys_types::{
        pthread_key_t,
        pthread_t,
    },
};

//==================================================================================================
// Globals
//==================================================================================================

/// Table of thread-specific data. `fork()` takes the lock, so its holders block the signals that
/// they could catch (see [`lock_masked()`]).
pub(super) static THREAD_DATA: Lazy<Mutex<[Option<ThreadData>; PTHREAD_KEYS_MAX]>> =
    Lazy::new(|| Mutex::new([const { None }; PTHREAD_KEYS_MAX]));

//==================================================================================================
// Pointer
//==================================================================================================

#[derive(Debug, Clone)]
pub struct Pointer {
    addr: usize,
}

impl Pointer {
    pub fn null() -> Pointer {
        Pointer { addr: 0 }
    }

    /// Tells whether this pointer is null.
    pub fn is_null(&self) -> bool {
        self.addr == 0
    }
}

impl<T> From<*const T> for Pointer {
    fn from(ptr: *const T) -> Pointer {
        Pointer { addr: ptr as usize }
    }
}

impl<T> From<Pointer> for *const T {
    fn from(ptr: Pointer) -> *const T {
        ptr.addr as *const T
    }
}

impl<T> From<*mut T> for Pointer {
    fn from(ptr: *mut T) -> Pointer {
        Pointer { addr: ptr as usize }
    }
}

impl<T> From<Pointer> for *mut T {
    fn from(ptr: Pointer) -> *mut T {
        ptr.addr as *mut T
    }
}

//==================================================================================================
// Thread Data
//==================================================================================================

#[derive(Default, Debug, Clone)]
pub struct ThreadData {
    /// Destructor of the values of the key, if any, which runs when a thread exits (see
    /// `run_destructors()`).
    destructor: Option<extern "C" fn(*mut c_void)>,
    /// Values of the key, indexed by the identifier of the thread that set them, which `fork()`
    /// preserves (see `calling_thread()`).
    value: BTreeMap<pthread_t, Pointer>,
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Creates a thread-specific data key.
///
/// # Parameters
///
/// - `destructor`: Function that destroys the values of the key when threads exit, if any.
///
/// # Returns
///
/// If successful, the newly created key is returned. Otherwise, `None` is returned instead.
///
pub fn pthread_key_create(destructor: Option<extern "C" fn(*mut c_void)>) -> Option<pthread_key_t> {
    lock_masked(&THREAD_DATA)
        .iter_mut()
        .enumerate()
        .find_map(|(i, key)| {
            if key.is_none() {
                *key = Some(ThreadData {
                    destructor,
                    value: BTreeMap::new(),
                });
                Some(i as pthread_key_t)
            } else {
                None
            }
        })
}

///
/// # Description
///
/// Deletes a thread-specific data key. The values of the key are dropped, and its destructor is
/// not called.
///
/// # Parameters
///
/// - `key`: Key
///
/// # Returns
///
/// If successful, `Ok(())` is returned. Otherwise, an error is returned instead.
///
pub fn pthread_key_delete(key: pthread_key_t) -> Result<(), Error> {
    match lock_masked(&THREAD_DATA).get_mut(key as usize) {
        Some(tda) => {
            if let Some(tda) = tda {
                for (tid, ptr) in tda.value.iter() {
                    // Warn if we are leaking data.
                    ::syslog::debug!(
                        "pthread_key_delete(): leaking thread data (tid={:?}, ptr={:#x?})",
                        tid,
                        ptr
                    );
                }
                tda.value.clear();
            }
            *tda = None;
            Ok(())
        },
        None => {
            let reason: &str = "key not found";
            ::syslog::warn!("pthread_key_delete(): {:?}", reason);
            Err(Error::new(ErrorCode::NoSuchEntry, reason))
        },
    }
}

///
/// # Description
///
/// Gets the value associated with a thread-specific data key.
///
/// # Parameters
///
///  - `key`: Key
///
/// # Returns
///
/// If successful, the value associated with the key is returned. Otherwise, an error is returned
/// instead.
///
pub fn pthread_getspecific(key: pthread_key_t) -> Result<Pointer, Error> {
    // Lookup thread identifier before locking up the table of thread data keys.
    let tid: pthread_t = calling_thread("pthread_getspecific")?;

    // Lookup thread-specific data.
    match lock_masked(&THREAD_DATA).get(key as usize) {
        // Key found and it has data associated to it.
        Some(Some(tda)) => match tda.value.get(&tid) {
            // The calling thread associated data to the key.
            Some(ptr) => Ok(ptr.clone()),
            // The calling thread did not associate data to the key.
            None => Ok(Pointer::null()),
        },
        // Key not found.
        Some(None) | None => {
            let reason: &str = "key not found";
            ::syslog::warn!("pthread_getspecific(): {:?}", reason);
            Err(Error::new(ErrorCode::NoSuchEntry, reason))
        },
    }
}

///
/// # Description
///
/// Sets the value associated with a thread-specific data key.
///
/// # Parameters
///
/// - `key`: Key
/// - `value`: Value
///
/// # Returns
///
/// If successful, `Ok(())` is returned. Otherwise, an error is returned instead.
///
pub fn pthread_setspecific(key: pthread_key_t, value: Pointer) -> Result<(), Error> {
    // Lookup thread identifier before locking up the table of thread data keys.
    let tid: pthread_t = calling_thread("pthread_setspecific")?;

    // Lookup thread-specific data.
    match lock_masked(&THREAD_DATA).get_mut(key as usize) {
        // Key found.
        Some(Some(tda)) => {
            tda.value.insert(tid, value);
            Ok(())
        },
        // Key not found.
        Some(None) | None => {
            let reason: &str = "key not found";
            ::syslog::warn!("pthread_setspecific(): {:?}", reason);
            Err(Error::new(ErrorCode::NoSuchEntry, reason))
        },
    }
}

///
/// # Description
///
/// Runs the destructors of the thread-specific data of the calling thread, which exits, and drops
/// the data that remains. `pthread_exit()` and a return from the start routine of a thread call
/// this function, once the cleanup handlers of the thread ran or were discarded. Each pass goes
/// through the keys: when a key has a destructor and a value other than null for the thread, the
/// value is set to null and the destructor is called with it. Passes repeat while they call
/// destructors, at most [`PTHREAD_DESTRUCTOR_ITERATIONS`] times. Destructors run without the lock
/// of the table held, so they may use thread-specific data.
///
pub(super) fn run_destructors() {
    let Ok(thread): Result<pthread_t, Error> = calling_thread("run_destructors") else {
        return;
    };

    for _ in 0..PTHREAD_DESTRUCTOR_ITERATIONS {
        let mut called: bool = false;
        let mut next: usize = 0;
        while let Some((key, destructor, value)) = take_value(thread, next) {
            destructor(value.into());
            called = true;
            next = key + 1;
        }
        if !called {
            break;
        }
    }

    // Drop the values that remain: those of keys without destructors, and those that destructors
    // set in the last pass.
    for tda in lock_masked(&THREAD_DATA).iter_mut().flatten() {
        tda.value.remove(&thread);
    }
}

///
/// # Description
///
/// Takes the next value of a thread to destroy, that of the first key, from a given one on, that
/// has a destructor and a value other than null for the thread. The value is set to null.
///
/// # Parameters
///
/// - `thread`: Identifier of the thread.
/// - `first`: Index of the first key to check.
///
/// # Returns
///
/// The index of the key, its destructor, and the value, or `None` if no key from `first` on has a
/// value to destroy.
///
fn take_value(
    thread: pthread_t,
    first: usize,
) -> Option<(usize, extern "C" fn(*mut c_void), Pointer)> {
    lock_masked(&THREAD_DATA)
        .iter_mut()
        .enumerate()
        .skip(first)
        .find_map(|(key, tda)| {
            let tda: &mut ThreadData = tda.as_mut()?;
            let destructor: extern "C" fn(*mut c_void) = tda.destructor?;
            let value: Pointer = tda.value.remove(&thread).filter(|value| !value.is_null())?;
            Some((key, destructor, value))
        })
}

///
/// # Description
///
/// Drops the thread-specific data of every thread but one, without invoking destructors. The child
/// of `fork()` keeps the data of its only thread, so that the data of the other threads of its
/// parent, which do not exist in the child, does not stay behind.
///
/// # Parameters
///
/// - `thread`: Identifier of the thread whose thread-specific data is kept.
///
pub(super) fn retain_thread(thread: pthread_t) {
    // Only the fork handler of the child calls this function, once it released the lock of the
    // table, with signals blocked, while no other thread runs.
    for tda in THREAD_DATA.lock().iter_mut().flatten() {
        tda.value.retain(|owner, _| *owner == thread);
    }
}

///
/// # Description
///
/// Looks up the identifier of the calling thread, which indexes thread-specific data. It is the
/// identifier that `pthread_self()` returns, rather than the identifier of the thread in the kernel:
/// a thread caches the former in its thread data area the first time that it looks it up, which it
/// does before it sets thread-specific data, and the thread of a child of `fork()` inherits that
/// cache. The child's thread thus keeps the data of the thread that forked, although the kernel
/// identifies it differently.
///
/// # Parameters
///
/// - `operation`: Name of the calling operation, for diagnostics.
///
/// # Returns
///
/// On success, the identifier of the calling thread is returned. On failure, an error is returned
/// instead.
///
fn calling_thread(operation: &str) -> Result<pthread_t, Error> {
    super::try_pthread_self().inspect_err(|error| {
        ::syslog::warn!("{operation}(): failed to get thread identifier ({error:?})");
    })
}
