// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Messages between the C library and the VFS daemon for the resource limits that the daemon keeps.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    SystemCallMessage,
    SystemCallMessageKind,
};
use ::core::mem;
use ::sys::{
    ipc::{
        Message,
        MessageReceiver,
        MessageSender,
        MessageType,
    },
    pm::{
        ProcessIdentifier,
        ThreadIdentifier,
    },
};
use ::sysapi::{
    ffi::c_int,
    sys_resource::rlimit,
};

//==================================================================================================
// ResourceLimitMessage
//==================================================================================================

/// Payload of a `ResourceLimitRequest`, which gets the limits of the caller on a resource after it
/// sets them if it carries new ones, and of its `ResourceLimitResponse`, which carries the limits.
#[derive(Debug)]
#[repr(C, packed)]
pub struct ResourceLimitMessage {
    /// Resource.
    resource: c_int,
    /// Whether the message carries limits (non-zero).
    has_limits: u32,
    /// Limits, if `has_limits` is non-zero.
    limits: rlimit,
    /// Padding.
    _padding: [u8; Self::PADDING_SIZE],
}
::static_assert::assert_eq_size!(ResourceLimitMessage, SystemCallMessage::PAYLOAD_SIZE);

impl ResourceLimitMessage {
    /// Size of padding.
    const PADDING_SIZE: usize = SystemCallMessage::PAYLOAD_SIZE
        - mem::size_of::<c_int>()
        - mem::size_of::<u32>()
        - mem::size_of::<rlimit>();

    /// Creates a message on `resource` that carries `limits`, if given.
    pub fn new(resource: c_int, limits: Option<rlimit>) -> Self {
        Self {
            resource,
            has_limits: u32::from(limits.is_some()),
            limits: limits.unwrap_or(rlimit {
                rlim_cur: 0,
                rlim_max: 0,
            }),
            _padding: [0; Self::PADDING_SIZE],
        }
    }

    /// Deserializes a message.
    pub fn from_bytes(bytes: [u8; SystemCallMessage::PAYLOAD_SIZE]) -> Self {
        unsafe { mem::transmute(bytes) }
    }

    fn into_bytes(self) -> [u8; SystemCallMessage::PAYLOAD_SIZE] {
        unsafe { mem::transmute(self) }
    }

    /// Returns the resource.
    pub fn resource(&self) -> c_int {
        self.resource
    }

    /// Returns the limits that the message carries, if any.
    pub fn limits(&self) -> Option<rlimit> {
        (self.has_limits != 0).then_some(self.limits)
    }

    /// Builds the request of thread `tid` to the VFS daemon.
    pub fn request(self, tid: ThreadIdentifier) -> Message {
        let message: SystemCallMessage =
            SystemCallMessage::new(SystemCallMessageKind::ResourceLimitRequest, self.into_bytes());
        Message::new(
            MessageSender::new(ProcessIdentifier::from(i32::from(tid)), tid),
            MessageReceiver::new(crate::VFS_DESTINATION, ThreadIdentifier::NONE),
            crate::VFS_MESSAGE_TYPE,
            None,
            message.into_bytes(),
        )
    }

    /// Builds the response of the VFS daemon to thread `tid`.
    pub fn response(self, tid: ThreadIdentifier) -> Message {
        let message: SystemCallMessage =
            SystemCallMessage::new(SystemCallMessageKind::ResourceLimitResponse, self.into_bytes());
        Message::new(
            MessageSender::new(ProcessIdentifier::VFSD, ThreadIdentifier::NONE),
            MessageReceiver::new(ProcessIdentifier::from(i32::from(tid)), tid),
            MessageType::Ipc,
            None,
            message.into_bytes(),
        )
    }
}
