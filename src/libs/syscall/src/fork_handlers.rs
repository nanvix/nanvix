// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Handlers that keep the process-wide locks of the library consistent across `fork()`.
//!
//! The child of `fork()` has a single thread, so a lock that another thread of the parent held when
//! the kernel duplicated the process would stay held in the child, with no thread left to release
//! it. Each process-wide lock of the library thus has three fork handlers, like the ones that
//! applications register with `pthread_atfork()`:
//!
//! - `prepare` takes the lock before the kernel duplicates the process, so that no other thread
//!   changes the state that the lock protects while the kernel copies it;
//! - `parent` releases the lock in the parent, whether the kernel duplicated the process or not;
//! - `child` releases the lock in the child, or reinitializes the state that it protects.
//!
//! `fork()` runs the `prepare` handlers in the reverse order of registration, and then the `parent`
//! or `child` handlers in the order of registration, as POSIX specifies for `pthread_atfork()`. The
//! handlers that `pthread_atfork()` registers count as registered after those of the library: their
//! `prepare` handlers run before `fork()` takes any lock of the library, and their `parent` and
//! `child` handlers once it released them all, so they may call any function of the library. These
//! handlers cannot be unregistered, so `pthread_atfork()` first pins the loaded libraries that
//! contain them, which `dlclose()` then never unloads.
//!
//! # Lock Order
//!
//! [`REGISTRY`] lists the fork handlers of the library in the order of registration, so `fork()`
//! takes the locks in the reverse order, which is the lock order of the library: a thread that
//! holds one of these locks only takes locks that come after it.
//!
//! 0. The timers that call a function and their helper thread (see `crate::time::timer_thread`),
//!    whose holders create the helper thread and timers. The child does not inherit them.
//! 1. The dynamic loader: its fork gate, which is not a lock (see `crate::fork_gate`), then the
//!    registry of libraries, then the libraries pinned in the global scope, then the global symbol
//!    table, then the search paths, then the error that `dlerror()` reports. `fork()` announces
//!    itself at the gate right before it takes the registry. `dlopen()` and `dlclose()`, which hold
//!    the registry across kernel calls, wait at the gate before they take the registry: as it comes
//!    first, they hold no lock that `fork()` takes then. The holders of the registry load and
//!    unload libraries, which takes the lock of each library, the lock of the unloadings in
//!    progress, the descriptor cache, the environment, the map of memory segments, the virtual
//!    address allocator, the request state and the heap. `fork()` does not take the lock of each
//!    library: only the holders of the registry change a library, and other threads only read it,
//!    so the child unlocks every library. Nor does it take the lock of the unloadings in progress,
//!    which only the holders of the registry take. The libraries pinned for their fork handlers
//!    come right after those pinned in the global scope. A holder of the registry may wait for the
//!    lock of a library, so the threads that lock a library without the registry block signals too.
//!    The holders of the error take no other lock.
//! 2. The registries of the threads library: those of the cleanup handlers, of the condition
//!    variables, of the mutexes, of the read-write locks, and of the thread-specific data. Their
//!    holders allocate memory. `fork()` does not take the lock of the state of each read-write
//!    lock, which its holders take without the registry: the child unlocks them, and a read-write
//!    lock that another thread of the parent was taking or releasing is undefined in the child, as
//!    POSIX allows for any lock that another thread holds.
//! 3. The descriptor cache. Its holders allocate memory.
//! 4. The environment of the C library: its table, then the array of `environ`, then the callback
//!    of `setenv()`. The holders of the table allocate memory.
//! 5. The registry of the handlers of `atexit()`. Its holders take no other lock.
//! 6. The requests of asynchronous I/O (see `crate::aio`). Its holders allocate memory, and start
//!    the worker thread, which takes the thread registry. The worker blocks the signals that it
//!    could catch for its whole life.
//! 7. The fork gate of the thread registry and of the `mmap()` family, which is not a lock either.
//!    `fork()` announces itself only once it holds the locks that come before the gate, so that no
//!    thread waits at the gate while it holds one of them.
//! 8. The thread registry. Its holders reserve, map and release the stacks of threads, which takes
//!    the virtual address allocator, and allocate memory.
//! 9. The map of memory segments. Its holders reserve address space, which takes the virtual
//!    address allocator, and allocate memory. Its `child` handler also finishes the operations that
//!    other threads of the parent were running on the ranges that they map or unmap with the map
//!    unlocked, which takes the virtual address allocator and the heap, whose `child` handlers run
//!    before it.
//! 10. The virtual address allocator. Its holders take no other lock.
//! 11. The request state. Its holders allocate memory.
//! 12. The heap. Its holders take no other lock.
//!
//! Before all of them, `fork()` takes the lock on the named semaphores of the process (see
//! `crate::semaphore`), which it holds until the filesystem daemon copied them to the child.
//!
//! A lock that comes after the gate is held across kernel calls, or is taken by threads that hold
//! such locks. The holders of the locks that `fork()` takes block the signals that they could catch
//! (see [`lock_masked()`]), because a handler may call `fork()`, which would wait forever for the
//! lock that the interrupted thread holds. The heap and the request state are the exception,
//! because they are taken too often to block signals around them: their locks record a stack
//! address of their holder instead (see `sys::sync::OwnerLock`), so that `fork()` fails with
//! `EAGAIN` in a handler that interrupted their holder, and the heap aborts the process if the
//! handler allocates.
//!
//! The lock that serializes the write-backs of the shared mappings of files comes between the
//! registries of the threads library and the descriptor cache in the lock order, as its holders
//! write to files, but `fork()` does not take it, so that it never waits for their I/O: the
//! `child` handler of the map of memory segments releases it (see `crate::sys::mman`).

//==================================================================================================
// Imports
//==================================================================================================

#[cfg(feature = "syscall")]
use crate::rpc::SignalMaskGuard;
#[cfg(feature = "syscall")]
use ::core::ops::{
    Deref,
    DerefMut,
};
use ::core::sync::atomic::{
    AtomicUsize,
    Ordering,
};
#[cfg(feature = "syscall")]
use ::spin::Lazy;
use ::spin::{
    Mutex,
    MutexGuard,
};
use ::sys::error::{
    Error,
    ErrorCode,
};

//==================================================================================================
// Constants
//==================================================================================================

/// Maximum number of sets of fork handlers that `pthread_atfork()` registers.
#[cfg(feature = "syscall")]
const ATFORK_MAX: usize = 64;

//==================================================================================================
// Traits
//==================================================================================================

/// Process-wide lock that `fork()` takes, which may be initialized lazily.
#[cfg(feature = "syscall")]
pub(crate) trait ForkLock<T> {
    /// Returns the lock, which is initialized first if needed.
    fn get(&self) -> &Mutex<T>;
}

//==================================================================================================
// Structures
//==================================================================================================

/// Fork handlers of a process-wide lock.
struct ForkHandlers {
    /// Takes the lock before the kernel duplicates the process.
    prepare: unsafe fn(),
    /// Releases the lock in the parent.
    parent: unsafe fn(),
    /// Releases the lock in the child, or reinitializes the state that it protects.
    child: unsafe fn(),
}

/// Fork handlers that `pthread_atfork()` registered, each stored as the address of the function, or
/// zero if there is none.
struct AtforkEntry {
    /// Address of the `prepare` handler.
    prepare: AtomicUsize,
    /// Address of the `parent` handler.
    parent: AtomicUsize,
    /// Address of the `child` handler.
    child: AtomicUsize,
}

/// Table of the fork handlers that `pthread_atfork()` registered, in the order of registration.
///
/// The table only grows. A thread fills the first free entry while it holds `lock`, and publishes
/// the entry by incrementing `length`, which it never decrements. `fork()` thus reads the published
/// entries without taking any lock, so it neither waits for a registration nor holds a lock while
/// the handlers run. As entries are never removed, the libraries that contain the handlers must stay
/// loaded (see [`register_atfork()`]).
struct AtforkTable<const N: usize> {
    /// Entries of the table.
    entries: [AtforkEntry; N],
    /// Number of published entries.
    length: AtomicUsize,
    /// Lock that serializes registrations.
    lock: Mutex<()>,
}

/// Fork handlers that `pthread_atfork()` registered before `fork()` ran their `prepare` handlers.
/// `fork()` runs the `parent` or `child` handlers of the same entries, even if more were registered
/// meanwhile.
#[cfg(feature = "syscall")]
pub(crate) struct AtforkHandlers {
    /// Number of entries whose `prepare` handlers ran.
    length: usize,
}

/// Guard of a process-wide lock that `fork()` takes, which keeps the signals that the calling thread
/// could catch blocked until the lock is released.
#[cfg(feature = "syscall")]
pub(crate) struct MaskedGuard<'a, T> {
    /// Guard of the lock. It is declared first so that it is dropped first: the lock is released
    /// before the signal mask is restored.
    guard: MutexGuard<'a, T>,
    /// Guard of the signal mask of the calling thread, or `None` if the signals could not be
    /// blocked.
    _signal_mask: Option<SignalMaskGuard>,
}

//==================================================================================================
// Global Variables
//==================================================================================================

/// Fork handlers of the process-wide locks of the library, in the order of registration, which is
/// the reverse of the lock order (see the documentation of this module).
#[cfg(feature = "syscall")]
static REGISTRY: &[ForkHandlers] = &[
    ForkHandlers::releasing_alike(
        ::sysalloc::lock_heap_for_fork,
        ::sysalloc::unlock_heap_after_fork,
    ),
    ForkHandlers::releasing_alike(
        ::sys::ipc::lock_request_states_for_fork,
        ::sys::ipc::unlock_request_states_after_fork,
    ),
    ForkHandlers::releasing_alike(
        ::sysalloc::vaddr::lock_for_fork,
        ::sysalloc::vaddr::unlock_after_fork,
    ),
    ForkHandlers {
        prepare: crate::sys::mman::lock_segments_for_fork,
        parent: crate::sys::mman::unlock_segments_after_fork,
        child: crate::sys::mman::unlock_segments_in_child,
    },
    ForkHandlers::releasing_alike(
        crate::pthread::lock_threads_for_fork,
        crate::pthread::unlock_threads_after_fork,
    ),
    ForkHandlers {
        prepare: crate::fork_gate::announce,
        parent: crate::fork_gate::withdraw,
        child: crate::fork_gate::reset,
    },
    ForkHandlers {
        prepare: crate::aio::lock_for_fork,
        parent: crate::aio::unlock_in_parent,
        child: crate::aio::unlock_in_child,
    },
    ForkHandlers::releasing_alike(
        ::libc_stdlib::lock_atexit_for_fork,
        ::libc_stdlib::unlock_atexit_after_fork,
    ),
    ForkHandlers::releasing_alike(
        ::libc_stdlib::env_table::lock_for_fork,
        ::libc_stdlib::env_table::unlock_after_fork,
    ),
    ForkHandlers::releasing_alike(crate::fdtable::lock_for_fork, crate::fdtable::unlock_after_fork),
    ForkHandlers {
        prepare: crate::pthread::lock_registries_for_fork,
        parent: crate::pthread::unlock_registries_in_parent,
        child: crate::pthread::unlock_registries_in_child,
    },
    #[cfg(feature = "dlfcn")]
    ForkHandlers {
        prepare: crate::dlfcn::lock_for_fork,
        parent: crate::dlfcn::unlock_in_parent,
        child: crate::dlfcn::unlock_in_child,
    },
    ForkHandlers {
        prepare: crate::time::timer_thread::lock_for_fork,
        parent: crate::time::timer_thread::unlock_after_fork,
        child: crate::time::timer_thread::reset_in_child,
    },
];

/// Fork handlers that `pthread_atfork()` registered.
#[cfg(feature = "syscall")]
static ATFORK: AtforkTable<ATFORK_MAX> = AtforkTable::new();

//==================================================================================================
// Implementations
//==================================================================================================

impl ForkHandlers {
    /// Creates the fork handlers of a lock that the parent and the child release alike.
    const fn releasing_alike(prepare: unsafe fn(), release: unsafe fn()) -> Self {
        Self {
            prepare,
            parent: release,
            child: release,
        }
    }
}

impl AtforkEntry {
    /// Creates an empty entry.
    const fn new() -> Self {
        Self {
            prepare: AtomicUsize::new(0),
            parent: AtomicUsize::new(0),
            child: AtomicUsize::new(0),
        }
    }
}

impl<const N: usize> AtforkTable<N> {
    /// Creates an empty table.
    const fn new() -> Self {
        Self {
            entries: [const { AtforkEntry::new() }; N],
            length: AtomicUsize::new(0),
            lock: Mutex::new(()),
        }
    }

    ///
    /// # Description
    ///
    /// Registers fork handlers in the first free entry of the table.
    ///
    /// # Parameters
    ///
    /// - `prepare`: Handler to run before the process is duplicated, if any.
    /// - `parent`: Handler to run in the parent, if any.
    /// - `child`: Handler to run in the child, if any.
    ///
    /// # Returns
    ///
    /// On success, empty is returned. On failure, an error is returned instead.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::OutOfMemory`]: The table is full.
    ///
    fn register(
        &self,
        prepare: Option<extern "C" fn()>,
        parent: Option<extern "C" fn()>,
        child: Option<extern "C" fn()>,
    ) -> Result<(), Error> {
        let _guard: MutexGuard<'_, ()> = self.lock.lock();
        let length: usize = self.length.load(Ordering::Relaxed);
        let Some(entry) = self.entries.get(length) else {
            return Err(Error::new(ErrorCode::OutOfMemory, "too many fork handlers"));
        };
        entry.prepare.store(address_of(prepare), Ordering::Relaxed);
        entry.parent.store(address_of(parent), Ordering::Relaxed);
        entry.child.store(address_of(child), Ordering::Relaxed);
        self.length.store(length + 1, Ordering::Release);
        Ok(())
    }

    /// Runs the `prepare` handlers of the published entries in the reverse order of registration,
    /// and returns the number of these entries.
    fn prepare(&self) -> usize {
        let length: usize = self.length.load(Ordering::Acquire);
        for entry in self.entries.iter().take(length).rev() {
            call(entry.prepare.load(Ordering::Relaxed));
        }
        length
    }

    /// Runs the `parent` handlers of the first `length` entries in the order of registration.
    fn parent(&self, length: usize) {
        for entry in self.entries.iter().take(length) {
            call(entry.parent.load(Ordering::Relaxed));
        }
    }

    /// Runs the `child` handlers of the first `length` entries in the order of registration. The
    /// child has a single thread, so it first releases the lock of registrations, which another
    /// thread of the parent may have held.
    fn child(&self, length: usize) {
        // SAFETY: the thread that held the lock, if any, does not exist in the child, and the entry
        // that it was filling is not published.
        unsafe {
            self.lock.force_unlock();
        }
        for entry in self.entries.iter().take(length) {
            call(entry.child.load(Ordering::Relaxed));
        }
    }
}

#[cfg(feature = "syscall")]
impl AtforkHandlers {
    /// Runs the `prepare` handlers that `pthread_atfork()` registered, in the reverse order of
    /// registration.
    pub(crate) fn prepare() -> Self {
        Self {
            length: ATFORK.prepare(),
        }
    }

    /// Runs the `parent` handlers of the same entries, in the order of registration.
    pub(crate) fn parent(self) {
        ATFORK.parent(self.length);
    }

    /// Runs the `child` handlers of the same entries, in the order of registration.
    pub(crate) fn child(self) {
        ATFORK.child(self.length);
    }
}

//==================================================================================================
// Trait Implementations
//==================================================================================================

#[cfg(feature = "syscall")]
impl<T> Deref for MaskedGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.guard
    }
}

#[cfg(feature = "syscall")]
impl<T> DerefMut for MaskedGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.guard
    }
}

#[cfg(feature = "syscall")]
impl<T> ForkLock<T> for Mutex<T> {
    fn get(&self) -> &Mutex<T> {
        self
    }
}

#[cfg(feature = "syscall")]
impl<T> ForkLock<T> for Lazy<Mutex<T>> {
    fn get(&self) -> &Mutex<T> {
        Lazy::force(self)
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Locks a process-wide lock that `fork()` takes. The signals that the calling thread could catch
/// are blocked from before the lock is taken until after it is released, because a handler may call
/// `fork()`, which would wait forever for the lock that the interrupted thread holds. For the same
/// reason, a lock that is initialized lazily is initialized only once the signals are blocked.
///
/// # Parameters
///
/// - `lock`: Lock to take.
///
/// # Returns
///
/// A guard of the lock, which releases it and then restores the signal mask once it is dropped.
///
#[cfg(feature = "syscall")]
pub(crate) fn lock_masked<T>(lock: &impl ForkLock<T>) -> MaskedGuard<'_, T> {
    let signal_mask: Option<SignalMaskGuard> = match SignalMaskGuard::block_all() {
        Ok(signal_mask) => Some(signal_mask),
        Err(_error) => {
            ::syslog::warn!("lock_masked(): failed to block signals ({_error:?})");
            None
        },
    };
    MaskedGuard {
        guard: lock.get().lock(),
        _signal_mask: signal_mask,
    }
}

///
/// # Description
///
/// Takes a lock on behalf of a `prepare` fork handler, until [`unlock_after_fork()`] releases it.
///
/// # Parameters
///
/// - `mutex`: Lock to take.
///
#[cfg(feature = "syscall")]
pub(crate) fn lock_for_fork<T>(mutex: &Mutex<T>) {
    ::core::mem::forget(mutex.lock());
}

///
/// # Description
///
/// Releases a lock that [`lock_for_fork()`] took, on behalf of a `parent` or `child` fork handler.
///
/// # Parameters
///
/// - `mutex`: Lock to release.
///
/// # Safety
///
/// [`lock_for_fork()`] must have taken `mutex` in the calling process, or in the parent of the
/// calling process, which then has a single thread.
///
#[cfg(feature = "syscall")]
pub(crate) unsafe fn unlock_after_fork<T>(mutex: &Mutex<T>) {
    // SAFETY: `lock_for_fork()` forgot the unique guard that locked this process's copy. After fork,
    // the parent and child each unlock their own private copy exactly once.
    unsafe {
        mutex.force_unlock();
    }
}

/// Returns the address of a handler, or zero if there is none.
fn address_of(handler: Option<extern "C" fn()>) -> usize {
    handler.map_or(0, |handler| handler as usize)
}

/// Calls the handler at an address that [`address_of()`] returned, if there is one.
fn call(address: usize) {
    if address != 0 {
        // SAFETY: a non-zero address was converted from an `extern "C" fn()` by `address_of()`.
        let handler: extern "C" fn() =
            unsafe { ::core::mem::transmute::<usize, extern "C" fn()>(address) };
        handler();
    }
}

/// Runs the `prepare` handlers of `handlers`, in the reverse order.
///
/// # Safety
///
/// The calling thread must hold none of the locks of `handlers`, and signal delivery must be
/// blocked.
unsafe fn run_prepare(handlers: &[ForkHandlers]) {
    for entry in handlers.iter().rev() {
        // SAFETY: the caller guarantees the preconditions of the handler.
        unsafe { (entry.prepare)() };
    }
}

/// Runs the `parent` handlers of `handlers`, in order.
///
/// # Safety
///
/// [`run_prepare()`] must have run the `prepare` handlers of `handlers` in the calling process.
unsafe fn run_parent(handlers: &[ForkHandlers]) {
    for entry in handlers {
        // SAFETY: the caller guarantees that the `prepare` handler ran.
        unsafe { (entry.parent)() };
    }
}

/// Runs the `child` handlers of `handlers`, in order.
///
/// # Safety
///
/// [`run_prepare()`] must have run the `prepare` handlers of `handlers` in the parent of the calling
/// process, which has a single thread.
unsafe fn run_child(handlers: &[ForkHandlers]) {
    for entry in handlers {
        // SAFETY: the caller guarantees that the `prepare` handler ran in the parent.
        unsafe { (entry.child)() };
    }
}

///
/// # Description
///
/// Takes the process-wide locks of the library, in the lock order, before the calling process is
/// duplicated.
///
/// # Safety
///
/// The calling thread must hold none of these locks, signal delivery must be blocked, and the
/// thread must not use the library until [`parent()`] or [`child()`] releases the locks.
///
#[cfg(feature = "syscall")]
pub(crate) unsafe fn prepare() {
    // SAFETY: the caller guarantees the preconditions.
    unsafe { run_prepare(REGISTRY) };
}

///
/// # Description
///
/// Releases the locks that [`prepare()`] took, in the parent.
///
/// # Safety
///
/// [`prepare()`] must have taken the locks in the calling process.
///
#[cfg(feature = "syscall")]
pub(crate) unsafe fn parent() {
    // SAFETY: the caller guarantees that `prepare()` took the locks.
    unsafe { run_parent(REGISTRY) };
}

///
/// # Description
///
/// Releases in the child the locks that [`prepare()`] took in the parent, or reinitializes the state
/// that they protect.
///
/// # Safety
///
/// The calling process must be a child, which has a single thread, of a process whose thread that
/// called `fork()` took the locks with [`prepare()`].
///
#[cfg(feature = "syscall")]
pub(crate) unsafe fn child() {
    // SAFETY: the caller guarantees that `prepare()` took the locks in the parent.
    unsafe { run_child(REGISTRY) };
}

///
/// # Description
///
/// Registers fork handlers on behalf of `pthread_atfork()`. The handlers cannot be unregistered, so
/// `fork()` calls them for the lifetime of the process: the loaded libraries that contain them are
/// first pinned, so that `dlclose()` never unloads them. If the table is full, they stay pinned.
///
/// # Parameters
///
/// - `prepare`: Handler to run before the process is duplicated, if any.
/// - `parent`: Handler to run in the parent, if any.
/// - `child`: Handler to run in the child, if any.
///
/// # Returns
///
/// On success, empty is returned. On failure, an error is returned instead.
///
/// # Errors
///
/// - [`ErrorCode::OutOfMemory`]: Too many fork handlers are registered, or there is not enough
///   memory to pin a library that contains one.
///
#[cfg(feature = "syscall")]
pub(crate) fn register_atfork(
    prepare: Option<extern "C" fn()>,
    parent: Option<extern "C" fn()>,
    child: Option<extern "C" fn()>,
) -> Result<(), Error> {
    #[cfg(feature = "dlfcn")]
    crate::dlfcn::pin_libraries_containing(&[
        address_of(prepare),
        address_of(parent),
        address_of(child),
    ])?;
    ATFORK.register(prepare, parent, child).map_err(|error| {
        ::syslog::warn!("register_atfork(): {error:?} (max={ATFORK_MAX})");
        error
    })
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(test)]
mod tests;
