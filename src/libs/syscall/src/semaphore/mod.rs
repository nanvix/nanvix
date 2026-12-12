// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Named semaphores, which the VFS daemon keeps.

//==================================================================================================
// Modules
//==================================================================================================

pub mod message;

cfg_if::cfg_if! {
    if #[cfg(feature = "syscall")] {
        mod syscall;
        pub(crate) use self::syscall::HandlesGuard;
        pub use self::syscall::{
            is_named,
            sem_close,
            sem_getvalue,
            sem_open,
            sem_post,
            sem_trywait,
            sem_unlink,
            sem_wait,
        };

        pub mod bindings;
    }
}
