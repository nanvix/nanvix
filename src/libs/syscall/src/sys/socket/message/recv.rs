// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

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
        SG_BULK_MAX_BYTES,
    },
    pm::{
        ProcessIdentifier,
        ThreadIdentifier,
    },
};
use ::sysapi::sys_types::c_size_t;

//==================================================================================================
// ReceiveSocketRequest
//==================================================================================================

#[derive(Debug)]
#[repr(C, packed)]
pub struct ReceiveSocketRequest {
    pub sockfd: i32,
    pub count: u32,
    pub flags: i32,
    /// Whether the receive continues one with `MSG_WAITALL` that already got some bytes.
    continues: u8,
    _padding: [u8; Self::PADDING_SIZE],
}
::static_assert::assert_eq_size!(ReceiveSocketRequest, SystemCallMessage::PAYLOAD_SIZE);

impl ReceiveSocketRequest {
    pub const PADDING_SIZE: usize = SystemCallMessage::PAYLOAD_SIZE
        - mem::size_of::<i32>()
        - mem::size_of::<u32>()
        - mem::size_of::<i32>()
        - mem::size_of::<u8>();

    pub fn new(sockfd: i32, count: u32, flags: i32, continues: bool) -> Self {
        Self {
            sockfd,
            count,
            flags,
            continues: u8::from(continues),
            _padding: [0; Self::PADDING_SIZE],
        }
    }

    /// Returns whether the receive continues one with `MSG_WAITALL`: it stops at the urgent mark.
    pub fn continues(&self) -> bool {
        self.continues != 0
    }

    pub fn from_bytes(bytes: [u8; SystemCallMessage::PAYLOAD_SIZE]) -> Self {
        unsafe { mem::transmute(bytes) }
    }

    pub fn into_bytes(self) -> [u8; SystemCallMessage::PAYLOAD_SIZE] {
        unsafe { mem::transmute(self) }
    }

    pub fn build(
        tid: ThreadIdentifier,
        sockfd: i32,
        count: u32,
        flags: i32,
        continues: bool,
    ) -> Message {
        let message: ReceiveSocketRequest =
            ReceiveSocketRequest::new(sockfd, count, flags, continues);
        let message: SystemCallMessage = SystemCallMessage::new(
            SystemCallMessageKind::ReceiveSocketRequest,
            message.into_bytes(),
        );
        let message: Message = Message::new(
            MessageSender::new(ProcessIdentifier::from(i32::from(tid)), tid),
            MessageReceiver::new(crate::NETWORK_DESTINATION, ThreadIdentifier::NONE),
            MessageType::Ikc,
            None,
            message.into_bytes(),
        );
        message
    }
}

//==================================================================================================
// ReceiveSocketResponse
//==================================================================================================

#[derive(Debug)]
#[repr(C, packed)]
pub struct ReceiveSocketResponse {
    pub count: c_size_t,
    /// Whether the caller may wait for more bytes and receive them (see [`Self::more`]).
    more: u8,
    _padding: [u8; Self::PADDING_SIZE],
}
::static_assert::assert_eq_size!(ReceiveSocketResponse, SystemCallMessage::PAYLOAD_SIZE);

impl ReceiveSocketResponse {
    /// Maximum number of payload bytes a single `recv()` transfer may carry. The data travels
    /// out-of-band via a scatter/gather pull, so it is bounded by the maximum scatter/gather
    /// transfer size rather than by a single page or by the IPC message payload.
    pub const MAX_DATA_SIZE: usize = SG_BULK_MAX_BYTES;

    pub const PADDING_SIZE: usize =
        SystemCallMessage::PAYLOAD_SIZE - mem::size_of::<c_size_t>() - mem::size_of::<u8>();

    pub fn new(count: c_size_t, more: bool) -> Self {
        Self {
            count,
            more: u8::from(more),
            _padding: [0; Self::PADDING_SIZE],
        }
    }

    /// Returns whether the receive, which did not wait, got bytes with `MSG_WAITALL` on a stream
    /// that neither ended nor reached the urgent mark or data that came with ancillary data: a
    /// receive that waits with a larger buffer would go on, so a caller whose buffer is not full
    /// yet waits until the socket is readable, and receives more with a receive that continues it.
    pub fn more(&self) -> bool {
        self.more != 0
    }

    pub fn from_bytes(bytes: [u8; SystemCallMessage::PAYLOAD_SIZE]) -> Self {
        unsafe { mem::transmute(bytes) }
    }

    pub fn into_bytes(self) -> [u8; SystemCallMessage::PAYLOAD_SIZE] {
        unsafe { mem::transmute(self) }
    }

    pub fn build(tid: ThreadIdentifier, count: c_size_t, more: bool) -> Message {
        let message: ReceiveSocketResponse = ReceiveSocketResponse::new(count, more);
        let message: SystemCallMessage = SystemCallMessage::new(
            SystemCallMessageKind::ReceiveSocketResponse,
            message.into_bytes(),
        );
        let message: Message = Message::new(
            MessageSender::new(crate::NETWORK_SOURCE, ThreadIdentifier::NONE),
            MessageReceiver::new(ProcessIdentifier::from(i32::from(tid)), tid),
            MessageType::Ikc,
            None,
            message.into_bytes(),
        );
        message
    }
}
