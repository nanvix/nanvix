// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Configuration
//==================================================================================================

#![allow(non_camel_case_types)]

//==================================================================================================
// Imports
//==================================================================================================

use crate::ffi::{
    c_int,
    c_long,
};

//==================================================================================================
// Types
//==================================================================================================

/// Message queue descriptor.
pub type mqd_t = c_int;

//==================================================================================================
// Constants
//==================================================================================================

/// Maximum number of messages of a queue that `mq_open()` creates without attributes.
pub const MQ_MAXMSG_DEFAULT: usize = 10;

/// Maximum size of the messages of a queue that `mq_open()` creates without attributes, in bytes.
pub const MQ_MSGSIZE_DEFAULT: usize = 8192;

/// Largest maximum number of messages of a queue.
pub const MQ_MAXMSG_MAX: usize = 256;

/// Largest maximum size of the messages of a queue, in bytes.
pub const MQ_MSGSIZE_MAX: usize = 64 * 1024;

//==================================================================================================
// Structures
//==================================================================================================

/// Attributes of a message queue.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct mq_attr {
    /// Flags of the open message queue description: `O_NONBLOCK` or zero.
    pub mq_flags: c_long,
    /// Maximum number of messages in the queue.
    pub mq_maxmsg: c_long,
    /// Maximum size of a message, in bytes.
    pub mq_msgsize: c_long,
    /// Number of messages in the queue.
    pub mq_curmsgs: c_long,
}
