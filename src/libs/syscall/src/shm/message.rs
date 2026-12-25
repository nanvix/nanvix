// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Messages between the C library and the VFS daemon for shared-memory objects.
//!
//! `shm_open()` and `shm_unlink()` carry a name, so their requests are multi-part messages. `mmap()`
//! of a shared-memory descriptor asks the daemon for the memory object of the descriptor, and for
//! the right to map it, in a [`SharedMemoryMapRequest`]. Every response is a
//! [`SharedMemoryResponse`] or an error status.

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
    },
    pm::{
        ProcessIdentifier,
        ThreadIdentifier,
    },
};
use ::sysapi::{
    ffi::c_int,
    limits::NAME_MAX,
    sys_types::mode_t,
};

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Checks the name of a shared-memory object, which follows the rules of the names of named
/// semaphores (see [`semaphore_name()`]) and, as a C string, holds no NUL byte, and strips its
/// leading slashes.
///
/// # Errors
///
/// - [`ErrorCode::InvalidArgument`]: The name holds a NUL byte, or, without its leading slashes,
///   it is empty, `.`, or `..`, or contains a slash.
/// - [`ErrorCode::NameTooLong`]: Without its leading slashes, the name has more than `NAME_MAX`
///   bytes.
pub fn object_name(name: &str) -> Result<&str, Error> {
    // Only a raw request can carry such a name, which `shm_unlink()` could never remove.
    if name.contains('\0') {
        return Err(Error::new(ErrorCode::InvalidArgument, "invalid shared-memory object name"));
    }
    semaphore_name(name)
        .map_err(|error| Error::new(error.code, "invalid shared-memory object name"))
}

/// Decodes an object name from the end of a request.
fn decode_name(bytes: &[u8]) -> Result<String, Error> {
    if bytes.len() > NAME_MAX {
        return Err(Error::new(
            ErrorCode::InvalidArgument,
            "shared-memory object name is too long",
        ));
    }
    String::from_utf8(bytes.to_vec()).map_err(|_| {
        Error::new(ErrorCode::InvalidArgument, "shared-memory object name is not UTF-8")
    })
}

//==================================================================================================
// Name Requests
//==================================================================================================

/// Request of `shm_open()`.
#[derive(Debug)]
pub struct SharedMemoryOpenRequest {
    /// Flags of the call: the access mode, `O_CREAT`, `O_EXCL`, and `O_TRUNC`.
    pub oflag: c_int,
    /// Permission bits of an object that the call creates.
    pub mode: mode_t,
    /// Name of the object, without its leading slashes.
    pub name: String,
}

impl SharedMemoryOpenRequest {
    /// Size of the fields that precede the name.
    const HEADER_SIZE: usize = mem::size_of::<c_int>() + mem::size_of::<mode_t>();

    /// Maximum size of the request.
    pub const MAX_SIZE: usize = Self::HEADER_SIZE + NAME_MAX;
}

impl MessageSerializer for SharedMemoryOpenRequest {
    fn to_bytes(&self) -> Vec<u8> {
        let mut bytes: Vec<u8> = Vec::with_capacity(Self::HEADER_SIZE + self.name.len());
        bytes.extend_from_slice(&self.oflag.to_le_bytes());
        bytes.extend_from_slice(&self.mode.to_le_bytes());
        bytes.extend_from_slice(self.name.as_bytes());
        bytes
    }
}

impl MessageDeserializer for SharedMemoryOpenRequest {
    fn try_from_bytes(bytes: &[u8]) -> Result<Self, Error> {
        if bytes.len() < Self::HEADER_SIZE {
            return Err(Error::new(
                ErrorCode::InvalidArgument,
                "shared-memory request is too short",
            ));
        }
        let (oflag, rest): (&[u8], &[u8]) = bytes.split_at(mem::size_of::<c_int>());
        let (mode, name): (&[u8], &[u8]) = rest.split_at(mem::size_of::<mode_t>());
        let invalid = |_| Error::new(ErrorCode::InvalidArgument, "invalid shared-memory request");
        Ok(Self {
            oflag: c_int::from_le_bytes(oflag.try_into().map_err(invalid)?),
            mode: mode_t::from_le_bytes(mode.try_into().map_err(invalid)?),
            name: decode_name(name)?,
        })
    }
}

impl MessagePartitioner for SharedMemoryOpenRequest {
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
            SystemCallMessageKind::SharedMemoryOpenRequestPart,
            total_parts,
            part_number,
            payload_size,
            payload,
            destination,
            message_type,
        )
    }
}

/// Request of `shm_unlink()`.
#[derive(Debug)]
pub struct SharedMemoryUnlinkRequest {
    /// Name of the object, without its leading slashes.
    pub name: String,
}

impl SharedMemoryUnlinkRequest {
    /// Maximum size of the request.
    pub const MAX_SIZE: usize = NAME_MAX;
}

impl MessageSerializer for SharedMemoryUnlinkRequest {
    fn to_bytes(&self) -> Vec<u8> {
        self.name.as_bytes().to_vec()
    }
}

impl MessageDeserializer for SharedMemoryUnlinkRequest {
    fn try_from_bytes(bytes: &[u8]) -> Result<Self, Error> {
        Ok(Self {
            name: decode_name(bytes)?,
        })
    }
}

impl MessagePartitioner for SharedMemoryUnlinkRequest {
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
            SystemCallMessageKind::SharedMemoryUnlinkRequestPart,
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
// SharedMemoryMapRequest
//==================================================================================================

/// Request of `mmap()` for the memory object of a shared-memory descriptor of the caller, which
/// the daemon grants the caller the right to map: writable if the descriptor is open for writing,
/// and read-only otherwise.
#[derive(Debug)]
#[repr(C, packed)]
pub struct SharedMemoryMapRequest {
    /// Descriptor of the object.
    fd: c_int,
    _padding: [u8; Self::PADDING_SIZE],
}
::static_assert::assert_eq_size!(SharedMemoryMapRequest, SystemCallMessage::PAYLOAD_SIZE);

impl SharedMemoryMapRequest {
    const PADDING_SIZE: usize = SystemCallMessage::PAYLOAD_SIZE - mem::size_of::<c_int>();

    /// Deserializes a request.
    pub fn from_bytes(bytes: [u8; SystemCallMessage::PAYLOAD_SIZE]) -> Self {
        // SAFETY: every field is an integer or a byte array, so every bit pattern is valid.
        unsafe { mem::transmute(bytes) }
    }

    /// Returns the descriptor of the object.
    pub fn fd(&self) -> c_int {
        self.fd
    }

    fn into_bytes(self) -> [u8; SystemCallMessage::PAYLOAD_SIZE] {
        // SAFETY: the request is plain data of the size of the payload.
        unsafe { mem::transmute(self) }
    }

    /// Builds a request to the VFS daemon for descriptor `fd`.
    pub fn build(tid: ThreadIdentifier, fd: c_int) -> Message {
        let request: Self = Self {
            fd,
            _padding: [0; Self::PADDING_SIZE],
        };
        let kind: SystemCallMessageKind = SystemCallMessageKind::SharedMemoryMapRequest;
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
// SharedMemoryResponse
//==================================================================================================

/// Response to a request on shared-memory objects. For `shm_open()`, it carries the descriptor, and
/// the generation of the descriptor table of the caller that allocating it made, so that the C
/// library stamps its cache entry, as for `open()`. For `mmap()`, it carries the memory object of
/// the descriptor, and whether the descriptor is open for writing, which the C library enforces:
/// the kernel enforces only the grant of the caller, which never narrows, so another descriptor may
/// have made it writable.
#[derive(Debug)]
#[repr(C, packed)]
pub struct SharedMemoryResponse {
    value: u64,
    epoch: u64,
    writable: u8,
    _padding: [u8; Self::PADDING_SIZE],
}
::static_assert::assert_eq_size!(SharedMemoryResponse, SystemCallMessage::PAYLOAD_SIZE);

impl SharedMemoryResponse {
    const PADDING_SIZE: usize =
        SystemCallMessage::PAYLOAD_SIZE - 2 * mem::size_of::<u64>() - mem::size_of::<u8>();

    /// Deserializes a response.
    pub fn from_bytes(bytes: [u8; SystemCallMessage::PAYLOAD_SIZE]) -> Self {
        // SAFETY: every field is an integer or a byte array, so every bit pattern is valid, which
        // is why `writable` is a byte rather than a `bool`.
        unsafe { mem::transmute(bytes) }
    }

    /// Returns the descriptor or the memory object that the response carries.
    pub fn value(&self) -> u64 {
        self.value
    }

    /// Returns the generation of the descriptor table of the caller that `shm_open()` made.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Returns whether the descriptor of a request of `mmap()` is open for writing, so that the
    /// caller may map the memory object shared and writable through it.
    pub fn writable(&self) -> bool {
        self.writable != 0
    }

    fn into_bytes(self) -> [u8; SystemCallMessage::PAYLOAD_SIZE] {
        // SAFETY: the response is plain data of the size of the payload.
        unsafe { mem::transmute(self) }
    }

    /// Builds a response of kind `kind` to thread `tid`.
    pub fn build(
        tid: ThreadIdentifier,
        kind: SystemCallMessageKind,
        value: u64,
        epoch: u64,
        writable: bool,
    ) -> Message {
        let response: Self = Self {
            value,
            epoch,
            writable: u8::from(writable),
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
