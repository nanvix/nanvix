// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    sys::socket::SocketAddress,
    SystemCallMessage,
    SystemCallMessageKind,
};
use ::core::{
    fmt::Debug,
    mem,
};
use ::sys::{
    error::Error,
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
// ReceiveFromSocketRequest
//==================================================================================================

#[derive(Debug)]
#[repr(C, packed)]
pub struct ReceiveFromSocketRequest {
    pub sockfd: i32,
    pub count: u32,
    pub flags: i32,
    _padding: [u8; Self::PADDING_SIZE],
}
::static_assert::assert_eq_size!(ReceiveFromSocketRequest, SystemCallMessage::PAYLOAD_SIZE);

impl ReceiveFromSocketRequest {
    pub const PADDING_SIZE: usize = SystemCallMessage::PAYLOAD_SIZE
        - mem::size_of::<i32>()
        - mem::size_of::<u32>()
        - mem::size_of::<i32>();

    pub fn new(sockfd: i32, count: u32, flags: i32) -> Self {
        Self {
            sockfd,
            count,
            flags,
            _padding: [0; Self::PADDING_SIZE],
        }
    }

    pub fn from_bytes(bytes: [u8; SystemCallMessage::PAYLOAD_SIZE]) -> Self {
        unsafe { mem::transmute(bytes) }
    }

    pub fn into_bytes(self) -> [u8; SystemCallMessage::PAYLOAD_SIZE] {
        unsafe { mem::transmute(self) }
    }

    pub fn build(tid: ThreadIdentifier, sockfd: i32, count: u32, flags: i32) -> Message {
        let message: ReceiveFromSocketRequest = ReceiveFromSocketRequest::new(sockfd, count, flags);
        let message: SystemCallMessage = SystemCallMessage::new(
            SystemCallMessageKind::ReceiveFromSocketRequest,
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
// ReceiveFromSocketResponse
//==================================================================================================

///
/// # Description
///
/// Response to a request to receive a datagram on a socket.
///
/// The datagram precedes the response in a scatter/gather pull. The address holds the encoded
/// bytes, because the receiver decodes the response from a payload that another process wrote. The
/// accessor validates them.
///
#[repr(C, packed)]
pub struct ReceiveFromSocketResponse {
    pub count: c_size_t,
    /// Source address of the datagram (an encoded [`SocketAddress`]).
    address: [u8; SocketAddress::SIZE],
    _padding: [u8; Self::PADDING_SIZE],
}
::static_assert::assert_eq_size!(ReceiveFromSocketResponse, SystemCallMessage::PAYLOAD_SIZE);

impl ReceiveFromSocketResponse {
    /// Maximum number of payload bytes a single `recvfrom()` datagram may carry. The data travels
    /// out-of-band via a scatter/gather pull, so it is bounded by the maximum scatter/gather
    /// transfer size rather than by a single page or by the IPC message payload.
    pub const MAX_DATA_SIZE: usize = SG_BULK_MAX_BYTES;

    pub const PADDING_SIZE: usize =
        SystemCallMessage::PAYLOAD_SIZE - mem::size_of::<c_size_t>() - SocketAddress::SIZE;

    pub fn new(count: c_size_t, address: &SocketAddress) -> Self {
        Self {
            count,
            address: address.to_bytes(),
            _padding: [0; Self::PADDING_SIZE],
        }
    }

    ///
    /// # Description
    ///
    /// Returns the source address of the datagram.
    ///
    /// # Returns
    ///
    /// On success, this function returns the address. On failure, it returns an error instead.
    ///
    /// # Errors
    ///
    /// - `ErrorCode::AddressFamilyNotSupported`: the address is of an unsupported family.
    /// - `ErrorCode::InvalidArgument`: the length of the address is not valid for its family.
    ///
    pub fn address(&self) -> Result<SocketAddress, Error> {
        SocketAddress::try_from_bytes(self.address).map_err(Error::from)
    }

    pub fn from_bytes(bytes: [u8; SystemCallMessage::PAYLOAD_SIZE]) -> Self {
        // SAFETY: every field is an integer or a byte array, so every bit pattern is valid.
        unsafe { mem::transmute(bytes) }
    }

    pub fn into_bytes(self) -> [u8; SystemCallMessage::PAYLOAD_SIZE] {
        unsafe { mem::transmute(self) }
    }

    pub fn build(tid: ThreadIdentifier, count: c_size_t, address: &SocketAddress) -> Message {
        let message: ReceiveFromSocketResponse = ReceiveFromSocketResponse::new(count, address);
        let message: SystemCallMessage = SystemCallMessage::new(
            SystemCallMessageKind::ReceiveFromSocketResponse,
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

impl Debug for ReceiveFromSocketResponse {
    fn fmt(&self, f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
        write!(
            f,
            "ReceiveFromSocketResponse {{ count: {}, address: {:?} }}",
            { self.count },
            self.address()
        )
    }
}
