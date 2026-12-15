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
use ::sysapi::sys_types::c_ssize_t;

//==================================================================================================
// SendToSocketRequest
//==================================================================================================

///
/// # Description
///
/// Request to send a datagram on a socket to an address.
///
/// The datagram follows the request in a scatter/gather push, which carries its length. The address
/// holds the encoded bytes, because the receiver decodes the request from a payload that another
/// process wrote. The accessor validates them.
///
#[repr(C, packed)]
pub struct SendToSocketRequest {
    pub sockfd: i32,
    pub flags: i32,
    /// Destination address of the datagram (an encoded [`SocketAddress`]).
    address: [u8; SocketAddress::SIZE],
    _padding: [u8; Self::PADDING_SIZE],
}
::static_assert::assert_eq_size!(SendToSocketRequest, SystemCallMessage::PAYLOAD_SIZE);

impl SendToSocketRequest {
    /// Maximum number of payload bytes a single `sendto()` datagram may carry. The data travels
    /// out-of-band via a scatter/gather push, so it is bounded by the maximum scatter/gather
    /// transfer size rather than by a single page or by the IPC message payload.
    pub const MAX_DATA_SIZE: usize = SG_BULK_MAX_BYTES;

    pub const PADDING_SIZE: usize = SystemCallMessage::PAYLOAD_SIZE
        - mem::size_of::<i32>()
        - mem::size_of::<i32>()
        - SocketAddress::SIZE;

    pub fn new(sockfd: i32, flags: i32, address: &SocketAddress) -> Self {
        Self {
            sockfd,
            flags,
            address: address.to_bytes(),
            _padding: [0; Self::PADDING_SIZE],
        }
    }

    ///
    /// # Description
    ///
    /// Returns the destination address of the datagram.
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

    pub fn build(
        tid: ThreadIdentifier,
        sockfd: i32,
        flags: i32,
        address: &SocketAddress,
    ) -> Message {
        let message: SendToSocketRequest = SendToSocketRequest::new(sockfd, flags, address);
        let message: SystemCallMessage = SystemCallMessage::new(
            SystemCallMessageKind::SendToSocketRequest,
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

impl Debug for SendToSocketRequest {
    fn fmt(&self, f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
        write!(
            f,
            "SendToSocketRequest {{ sockfd: {}, flags: {}, address: {:?} }}",
            { self.sockfd },
            { self.flags },
            self.address()
        )
    }
}

//==================================================================================================
// SendToSocketResponse
//==================================================================================================

#[derive(Debug)]
#[repr(C, packed)]
pub struct SendToSocketResponse {
    pub count: i32,
    _padding: [u8; Self::PADDING_SIZE],
}
::static_assert::assert_eq_size!(SendToSocketResponse, SystemCallMessage::PAYLOAD_SIZE);

impl SendToSocketResponse {
    pub const PADDING_SIZE: usize = SystemCallMessage::PAYLOAD_SIZE - mem::size_of::<i32>();

    pub fn new(count: c_ssize_t) -> Self {
        Self {
            count,
            _padding: [0; Self::PADDING_SIZE],
        }
    }

    pub fn from_bytes(bytes: [u8; SystemCallMessage::PAYLOAD_SIZE]) -> Self {
        unsafe { mem::transmute(bytes) }
    }

    pub fn into_bytes(self) -> [u8; SystemCallMessage::PAYLOAD_SIZE] {
        unsafe { mem::transmute(self) }
    }

    pub fn build(tid: ThreadIdentifier, count: c_ssize_t) -> Message {
        let message: SendToSocketResponse = SendToSocketResponse::new(count);
        let message: SystemCallMessage = SystemCallMessage::new(
            SystemCallMessageKind::SendToSocketResponse,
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
