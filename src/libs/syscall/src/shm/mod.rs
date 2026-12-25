// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! POSIX shared-memory objects, which the VFS daemon keeps.

//==================================================================================================
// Modules
//==================================================================================================

pub mod message;

cfg_if::cfg_if! {
    if #[cfg(feature = "syscall")] {
        mod syscall;
        pub use self::syscall::{
            map_request,
            shm_open,
            shm_unlink,
        };

        pub mod bindings;
    }
}
