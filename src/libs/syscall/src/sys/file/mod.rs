// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Advisory file locks of `flock()`, which the VFS daemon keeps.

//==================================================================================================
// Modules
//==================================================================================================

pub mod message;

cfg_if::cfg_if! {
    if #[cfg(feature = "syscall")] {
        mod syscall;
        pub use self::syscall::flock;

        pub mod bindings;
    }
}
