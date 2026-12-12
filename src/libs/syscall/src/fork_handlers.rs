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
//! 1. The fork gate, which is not a lock (see `crate::fork_gate`). `fork()` announces itself only
//!    once it holds the locks that come before the gate, so that no thread waits at the gate while
//!    it holds one of them.
//! 2. The thread registry. Its holders release the stacks of threads, which takes the virtual
//!    address allocator, and allocate memory.
//! 3. The map of memory segments. Its holders reserve address space, which takes the virtual
//!    address allocator, and allocate memory.
//! 4. The virtual address allocator. Its holders take no other lock.
//! 5. The request state. Its holders allocate memory.
//! 6. The heap. Its holders take no other lock.
//!
//! A lock that comes after the gate is held across kernel calls, or is taken by threads that hold
//! such locks. The holders of the locks that `fork()` takes block the signals that they could catch,
//! because a handler may call `fork()`, which would wait forever for the lock that the interrupted
//! thread holds. The heap and the request state are the exception, because they are taken too
//! often to block signals around them.

//==================================================================================================
// Imports
//==================================================================================================

use ::core::sync::atomic::{
    AtomicUsize,
    Ordering,
};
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
    ForkHandlers::releasing_alike(
        crate::sys::mman::lock_segments_for_fork,
        crate::sys::mman::unlock_segments_after_fork,
    ),
    ForkHandlers::releasing_alike(
        crate::pthread::lock_threads_for_fork,
        crate::pthread::unlock_threads_after_fork,
    ),
    ForkHandlers {
        prepare: crate::fork_gate::announce,
        parent: crate::fork_gate::withdraw,
        child: crate::fork_gate::reset,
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
// Standalone Functions
//==================================================================================================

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
