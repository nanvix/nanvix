// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    SystemCallMessage,
    SystemCallMessageKind,
};
use ::core::{
    fmt,
    mem,
};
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

//==================================================================================================
// CloseRequest
//==================================================================================================

#[repr(C, packed)]
pub struct CloseRequest {
    pub fd: i32,
    /// Flags of the close, such as [`CloseRequest::KEEP_RECORD_LOCKS`].
    pub flags: u32,
    _padding: [u8; Self::PADDING_SIZE],
}
::static_assert::assert_eq_size!(CloseRequest, SystemCallMessage::PAYLOAD_SIZE);

impl CloseRequest {
    /// Flag of the close of a descriptor that the C library holds for its own use, such as the
    /// duplicate of the descriptor of an asynchronous I/O request, which gives up no record lock of
    /// the process, as the program closes no descriptor of the file.
    pub const KEEP_RECORD_LOCKS: u32 = 1;

    pub const PADDING_SIZE: usize =
        SystemCallMessage::PAYLOAD_SIZE - mem::size_of::<i32>() - mem::size_of::<u32>();

    fn new(fd: i32, flags: u32) -> Self {
        Self {
            fd,
            flags,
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
        destination: ProcessIdentifier,
        message_type: MessageType,
    ) -> Message {
        Self::build_with_flags(tid, fd, 0, destination, message_type)
    }

    /// Builds the request to close descriptor `fd` with `flags` (see [`CloseRequest::flags`]).
    pub fn build_with_flags(
        tid: ThreadIdentifier,
        fd: i32,
        flags: u32,
        destination: ProcessIdentifier,
        message_type: MessageType,
    ) -> Message {
        let message: CloseRequest = CloseRequest::new(fd, flags);
        let message: SystemCallMessage =
            SystemCallMessage::new(SystemCallMessageKind::CloseRequest, message.into_bytes());
        Message::new(
            MessageSender::new(ProcessIdentifier::from(i32::from(tid)), tid),
            MessageReceiver::new(destination, ThreadIdentifier::NONE),
            message_type,
            None,
            message.into_bytes(),
        )
    }
}

impl fmt::Debug for CloseRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let fd: i32 = self.fd;
        let flags: u32 = self.flags;
        write!(f, "{{ fd: {fd}, flags: {flags:#x} }}")
    }
}

//==================================================================================================
// CloseResponse
//==================================================================================================

#[repr(C, packed)]
pub struct CloseResponse {
    pub ret: i32,
    _padding: [u8; Self::PADDING_SIZE],
}
::static_assert::assert_eq_size!(CloseResponse, SystemCallMessage::PAYLOAD_SIZE);

impl CloseResponse {
    pub const PADDING_SIZE: usize = SystemCallMessage::PAYLOAD_SIZE - mem::size_of::<i32>();

    fn new(ret: i32) -> Self {
        Self {
            ret,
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
        ret: i32,
        source: ProcessIdentifier,
        message_type: MessageType,
    ) -> Message {
        let message: CloseResponse = CloseResponse::new(ret);
        let message: SystemCallMessage =
            SystemCallMessage::new(SystemCallMessageKind::CloseResponse, message.into_bytes());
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
