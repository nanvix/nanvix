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
use ::sysapi::sys_types::c_size_t;

//==================================================================================================
// ReadRequest
//==================================================================================================

#[derive(Debug)]
#[repr(C, packed)]
pub struct ReadRequest {
    pub fd: i32,
    pub count: u32,
    _padding: [u8; Self::PADDING_SIZE],
}
::static_assert::assert_eq_size!(ReadRequest, SystemCallMessage::PAYLOAD_SIZE);

impl ReadRequest {
    pub const PADDING_SIZE: usize =
        SystemCallMessage::PAYLOAD_SIZE - mem::size_of::<i32>() - mem::size_of::<u32>();

    fn new(fd: i32, count: c_size_t) -> Self {
        Self {
            fd,
            count,
            _padding: [0; Self::PADDING_SIZE],
        }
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
        destination: ProcessIdentifier,
        message_type: MessageType,
    ) -> Message {
        let message: ReadRequest = ReadRequest::new(fd, count);
        let message: SystemCallMessage =
            SystemCallMessage::new(SystemCallMessageKind::ReadRequest, message.into_bytes());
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
// ReadResponse
//==================================================================================================

/// Reply to a [`ReadRequest`], sent once the data was pushed to the caller.
///
/// A `count` of zero means end of input. A regular-file source that fills the reply up to its own
/// per-request limit sets [`ReadResponse::MORE`] in `flags`, so that the caller can request the
/// rest at once. A stream (a pipe, a terminal, or the console) never sets it: whatever it returns is
/// all that is available now, and asking again could block or fail.
#[derive(Debug)]
#[repr(C, packed)]
pub struct ReadResponse {
    /// Number of bytes pushed to the caller, or zero at end of input.
    pub count: i32,
    /// Flags of the reply ([`ReadResponse::MORE`]).
    pub flags: u32,
    _padding: [u8; Self::PADDING_SIZE],
}
::static_assert::assert_eq_size!(ReadResponse, SystemCallMessage::PAYLOAD_SIZE);

impl ReadResponse {
    /// Flag: the source is a regular file that filled the reply up to its own per-request limit, so
    /// the file may hold more data. The caller may request the rest right away, and gets a count of
    /// zero if the file ends there.
    ///
    /// The bytes that carry the flags were unused and zero before the flag existed, so a reply of
    /// an older source carries no flag, and the caller stops after it: it may return fewer bytes
    /// than a regular file holds, but it never waits on a stream.
    pub const MORE: u32 = 1 << 0;

    /// Number of unused bytes at the end of the reply.
    const PADDING_SIZE: usize =
        SystemCallMessage::PAYLOAD_SIZE - mem::size_of::<i32>() - mem::size_of::<u32>();

    fn new(count: i32, more: bool) -> Self {
        Self {
            count,
            flags: if more { Self::MORE } else { 0 },
            _padding: [0; Self::PADDING_SIZE],
        }
    }

    /// Returns whether the source reported that more data can be read right away.
    pub fn more(&self) -> bool {
        let flags: u32 = self.flags;
        flags & Self::MORE != 0
    }

    pub fn from_bytes(bytes: [u8; SystemCallMessage::PAYLOAD_SIZE]) -> Self {
        unsafe { mem::transmute(bytes) }
    }

    fn into_bytes(self) -> [u8; SystemCallMessage::PAYLOAD_SIZE] {
        unsafe { mem::transmute(self) }
    }

    /// Builds the reply to a read request of thread `tid`.
    ///
    /// Set `more` only when the source is a regular file and it filled the reply up to its own
    /// per-request limit (see [`ReadResponse::MORE`]).
    pub fn build(
        tid: ThreadIdentifier,
        count: i32,
        more: bool,
        source: ProcessIdentifier,
        message_type: MessageType,
    ) -> Message {
        let message: ReadResponse = ReadResponse::new(count, more);
        let message: SystemCallMessage =
            SystemCallMessage::new(SystemCallMessageKind::ReadResponse, message.into_bytes());
        let message: Message = Message::new(
            MessageSender::new(source, ThreadIdentifier::NONE),
            MessageReceiver::new(ProcessIdentifier::from(i32::from(tid)), tid),
            message_type,
            None,
            message.into_bytes(),
        );
        message
    }

    /// Creates an EOF (end-of-file) ReadResponse with count=0 and no flags.
    pub fn eof(
        tid: ThreadIdentifier,
        source: ProcessIdentifier,
        message_type: MessageType,
    ) -> Message {
        Self::build(tid, 0, false, source, message_type)
    }
}
