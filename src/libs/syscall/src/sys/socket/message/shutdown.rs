// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    sys::socket::{
        message::decode_field,
        Shutdown,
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
use ::sysapi::{
    ffi::c_int,
    sys_socket::socket_shutdown_how::{
        SHUT_RD,
        SHUT_RDWR,
        SHUT_WR,
    },
};

//==================================================================================================
// ShutdownSocketRequest
//==================================================================================================

///
/// # Description
///
/// Request to shut down part of a full-duplex connection.
///
/// The `how` field holds the raw `SHUT_*` value, because the receiver decodes the request from a
/// payload that another process wrote. The accessor validates it.
///
#[derive(Debug)]
#[repr(C, packed)]
pub struct ShutdownSocketRequest {
    pub sockfd: i32,
    /// Parts of the connection to shut down (a `SHUT_*` value).
    how: u8,
    _padding: [u8; Self::PADDING_SIZE],
}
::static_assert::assert_eq_size!(ShutdownSocketRequest, SystemCallMessage::PAYLOAD_SIZE);

impl ShutdownSocketRequest {
    pub const PADDING_SIZE: usize =
        SystemCallMessage::PAYLOAD_SIZE - mem::size_of::<i32>() - mem::size_of::<u8>();

    pub fn new(sockfd: i32, how: Shutdown) -> Self {
        let how: c_int = match how {
            Shutdown::Read => SHUT_RD,
            Shutdown::Write => SHUT_WR,
            Shutdown::ReadWrite => SHUT_RDWR,
        };
        Self {
            sockfd,
            // The `SHUT_*` values fit in the byte that encodes them.
            how: how as u8,
            _padding: [0; Self::PADDING_SIZE],
        }
    }

    ///
    /// # Description
    ///
    /// Returns the parts of the connection to shut down.
    ///
    /// # Returns
    ///
    /// On success, this function returns the parts of the connection to shut down. On failure, it
    /// returns an error instead.
    ///
    /// # Errors
    ///
    /// - `ErrorCode::InvalidArgument`: the request holds a value that is not a `SHUT_*` value.
    ///
    pub fn how(&self) -> Result<Shutdown, Error> {
        decode_field(c_int::from(self.how), "invalid shutdown operation")
    }

    pub fn from_bytes(bytes: [u8; SystemCallMessage::PAYLOAD_SIZE]) -> Self {
        // SAFETY: every field is an integer or a byte array, so every bit pattern is valid.
        unsafe { mem::transmute(bytes) }
    }

    fn into_bytes(self) -> [u8; SystemCallMessage::PAYLOAD_SIZE] {
        unsafe { mem::transmute(self) }
    }

    pub fn build(tid: ThreadIdentifier, sockfd: i32, how: Shutdown) -> Message {
        let message: Self = Self::new(sockfd, how);
        let message: SystemCallMessage = SystemCallMessage::new(
            SystemCallMessageKind::ShutdownSocketRequest,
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
// ShutdownSocketResponse
//==================================================================================================

#[derive(Debug)]
#[repr(C, packed)]
pub struct ShutdownSocketResponse {
    _padding: [u8; Self::PADDING_SIZE],
}
::static_assert::assert_eq_size!(ShutdownSocketResponse, SystemCallMessage::PAYLOAD_SIZE);

impl ShutdownSocketResponse {
    pub const PADDING_SIZE: usize = SystemCallMessage::PAYLOAD_SIZE;

    fn new() -> Self {
        Self {
            _padding: [0; Self::PADDING_SIZE],
        }
    }

    pub fn from_bytes(bytes: [u8; SystemCallMessage::PAYLOAD_SIZE]) -> Self {
        unsafe { mem::transmute(bytes) }
    }

    fn into_bytes(self) -> [u8; SystemCallMessage::PAYLOAD_SIZE] {
        unsafe { mem::transmute(self) }
    }

    pub fn build(tid: ThreadIdentifier) -> Message {
        let message: Self = Self::new();
        let message: SystemCallMessage = SystemCallMessage::new(
            SystemCallMessageKind::ShutdownSocketResponse,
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
