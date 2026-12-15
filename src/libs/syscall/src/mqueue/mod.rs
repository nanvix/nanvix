// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! POSIX message queues, which the VFS daemon keeps.

//==================================================================================================
// Modules
//==================================================================================================

pub mod message;

cfg_if::cfg_if! {
    if #[cfg(feature = "syscall")] {
        mod syscall;
        pub use self::syscall::{
            mq_attributes,
            mq_close,
            mq_open,
            mq_receive,
            mq_receive_raw,
            mq_send,
            mq_send_raw,
            mq_unlink,
        };

        pub mod bindings;
    }
}
