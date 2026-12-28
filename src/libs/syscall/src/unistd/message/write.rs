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
    },
    pm::{
        ProcessIdentifier,
        ThreadIdentifier,
    },
};
use ::sysapi::sys_types::{
    c_size_t,
    c_ssize_t,
};

//==================================================================================================
// WriteRequest
//==================================================================================================

#[derive(Debug)]
#[repr(C, packed)]
pub struct WriteRequest {
    pub fd: i32,
    pub count: u32,
    pub buffer: [u8; Self::BUFFER_SIZE],
}
::static_assert::assert_eq_size!(WriteRequest, SystemCallMessage::PAYLOAD_SIZE);

impl WriteRequest {
    pub const BUFFER_SIZE: usize =
        SystemCallMessage::PAYLOAD_SIZE - mem::size_of::<i32>() - mem::size_of::<u32>();

    fn new(fd: i32, count: c_size_t, buffer: [u8; Self::BUFFER_SIZE]) -> Self {
        Self { fd, count, buffer }
    }

    pub fn from_bytes(bytes: [u8; SystemCallMessage::PAYLOAD_SIZE]) -> Self {
        unsafe { mem::transmute(bytes) }
    }

    fn into_bytes(self) -> [u8; SystemCallMessage::PAYLOAD_SIZE] {
        unsafe { mem::transmute(self) }
    }

    pub fn build(
        tid: ThreadIdentifier,
        fd: i32,
        count: c_size_t,
        buffer: [u8; Self::BUFFER_SIZE],
        destination: ProcessIdentifier,
        message_type: MessageType,
    ) -> Message {
        let message: WriteRequest = WriteRequest::new(fd, count, buffer);
        let message: SystemCallMessage =
            SystemCallMessage::new(SystemCallMessageKind::WriteRequest, message.into_bytes());
        let message: Message = Message::new(
            MessageSender::new(ProcessIdentifier::from(i32::from(tid)), tid),
            MessageReceiver::new(destination, ThreadIdentifier::NONE),
            message_type,
            None,
            message.into_bytes(),
        );

        message
    }
}

//==================================================================================================
// WriteResponse
//==================================================================================================

#[derive(Debug)]
#[repr(C, packed)]
pub struct WriteResponse {
    pub count: i32,
    /// Whether the response ends the write (see [`WriteResponse::ends_write()`]).
    last: u8,
    _padding: [u8; Self::PADDING_SIZE],
}
::static_assert::assert_eq_size!(WriteResponse, SystemCallMessage::PAYLOAD_SIZE);

impl WriteResponse {
    pub const PADDING_SIZE: usize =
        SystemCallMessage::PAYLOAD_SIZE - mem::size_of::<i32>() - mem::size_of::<u8>();

    fn new(count: c_ssize_t, last: bool) -> Self {
        Self {
            count,
            last: u8::from(last),
            _padding: [0; Self::PADDING_SIZE],
        }
    }

    /// Returns whether the response ends the write: the write failed after it transferred the bytes
    /// that the response counts, so the caller must not submit the rest of its buffer.
    pub fn ends_write(&self) -> bool {
        self.last != 0
    }

    pub fn from_bytes(bytes: [u8; SystemCallMessage::PAYLOAD_SIZE]) -> Self {
        unsafe { mem::transmute(bytes) }
    }

    fn into_bytes(self) -> [u8; SystemCallMessage::PAYLOAD_SIZE] {
        unsafe { mem::transmute(self) }
    }

    pub fn build(
        tid: ThreadIdentifier,
        count: c_ssize_t,
        source: ProcessIdentifier,
        message_type: MessageType,
    ) -> Message {
        Self::build_response(tid, WriteResponse::new(count, false), source, message_type)
    }

    /// Builds a response that ends the write after `count` bytes (see
    /// [`WriteResponse::ends_write()`]).
    pub fn build_last(
        tid: ThreadIdentifier,
        count: c_ssize_t,
        source: ProcessIdentifier,
        message_type: MessageType,
    ) -> Message {
        Self::build_response(tid, WriteResponse::new(count, true), source, message_type)
    }

    /// Builds the message of `response` to thread `tid`.
    fn build_response(
        tid: ThreadIdentifier,
        response: WriteResponse,
        source: ProcessIdentifier,
        message_type: MessageType,
    ) -> Message {
        let message: SystemCallMessage =
            SystemCallMessage::new(SystemCallMessageKind::WriteResponse, response.into_bytes());
        let message: Message = Message::new(
            MessageSender::new(source, ThreadIdentifier::NONE),
            MessageReceiver::new(ProcessIdentifier::from(i32::from(tid)), tid),
            message_type,
            None,
            message.into_bytes(),
        );

        message
    }
}

//==================================================================================================
// Tests
//==================================================================================================

#[cfg(test)]
mod tests;
