// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    netinet::in_::Protocol,
    sys::socket::{
        message::decode_field,
        AddressFamily,
        SocketType,
    },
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
// CreateSocketPairRequest
//==================================================================================================

///
/// # Description
///
/// Request to create a pair of connected sockets.
///
/// The fields hold the raw values of the arguments, because the receiver decodes the request from
/// a payload that another process wrote. The accessors validate them.
///
#[derive(Debug)]
#[repr(C, packed)]
pub struct CreateSocketPairRequest {
    /// Communication domain (an [`AddressFamily`] value).
    domain: c_int,
    /// Socket type (a [`SocketType`] value).
    typ: c_int,
    /// Protocol (a [`Protocol`] value).
    protocol: c_int,
    _padding: [u8; Self::PADDING_SIZE],
}
::static_assert::assert_eq_size!(CreateSocketPairRequest, SystemCallMessage::PAYLOAD_SIZE);

impl CreateSocketPairRequest {
    pub const PADDING_SIZE: usize = SystemCallMessage::PAYLOAD_SIZE - 3 * mem::size_of::<c_int>();

    pub fn new(domain: AddressFamily, type_: SocketType, protocol: Protocol) -> Self {
        Self {
            domain: domain as c_int,
            typ: type_ as c_int,
            protocol: protocol as c_int,
            _padding: [0; Self::PADDING_SIZE],
        }
    }

    ///
    /// # Description
    ///
    /// Returns the communication domain of the sockets.
    ///
    /// # Returns
    ///
    /// On success, this function returns the communication domain. On failure, it returns an error
    /// instead.
    ///
    /// # Errors
    ///
    /// - `ErrorCode::InvalidArgument`: the request holds a value that is not an address family.
    ///
    pub fn domain(&self) -> Result<AddressFamily, Error> {
        decode_field(self.domain, "invalid address family")
    }

    ///
    /// # Description
    ///
    /// Returns the type of the sockets.
    ///
    /// # Returns
    ///
    /// On success, this function returns the socket type. On failure, it returns an error instead.
    ///
    /// # Errors
    ///
    /// - `ErrorCode::InvalidArgument`: the request holds a value that is not a socket type.
    ///
    pub fn typ(&self) -> Result<SocketType, Error> {
        decode_field(self.typ, "invalid socket type")
    }

    ///
    /// # Description
    ///
    /// Returns the protocol of the sockets.
    ///
    /// # Returns
    ///
    /// On success, this function returns the protocol. On failure, it returns an error instead.
    ///
    /// # Errors
    ///
    /// - `ErrorCode::InvalidArgument`: the request holds a value that is not a protocol.
    ///
    pub fn protocol(&self) -> Result<Protocol, Error> {
        decode_field(self.protocol, "invalid protocol")
    }

    pub fn from_bytes(bytes: [u8; SystemCallMessage::PAYLOAD_SIZE]) -> Self {
        // SAFETY: every field is an integer or a byte array, so every bit pattern is valid.
        unsafe { mem::transmute(bytes) }
    }

    fn into_bytes(self) -> [u8; SystemCallMessage::PAYLOAD_SIZE] {
        unsafe { mem::transmute(self) }
    }

    pub fn build(
        tid: ThreadIdentifier,
        domain: AddressFamily,
        typ: SocketType,
        protocol: Protocol,
    ) -> Message {
        let message: Self = Self::new(domain, typ, protocol);
        let message: SystemCallMessage = SystemCallMessage::new(
            SystemCallMessageKind::CreateSocketPairRequest,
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
// CreateSocketPairResponse
//==================================================================================================

#[derive(Debug)]
#[repr(C, packed)]
pub struct CreateSocketPairResponse {
    pub sockfd_0: c_int,
    pub sockfd_1: c_int,
    _padding: [u8; Self::PADDING_SIZE],
}
::static_assert::assert_eq_size!(CreateSocketPairResponse, SystemCallMessage::PAYLOAD_SIZE);

impl CreateSocketPairResponse {
    pub const PADDING_SIZE: usize =
        SystemCallMessage::PAYLOAD_SIZE - mem::size_of::<c_int>() - mem::size_of::<c_int>();

    pub fn new(sockfd_0: c_int, sockfd_1: c_int) -> Self {
        Self {
            sockfd_0,
            sockfd_1,
            _padding: [0; Self::PADDING_SIZE],
        }
    }

    pub fn from_bytes(bytes: [u8; SystemCallMessage::PAYLOAD_SIZE]) -> Self {
        unsafe { mem::transmute(bytes) }
    }

    fn into_bytes(self) -> [u8; SystemCallMessage::PAYLOAD_SIZE] {
        unsafe { mem::transmute(self) }
    }

    pub fn build(tid: ThreadIdentifier, sockfd_0: c_int, sockfd_1: c_int) -> Message {
        let message: Self = Self::new(sockfd_0, sockfd_1);
        let message: SystemCallMessage = SystemCallMessage::new(
            SystemCallMessageKind::CreateSocketPairResponse,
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
