// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Helpers shared by the unit tests of this crate.

use ::fat32::Fat32Error;
use ::spin::Mutex;

/// Serializes the tests that change the state that the VFS shares between processes and mounts.
///
/// They mutate the process-global `CURRENT_PID`, the shared `PROCESSES` registry, or the global
/// mount table and the caches that it keeps, so they must not run concurrently with one another.
pub(crate) static FORK_TEST_GUARD: Mutex<()> = Mutex::new(());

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
