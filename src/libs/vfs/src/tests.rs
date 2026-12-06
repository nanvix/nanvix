// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Helpers shared by the unit tests of this crate.

use ::fat32::Fat32Error;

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
