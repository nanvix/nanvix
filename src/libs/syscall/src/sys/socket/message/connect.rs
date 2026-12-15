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
use ::sysapi::ffi::c_int;

//==================================================================================================
// ConnectSocketRequest
//==================================================================================================

///
/// # Description
///
/// Request to connect a socket to an address.
///
/// The address holds the encoded bytes, because the receiver decodes the request from a payload
/// that another process wrote. The accessor validates them.
///
#[repr(C, packed)]
pub struct ConnectSocketRequest {
    pub sockfd: c_int,
    /// Address to connect the socket to (an encoded [`SocketAddress`]).
    address: [u8; SocketAddress::SIZE],
    _padding: [u8; Self::PADDING_SIZE],
}
::static_assert::assert_eq_size!(ConnectSocketRequest, SystemCallMessage::PAYLOAD_SIZE);

impl ConnectSocketRequest {
    pub const PADDING_SIZE: usize =
        SystemCallMessage::PAYLOAD_SIZE - mem::size_of::<c_int>() - SocketAddress::SIZE;

    pub fn new(sockfd: c_int, address: &SocketAddress) -> Self {
        Self {
            sockfd,
            address: address.to_bytes(),
            _padding: [0; Self::PADDING_SIZE],
        }
    }

    ///
    /// # Description
    ///
    /// Returns the address to connect the socket to.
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

    pub fn build(tid: ThreadIdentifier, sockfd: c_int, address: &SocketAddress) -> Message {
        let message: Self = Self::new(sockfd, address);
        let message: SystemCallMessage = SystemCallMessage::new(
            SystemCallMessageKind::ConnectSocketRequest,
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

impl Debug for ConnectSocketRequest {
    fn fmt(&self, f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
        write!(
            f,
            "ConnectSocketRequest {{ sockfd: {}, address: {:?} }}",
            { self.sockfd },
            self.address()
        )
    }
}

//==================================================================================================
// ConnectSocketResponse
//==================================================================================================

#[repr(C, packed)]
pub struct ConnectSocketResponse {
    _padding: [u8; Self::PADDING_SIZE],
}
::static_assert::assert_eq_size!(ConnectSocketResponse, SystemCallMessage::PAYLOAD_SIZE);

impl ConnectSocketResponse {
    pub const PADDING_SIZE: usize = SystemCallMessage::PAYLOAD_SIZE;

    pub fn from_bytes(bytes: [u8; SystemCallMessage::PAYLOAD_SIZE]) -> Self {
        unsafe { mem::transmute(bytes) }
    }

    pub fn into_bytes(self) -> [u8; SystemCallMessage::PAYLOAD_SIZE] {
        unsafe { mem::transmute(self) }
    }

    pub fn build(tid: ThreadIdentifier) -> Message {
        let message: Self = Self::default();
        let message: SystemCallMessage = SystemCallMessage::new(
            SystemCallMessageKind::ConnectSocketResponse,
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

impl Default for ConnectSocketResponse {
    fn default() -> Self {
        Self {
            _padding: [0; Self::PADDING_SIZE],
        }
    }
}
