// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    sys::socket::{
        SocketOption,
        SocketOptionValue,
    },
    SystemCallMessage,
    SystemCallMessageKind,
};
use ::core::mem;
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
// SocketOptionRequest
//==================================================================================================

///
/// # Description
///
/// Request to get an option of a socket, or to set it.
///
/// The level and the name of the option hold the raw values that the caller passed, because the
/// receiver decodes the request from a payload that another process wrote. The accessor validates
/// them.
///
#[derive(Debug)]
#[repr(C, packed)]
pub struct SocketOptionRequest {
    pub sockfd: c_int,
    /// Protocol level of the option.
    level: c_int,
    /// Name of the option.
    name: c_int,
    /// Whether the request sets the option (nonzero) or gets it (zero).
    set: u8,
    /// Value to set the option to.
    value: SocketOptionValue,
    _padding: [u8; Self::PADDING_SIZE],
}
::static_assert::assert_eq_size!(SocketOptionRequest, SystemCallMessage::PAYLOAD_SIZE);

impl SocketOptionRequest {
    pub const PADDING_SIZE: usize = SystemCallMessage::PAYLOAD_SIZE
        - 3 * mem::size_of::<c_int>()
        - mem::size_of::<u8>()
        - mem::size_of::<SocketOptionValue>();

    ///
    /// # Description
    ///
    /// Returns the option that the request names.
    ///
    /// # Errors
    ///
    /// - `ErrorCode::ProtocolOptionNotAvailable`: the option is not supported.
    ///
    pub fn option(&self) -> Result<SocketOption, Error> {
        SocketOption::try_new(self.level, self.name)
    }

    /// Returns the value to set the option to, or `None` if the request gets the option.
    pub fn value(&self) -> Option<SocketOptionValue> {
        (self.set != 0).then_some(self.value)
    }

    pub fn from_bytes(bytes: [u8; SystemCallMessage::PAYLOAD_SIZE]) -> Self {
        // SAFETY: every field is an integer or an array of them, so every bit pattern is valid.
        unsafe { mem::transmute(bytes) }
    }

    fn into_bytes(self) -> [u8; SystemCallMessage::PAYLOAD_SIZE] {
        unsafe { mem::transmute(self) }
    }

    ///
    /// # Description
    ///
    /// Builds a request of the thread `tid` that gets the option `name` at the protocol level
    /// `level` of the socket `sockfd`, or sets it to `value`.
    ///
    pub fn build(
        tid: ThreadIdentifier,
        sockfd: c_int,
        (level, name): (c_int, c_int),
        value: Option<SocketOptionValue>,
    ) -> Message {
        let message: Self = Self {
            sockfd,
            level,
            name,
            set: u8::from(value.is_some()),
            value: value.unwrap_or_default(),
            _padding: [0; Self::PADDING_SIZE],
        };
        let message: SystemCallMessage = SystemCallMessage::new(
            SystemCallMessageKind::SocketOptionRequest,
            message.into_bytes(),
        );
        Message::new(
            MessageSender::new(ProcessIdentifier::from(i32::from(tid)), tid),
            MessageReceiver::new(crate::NETWORK_DESTINATION, ThreadIdentifier::NONE),
            MessageType::Ikc,
            None,
            message.into_bytes(),
        )
    }
}

//==================================================================================================
// SocketOptionResponse
//==================================================================================================

/// Response to a request to get an option of a socket, or to set it.
#[repr(C, packed)]
pub struct SocketOptionResponse {
    /// Value of the option, if the request got it.
    value: SocketOptionValue,
    _padding: [u8; Self::PADDING_SIZE],
}
::static_assert::assert_eq_size!(SocketOptionResponse, SystemCallMessage::PAYLOAD_SIZE);

impl SocketOptionResponse {
    pub const PADDING_SIZE: usize =
        SystemCallMessage::PAYLOAD_SIZE - mem::size_of::<SocketOptionValue>();

    /// Returns the value of the option, if the request got it.
    pub fn value(&self) -> SocketOptionValue {
        self.value
    }

    pub fn from_bytes(bytes: [u8; SystemCallMessage::PAYLOAD_SIZE]) -> Self {
        // SAFETY: every field is an integer array, so every bit pattern is valid.
        unsafe { mem::transmute(bytes) }
    }

    fn into_bytes(self) -> [u8; SystemCallMessage::PAYLOAD_SIZE] {
        unsafe { mem::transmute(self) }
    }

    /// Builds the response to a request of the thread `tid`, with the value of the option, if the
    /// request got it.
    pub fn build(tid: ThreadIdentifier, value: SocketOptionValue) -> Message {
        let message: Self = Self {
            value,
            _padding: [0; Self::PADDING_SIZE],
        };
        let message: SystemCallMessage = SystemCallMessage::new(
            SystemCallMessageKind::SocketOptionResponse,
            message.into_bytes(),
        );
        Message::new(
            MessageSender::new(crate::NETWORK_SOURCE, ThreadIdentifier::NONE),
            MessageReceiver::new(ProcessIdentifier::from(i32::from(tid)), tid),
            MessageType::Ikc,
            None,
            message.into_bytes(),
        )
    }
}
