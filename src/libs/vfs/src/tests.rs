// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Helpers shared by the unit tests of this crate.

use ::core::cell::Cell;
use ::fat32::Fat32Error;
use ::spin::Mutex;

/// Serializes the tests that change the state that the VFS shares between processes and mounts.
///
/// They mutate the process-global `CURRENT_PID`, the shared `PROCESSES` registry, or the global
/// mount table and the caches that it keeps, so they must not run concurrently with one another.
pub(crate) static FORK_TEST_GUARD: Mutex<()> = Mutex::new(());

::std::thread_local! {
    /// Number of times that the current thread took the lock of the VFS state.
    ///
    /// It is kept per thread, so that the tests that run concurrently on other threads do not
    /// change what a test counts.
    static STATE_LOCKS: Cell<usize> = const { Cell::new(0) };
}

/// Counts an acquisition of the lock of the VFS state by the current thread.
///
/// The VFS state takes its lock through `state::lock_state()`, which calls this function in tests.
pub(crate) fn count_state_lock() {
    STATE_LOCKS.with(|locks: &Cell<usize>| locks.set(locks.get() + 1));
}

/// Returns the number of times that the current thread took the lock of the VFS state.
pub(crate) fn state_locks() -> usize {
    STATE_LOCKS.with(Cell::get)
}

/// Initializes the global VFS state unless another test already has.
///
/// Tests run on parallel threads and share the global VFS state. Checking whether the VFS is
/// initialized before initializing it is not atomic, so another test could initialize it in
/// between, and the initialization would then fail. Initialization is therefore always attempted,
/// and finding the VFS already initialized is accepted.
pub(crate) fn init_vfs() {
    let result: Result<(), Fat32Error> = crate::state::init();
    assert!(matches!(result, Ok(()) | Err(Fat32Error::NotSupported)), "initialize VFS: {result:?}");
}

/// Returns the number of open files that are counted for a mount.
pub(crate) fn open_file_count(mount_path: &str) -> usize {
    crate::state::with_state(|state| Ok(state.open_file_count(mount_path)))
        .expect("read open file count")
}
