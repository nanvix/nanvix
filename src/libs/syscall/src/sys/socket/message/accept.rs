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
    },
    pm::{
        ProcessIdentifier,
        ThreadIdentifier,
    },
};

//==================================================================================================
// AcceptSocketRequest
//==================================================================================================

#[derive(Debug)]
#[repr(C, packed)]
pub struct AcceptSocketRequest {
    pub sockfd: i32,
    _padding: [u8; Self::PADDING_SIZE],
}
::static_assert::assert_eq_size!(AcceptSocketRequest, SystemCallMessage::PAYLOAD_SIZE);

impl AcceptSocketRequest {
    pub const PADDING_SIZE: usize = SystemCallMessage::PAYLOAD_SIZE - mem::size_of::<i32>();

    pub fn new(sockfd: i32) -> Self {
        Self {
            sockfd,
            _padding: [0; Self::PADDING_SIZE],
        }
    }

    pub fn from_bytes(bytes: [u8; SystemCallMessage::PAYLOAD_SIZE]) -> Self {
        unsafe { mem::transmute(bytes) }
    }

    fn into_bytes(self) -> [u8; SystemCallMessage::PAYLOAD_SIZE] {
        unsafe { mem::transmute(self) }
    }

    pub fn build(tid: ThreadIdentifier, sockfd: i32) -> Message {
        let message: Self = Self::new(sockfd);
        let message: SystemCallMessage = SystemCallMessage::new(
            SystemCallMessageKind::AcceptSocketRequest,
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
// AcceptSocketResponse
//==================================================================================================

///
/// # Description
///
/// Response to a request to accept a connection on a socket.
///
/// The address holds the encoded bytes, because the receiver decodes the response from a payload
/// that another process wrote. The accessor validates them.
///
#[repr(C, packed)]
pub struct AcceptSocketResponse {
    pub sockfd: i32,
    /// Address of the peer of the accepted socket (an encoded [`SocketAddress`]).
    address: [u8; SocketAddress::SIZE],
    _padding: [u8; Self::PADDING_SIZE],
}
::static_assert::assert_eq_size!(AcceptSocketResponse, SystemCallMessage::PAYLOAD_SIZE);

impl AcceptSocketResponse {
    pub const PADDING_SIZE: usize =
        SystemCallMessage::PAYLOAD_SIZE - mem::size_of::<i32>() - SocketAddress::SIZE;

    pub fn new(sockfd: i32, address: &SocketAddress) -> Self {
        Self {
            sockfd,
            address: address.to_bytes(),
            _padding: [0; Self::PADDING_SIZE],
        }
    }

    ///
    /// # Description
    ///
    /// Returns the address of the peer of the accepted socket.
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

    fn into_bytes(self) -> [u8; SystemCallMessage::PAYLOAD_SIZE] {
        unsafe { mem::transmute(self) }
    }

    pub fn build(tid: ThreadIdentifier, sockfd: i32, address: &SocketAddress) -> Message {
        let message: Self = Self::new(sockfd, address);
        let message: SystemCallMessage = SystemCallMessage::new(
            SystemCallMessageKind::AcceptSocketResponse,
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

impl Debug for AcceptSocketResponse {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(
            f,
            "AcceptSocketResponse {{ sockfd: {:?}, address: {:?} }}",
            { self.sockfd },
            self.address()
        )
    }
}
