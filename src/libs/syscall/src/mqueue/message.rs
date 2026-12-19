// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Messages between the C library and the VFS daemon for POSIX message queues.
//!
//! `mq_open()` and `mq_unlink()` carry a name, so their requests are multi-part messages. The other
//! requests name a queue by its descriptor in a [`MessageQueueRequest`], and the messages of
//! `mq_send()` and `mq_receive()` follow in bulk transfers tagged with their request. Every response
//! is a [`MessageQueueResponse`] or an error status.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    message::{
        MessageDeserializer,
        MessagePartitioner,
        MessageSerializer,
        SystemCallMessagePart,
    },
    semaphore::message::semaphore_name,
    SystemCallMessage,
    SystemCallMessageKind,
};
use ::alloc::{
    string::String,
    vec::Vec,
};
use ::core::mem;
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    ipc::{
        Message,
        MessageReceiver,
        MessageSender,
        MessageType,
        RequestIdentifier,
    },
    pm::{
        ProcessIdentifier,
        ThreadIdentifier,
    },
};
use ::sysapi::{
    ffi::c_int,
    limits::NAME_MAX,
    mqueue::mqd_t,
};

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Checks the name of a message queue, which follows the rules of the names of named semaphores
/// (see [`semaphore_name()`]), and strips its leading slashes.
///
/// # Errors
///
/// - [`ErrorCode::InvalidArgument`]: Without its leading slashes, the name is empty, `.`, or `..`,
///   or contains a slash.
/// - [`ErrorCode::NameTooLong`]: Without its leading slashes, the name has more than `NAME_MAX`
///   bytes.
pub fn queue_name(name: &str) -> Result<&str, Error> {
    semaphore_name(name).map_err(|error| Error::new(error.code, "invalid message queue name"))
}

/// Decodes a queue name from the end of a request.
fn decode_name(bytes: &[u8]) -> Result<String, Error> {
    if bytes.len() > NAME_MAX {
        return Err(Error::new(ErrorCode::InvalidArgument, "message queue name is too long"));
    }
    String::from_utf8(bytes.to_vec())
        .map_err(|_| Error::new(ErrorCode::InvalidArgument, "message queue name is not UTF-8"))
}

//==================================================================================================
// Name Requests
//==================================================================================================

/// Request of `mq_open()`.
#[derive(Debug)]
pub struct MessageQueueOpenRequest {
    /// Flags of the call: the access mode, `O_CREAT`, `O_EXCL`, and `O_NONBLOCK`.
    pub oflag: c_int,
    /// Maximum number of messages of a queue that the call creates.
    pub max_messages: i64,
    /// Maximum size of the messages of a queue that the call creates, in bytes.
    pub message_size: i64,
    /// Name of the queue, without its leading slashes.
    pub name: String,
}

impl MessageQueueOpenRequest {
    /// Size of the fields that precede the name.
    const HEADER_SIZE: usize = mem::size_of::<c_int>() + 2 * mem::size_of::<i64>();

    /// Maximum size of the request.
    pub const MAX_SIZE: usize = Self::HEADER_SIZE + NAME_MAX;
}

impl MessageSerializer for MessageQueueOpenRequest {
    fn to_bytes(&self) -> Vec<u8> {
        let mut bytes: Vec<u8> = Vec::with_capacity(Self::HEADER_SIZE + self.name.len());
        bytes.extend_from_slice(&self.oflag.to_le_bytes());
        bytes.extend_from_slice(&self.max_messages.to_le_bytes());
        bytes.extend_from_slice(&self.message_size.to_le_bytes());
        bytes.extend_from_slice(self.name.as_bytes());
        bytes
    }
}

impl MessageDeserializer for MessageQueueOpenRequest {
    fn try_from_bytes(bytes: &[u8]) -> Result<Self, Error> {
        if bytes.len() < Self::HEADER_SIZE {
            return Err(Error::new(
                ErrorCode::InvalidArgument,
                "message queue request is too short",
            ));
        }
        let (oflag, rest): (&[u8], &[u8]) = bytes.split_at(mem::size_of::<c_int>());
        let (max_messages, rest): (&[u8], &[u8]) = rest.split_at(mem::size_of::<i64>());
        let (message_size, name): (&[u8], &[u8]) = rest.split_at(mem::size_of::<i64>());
        let invalid = |_| Error::new(ErrorCode::InvalidArgument, "invalid message queue request");
        Ok(Self {
            oflag: c_int::from_le_bytes(oflag.try_into().map_err(invalid)?),
            max_messages: i64::from_le_bytes(max_messages.try_into().map_err(invalid)?),
            message_size: i64::from_le_bytes(message_size.try_into().map_err(invalid)?),
            name: decode_name(name)?,
        })
    }
}

impl MessagePartitioner for MessageQueueOpenRequest {
    fn new_part(
        tid: ThreadIdentifier,
        total_parts: u16,
        part_number: u16,
        payload_size: u8,
        payload: [u8; SystemCallMessagePart::PAYLOAD_SIZE],
        destination: ProcessIdentifier,
        message_type: MessageType,
    ) -> Result<Message, Error> {
        SystemCallMessagePart::build_request(
            tid,
            SystemCallMessageKind::MessageQueueOpenRequestPart,
            total_parts,
            part_number,
            payload_size,
            payload,
            destination,
            message_type,
        )
    }
}

/// Request of `mq_unlink()`.
#[derive(Debug)]
pub struct MessageQueueUnlinkRequest {
    /// Name of the queue, without its leading slashes.
    pub name: String,
}

impl MessageQueueUnlinkRequest {
    /// Maximum size of the request.
    pub const MAX_SIZE: usize = NAME_MAX;
}

impl MessageSerializer for MessageQueueUnlinkRequest {
    fn to_bytes(&self) -> Vec<u8> {
        self.name.as_bytes().to_vec()
    }
}

impl MessageDeserializer for MessageQueueUnlinkRequest {
    fn try_from_bytes(bytes: &[u8]) -> Result<Self, Error> {
        Ok(Self {
            name: decode_name(bytes)?,
        })
    }
}

impl MessagePartitioner for MessageQueueUnlinkRequest {
    fn new_part(
        tid: ThreadIdentifier,
        total_parts: u16,
        part_number: u16,
        payload_size: u8,
        payload: [u8; SystemCallMessagePart::PAYLOAD_SIZE],
        destination: ProcessIdentifier,
        message_type: MessageType,
    ) -> Result<Message, Error> {
        SystemCallMessagePart::build_request(
            tid,
            SystemCallMessageKind::MessageQueueUnlinkRequestPart,
            total_parts,
            part_number,
            payload_size,
            payload,
            destination,
            message_type,
        )
    }
}

//==================================================================================================
// MessageQueueRequest
//==================================================================================================

/// Request on a message queue that the caller has open, or that cancels a waiting request.
#[derive(Debug)]
#[repr(C, packed)]
pub struct MessageQueueRequest {
    /// Descriptor of the queue in the caller.
    descriptor: mqd_t,
    /// Length of the message of `mq_send()`, or of the buffer of `mq_receive()`, in bytes.
    length: u32,
    /// Priority of the message of `mq_send()`.
    priority: u32,
    /// Flags that `mq_setattr()` sets.
    flags: c_int,
    /// Request that a cancellation targets, or queue whose deliveries a retry resumes.
    target: u64,
    _padding: [u8; Self::PADDING_SIZE],
}
::static_assert::assert_eq_size!(MessageQueueRequest, SystemCallMessage::PAYLOAD_SIZE);

impl MessageQueueRequest {
    const PADDING_SIZE: usize = SystemCallMessage::PAYLOAD_SIZE
        - mem::size_of::<mqd_t>()
        - 2 * mem::size_of::<u32>()
        - mem::size_of::<c_int>()
        - mem::size_of::<u64>();

    /// Deserializes a request.
    pub fn from_bytes(bytes: [u8; SystemCallMessage::PAYLOAD_SIZE]) -> Self {
        unsafe { mem::transmute(bytes) }
    }

    /// Returns the descriptor of the queue in the caller.
    pub fn descriptor(&self) -> mqd_t {
        self.descriptor
    }

    /// Returns the length of the message or of the buffer, in bytes.
    pub fn length(&self) -> u32 {
        self.length
    }

    /// Returns the priority of the message.
    pub fn priority(&self) -> u32 {
        self.priority
    }

    /// Returns the flags that `mq_setattr()` sets.
    pub fn flags(&self) -> c_int {
        self.flags
    }

    /// Returns the request that a cancellation targets.
    pub fn target(&self) -> RequestIdentifier {
        RequestIdentifier::from_raw(self.target as u32)
    }

    /// Returns the queue whose deliveries a retry resumes.
    pub fn queue(&self) -> u64 {
        self.target
    }

    fn into_bytes(self) -> [u8; SystemCallMessage::PAYLOAD_SIZE] {
        unsafe { mem::transmute(self) }
    }

    /// Creates a request on the queue of `descriptor`, with the `length`, `priority`, and `flags`
    /// that its kind uses.
    pub fn new(descriptor: mqd_t, length: u32, priority: u32, flags: c_int) -> Self {
        Self {
            descriptor,
            length,
            priority,
            flags,
            target: 0,
            _padding: [0; Self::PADDING_SIZE],
        }
    }

    /// Creates a request that targets the request that a cancellation withdraws, or the queue
    /// whose deliveries a retry resumes.
    pub fn targeting(target: u64) -> Self {
        Self {
            target,
            ..Self::new(-1, 0, 0, 0)
        }
    }

    /// Builds the message of kind `kind` that carries the request of thread `tid` to the VFS
    /// daemon.
    pub fn build(self, tid: ThreadIdentifier, kind: SystemCallMessageKind) -> Message {
        let message: SystemCallMessage = SystemCallMessage::new(kind, self.into_bytes());
        Message::new(
            MessageSender::new(ProcessIdentifier::from(i32::from(tid)), tid),
            MessageReceiver::new(crate::VFS_DESTINATION, ThreadIdentifier::NONE),
            crate::VFS_MESSAGE_TYPE,
            None,
            message.into_bytes(),
        )
    }
}

//==================================================================================================
// MessageQueueResponse
//==================================================================================================

/// Response to a request on a message queue. It carries the descriptor for `mq_open()`, the length
/// and the priority of the message for `mq_receive()`, the flags, the maximum number of messages,
/// the maximum message size, and the number of messages for `mq_getattr()` and `mq_setattr()`, and
/// whether the request was still waiting for a cancellation.
#[derive(Debug)]
#[repr(C, packed)]
pub struct MessageQueueResponse {
    values: [u32; 4],
    _padding: [u8; Self::PADDING_SIZE],
}
::static_assert::assert_eq_size!(MessageQueueResponse, SystemCallMessage::PAYLOAD_SIZE);

impl MessageQueueResponse {
    const PADDING_SIZE: usize = SystemCallMessage::PAYLOAD_SIZE - 4 * mem::size_of::<u32>();

    /// Deserializes a response.
    pub fn from_bytes(bytes: [u8; SystemCallMessage::PAYLOAD_SIZE]) -> Self {
        unsafe { mem::transmute(bytes) }
    }

    /// Returns the values that the response carries.
    pub fn values(&self) -> [u32; 4] {
        self.values
    }

    fn into_bytes(self) -> [u8; SystemCallMessage::PAYLOAD_SIZE] {
        unsafe { mem::transmute(self) }
    }

    /// Builds a response of kind `kind` to thread `tid`.
    pub fn build(tid: ThreadIdentifier, kind: SystemCallMessageKind, values: [u32; 4]) -> Message {
        let response: Self = Self {
            values,
            _padding: [0; Self::PADDING_SIZE],
        };
        let message: SystemCallMessage = SystemCallMessage::new(kind, response.into_bytes());
        Message::new(
            MessageSender::new(ProcessIdentifier::VFSD, ThreadIdentifier::NONE),
            MessageReceiver::new(ProcessIdentifier::from(i32::from(tid)), tid),
            MessageType::Ipc,
            None,
            message.into_bytes(),
        )
    }
}

//==================================================================================================
// Tests
//==================================================================================================

#[cfg(test)]
mod tests;
