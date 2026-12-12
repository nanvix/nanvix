// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Messages between the C library and the VFS daemon for named semaphores.
//!
//! `sem_open()` and `sem_unlink()` carry a name, so their requests are multi-part messages. The
//! other requests name a semaphore that the caller has open by the address of its `sem_t`, in a
//! [`SemaphoreRequest`]. Every response is a [`SemaphoreResponse`] or an error status.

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
};

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Checks the name of a named semaphore, and strips its leading slashes: `/sem`, `//sem`, and
/// `sem` name the same semaphore.
///
/// # Errors
///
/// - [`ErrorCode::InvalidArgument`]: Without its leading slashes, the name is empty, `.`, or `..`,
///   or contains a slash.
/// - [`ErrorCode::NameTooLong`]: Without its leading slashes, the name has more than `NAME_MAX`
///   bytes.
pub fn semaphore_name(name: &str) -> Result<&str, Error> {
    let name: &str = name.trim_start_matches('/');
    if name.is_empty() || name == "." || name == ".." || name.contains('/') {
        return Err(Error::new(ErrorCode::InvalidArgument, "invalid semaphore name"));
    }
    if name.len() > NAME_MAX {
        return Err(Error::new(ErrorCode::NameTooLong, "semaphore name is too long"));
    }
    Ok(name)
}

/// Decodes a semaphore name from the end of a request.
fn decode_name(bytes: &[u8]) -> Result<String, Error> {
    if bytes.len() > NAME_MAX {
        return Err(Error::new(ErrorCode::InvalidArgument, "semaphore name is too long"));
    }
    String::from_utf8(bytes.to_vec())
        .map_err(|_| Error::new(ErrorCode::InvalidArgument, "semaphore name is not UTF-8"))
}

//==================================================================================================
// Name Requests
//==================================================================================================

/// Request of `sem_open()`.
#[derive(Debug)]
pub struct SemaphoreOpenRequest {
    /// `O_CREAT` and `O_EXCL` flags of the call.
    pub oflag: c_int,
    /// Initial value of a semaphore that the call creates.
    pub value: u32,
    /// Address of the `sem_t` that the caller offers for the semaphore.
    pub address: u64,
    /// Name of the semaphore, without its leading slashes.
    pub name: String,
}

impl SemaphoreOpenRequest {
    /// Size of the fields that precede the name.
    const HEADER_SIZE: usize =
        mem::size_of::<c_int>() + mem::size_of::<u32>() + mem::size_of::<u64>();

    /// Maximum size of the request.
    pub const MAX_SIZE: usize = Self::HEADER_SIZE + NAME_MAX;
}

impl MessageSerializer for SemaphoreOpenRequest {
    fn to_bytes(&self) -> Vec<u8> {
        let mut bytes: Vec<u8> = Vec::with_capacity(Self::HEADER_SIZE + self.name.len());
        bytes.extend_from_slice(&self.oflag.to_le_bytes());
        bytes.extend_from_slice(&self.value.to_le_bytes());
        bytes.extend_from_slice(&self.address.to_le_bytes());
        bytes.extend_from_slice(self.name.as_bytes());
        bytes
    }
}

impl MessageDeserializer for SemaphoreOpenRequest {
    fn try_from_bytes(bytes: &[u8]) -> Result<Self, Error> {
        if bytes.len() < Self::HEADER_SIZE {
            return Err(Error::new(ErrorCode::InvalidArgument, "semaphore request is too short"));
        }
        let (oflag, rest): (&[u8], &[u8]) = bytes.split_at(mem::size_of::<c_int>());
        let (value, rest): (&[u8], &[u8]) = rest.split_at(mem::size_of::<u32>());
        let (address, name): (&[u8], &[u8]) = rest.split_at(mem::size_of::<u64>());
        let invalid = |_| Error::new(ErrorCode::InvalidArgument, "invalid semaphore request");
        Ok(Self {
            oflag: c_int::from_le_bytes(oflag.try_into().map_err(invalid)?),
            value: u32::from_le_bytes(value.try_into().map_err(invalid)?),
            address: u64::from_le_bytes(address.try_into().map_err(invalid)?),
            name: decode_name(name)?,
        })
    }
}

impl MessagePartitioner for SemaphoreOpenRequest {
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
            SystemCallMessageKind::SemaphoreOpenRequestPart,
            total_parts,
            part_number,
            payload_size,
            payload,
            destination,
            message_type,
        )
    }
}

/// Request of `sem_unlink()`.
#[derive(Debug)]
pub struct SemaphoreUnlinkRequest {
    /// Name of the semaphore, without its leading slashes.
    pub name: String,
}

impl SemaphoreUnlinkRequest {
    /// Maximum size of the request.
    pub const MAX_SIZE: usize = NAME_MAX;
}

impl MessageSerializer for SemaphoreUnlinkRequest {
    fn to_bytes(&self) -> Vec<u8> {
        self.name.as_bytes().to_vec()
    }
}

impl MessageDeserializer for SemaphoreUnlinkRequest {
    fn try_from_bytes(bytes: &[u8]) -> Result<Self, Error> {
        Ok(Self {
            name: decode_name(bytes)?,
        })
    }
}

impl MessagePartitioner for SemaphoreUnlinkRequest {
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
            SystemCallMessageKind::SemaphoreUnlinkRequestPart,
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
// SemaphoreRequest
//==================================================================================================

/// Request on a semaphore that the caller has open, or that cancels a wait.
#[derive(Debug)]
#[repr(C, packed)]
pub struct SemaphoreRequest {
    /// Address of the `sem_t` of the semaphore in the caller.
    address: u64,
    /// Identifier of the wait request that a `SemaphoreWaitCancelRequest` cancels.
    target: u32,
    _padding: [u8; Self::PADDING_SIZE],
}
::static_assert::assert_eq_size!(SemaphoreRequest, SystemCallMessage::PAYLOAD_SIZE);

impl SemaphoreRequest {
    const PADDING_SIZE: usize =
        SystemCallMessage::PAYLOAD_SIZE - mem::size_of::<u64>() - mem::size_of::<u32>();

    /// Deserializes a request.
    pub fn from_bytes(bytes: [u8; SystemCallMessage::PAYLOAD_SIZE]) -> Self {
        unsafe { mem::transmute(bytes) }
    }

    /// Returns the address of the `sem_t` of the semaphore in the caller.
    pub fn address(&self) -> u64 {
        self.address
    }

    /// Returns the identifier of the wait request that a cancellation targets.
    pub fn target(&self) -> RequestIdentifier {
        RequestIdentifier::from_raw(self.target)
    }

    fn into_bytes(self) -> [u8; SystemCallMessage::PAYLOAD_SIZE] {
        unsafe { mem::transmute(self) }
    }

    /// Builds a request of kind `kind` to the VFS daemon.
    pub fn build(
        tid: ThreadIdentifier,
        kind: SystemCallMessageKind,
        address: u64,
        target: RequestIdentifier,
    ) -> Message {
        let request: Self = Self {
            address,
            target: target.raw(),
            _padding: [0; Self::PADDING_SIZE],
        };
        let message: SystemCallMessage = SystemCallMessage::new(kind, request.into_bytes());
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
// SemaphoreResponse
//==================================================================================================

/// Response to a request on a named semaphore. It carries the address at which the caller has the
/// semaphore open for `sem_open()`, the value for `sem_getvalue()`, whether the caller released its
/// last reference for `sem_close()`, and whether the wait was still queued for a cancellation.
#[derive(Debug)]
#[repr(C, packed)]
pub struct SemaphoreResponse {
    value: u64,
    _padding: [u8; Self::PADDING_SIZE],
}
::static_assert::assert_eq_size!(SemaphoreResponse, SystemCallMessage::PAYLOAD_SIZE);

impl SemaphoreResponse {
    const PADDING_SIZE: usize = SystemCallMessage::PAYLOAD_SIZE - mem::size_of::<u64>();

    /// Deserializes a response.
    pub fn from_bytes(bytes: [u8; SystemCallMessage::PAYLOAD_SIZE]) -> Self {
        unsafe { mem::transmute(bytes) }
    }

    /// Returns the value that the response carries.
    pub fn value(&self) -> u64 {
        self.value
    }

    fn into_bytes(self) -> [u8; SystemCallMessage::PAYLOAD_SIZE] {
        unsafe { mem::transmute(self) }
    }

    /// Builds a response of kind `kind` to thread `tid`.
    pub fn build(tid: ThreadIdentifier, kind: SystemCallMessageKind, value: u64) -> Message {
        let response: Self = Self {
            value,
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
