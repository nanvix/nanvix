// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Messages of the `statvfs()` and `fstatvfs()` system calls.
//!
//! The statistics travel with 64-bit fields on every target (see [`FileSystemStatistics`]).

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
    },
    pm::{
        ProcessIdentifier,
        ThreadIdentifier,
    },
};
use ::sysapi::{
    limits::PATH_MAX,
    sys_statvfs::FileSystemStatistics,
};

//==================================================================================================
// FileSystemStatRequest
//==================================================================================================

/// Request message of the `fstatvfs()` system call.
#[derive(Debug)]
pub struct FileSystemStatRequest {
    /// File descriptor.
    pub fd: i32,
}

impl FileSystemStatRequest {
    /// Size of the file descriptor field.
    const SIZE_OF_FD: usize = mem::size_of::<i32>();

    /// Creates a request message from the payload of a system call message.
    pub fn from_bytes(bytes: [u8; SystemCallMessage::PAYLOAD_SIZE]) -> Self {
        let mut fd: [u8; Self::SIZE_OF_FD] = [0; Self::SIZE_OF_FD];
        fd.copy_from_slice(&bytes[..Self::SIZE_OF_FD]);
        Self {
            fd: i32::from_le_bytes(fd),
        }
    }

    /// Builds the request of thread `tid` for the file system of the file that `fd` is open on.
    pub fn build(
        tid: ThreadIdentifier,
        fd: i32,
        destination: ProcessIdentifier,
        message_type: MessageType,
    ) -> Message {
        let mut payload: [u8; SystemCallMessage::PAYLOAD_SIZE] =
            [0; SystemCallMessage::PAYLOAD_SIZE];
        payload[..Self::SIZE_OF_FD].copy_from_slice(&fd.to_le_bytes());
        let message: SystemCallMessage =
            SystemCallMessage::new(SystemCallMessageKind::FileSystemStatRequest, payload);
        Message::new(
            MessageSender::new(ProcessIdentifier::from(i32::from(tid)), tid),
            MessageReceiver::new(destination, ThreadIdentifier::NONE),
            message_type,
            None,
            message.into_bytes(),
        )
    }
}

//==================================================================================================
// FileSystemStatAtRequest
//==================================================================================================

/// Request message of the `statvfs()` system call, which spans several message parts.
#[derive(Debug)]
pub struct FileSystemStatAtRequest {
    /// Directory file descriptor that a relative path is resolved against.
    pub dirfd: i32,
    /// Path of a file of the file system.
    pub path: String,
}

impl FileSystemStatAtRequest {
    /// Size of the directory file descriptor field.
    const SIZE_OF_DIRFD: usize = mem::size_of::<i32>();
    /// Size of the path length field.
    const SIZE_OF_PATH_LENGTH: usize = mem::size_of::<u32>();
    /// Offset of the path field.
    const OFFSET_OF_PATH: usize = Self::SIZE_OF_DIRFD + Self::SIZE_OF_PATH_LENGTH;
    /// Maximum size of the message.
    pub const MAX_SIZE: usize = Self::OFFSET_OF_PATH + PATH_MAX;

    /// Creates a request message.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::NameTooLong`] if `path` is longer than [`PATH_MAX`].
    pub fn new(dirfd: i32, path: String) -> Result<Self, Error> {
        if path.len() > PATH_MAX {
            return Err(Error::new(ErrorCode::NameTooLong, "path too long"));
        }
        Ok(Self { dirfd, path })
    }
}

impl MessageSerializer for FileSystemStatAtRequest {
    fn to_bytes(&self) -> Vec<u8> {
        let mut bytes: Vec<u8> = Vec::with_capacity(Self::OFFSET_OF_PATH + self.path.len());
        bytes.extend_from_slice(&self.dirfd.to_le_bytes());
        bytes.extend_from_slice(&(self.path.len() as u32).to_le_bytes());
        bytes.extend_from_slice(self.path.as_bytes());
        bytes
    }
}

impl MessageDeserializer for FileSystemStatAtRequest {
    fn try_from_bytes(bytes: &[u8]) -> Result<Self, Error> {
        let invalid = |reason: &'static str| Error::new(ErrorCode::InvalidMessage, reason);
        if bytes.len() > Self::MAX_SIZE {
            return Err(invalid("message too long"));
        }
        let (dirfd, bytes): (&[u8; Self::SIZE_OF_DIRFD], &[u8]) = bytes
            .split_first_chunk()
            .ok_or_else(|| invalid("message too short"))?;
        let (length, path): (&[u8; Self::SIZE_OF_PATH_LENGTH], &[u8]) =
            bytes
                .split_first_chunk()
                .ok_or_else(|| invalid("message too short"))?;
        if path.len() != u32::from_le_bytes(*length) as usize {
            return Err(invalid("invalid path length"));
        }
        let path: String = String::from_utf8(path.to_vec()).map_err(|_| invalid("invalid path"))?;
        Ok(Self {
            dirfd: i32::from_le_bytes(*dirfd),
            path,
        })
    }
}

impl MessagePartitioner for FileSystemStatAtRequest {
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
            SystemCallMessageKind::FileSystemStatAtRequestPart,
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
// FileSystemStatResponse
//==================================================================================================

/// Response message of the `statvfs()` and `fstatvfs()` system calls, which spans several message
/// parts.
#[derive(Debug)]
pub struct FileSystemStatResponse {
    /// Statistics of the file system.
    pub stats: FileSystemStatistics,
}

impl FileSystemStatResponse {
    /// Creates a response message.
    pub fn new(stats: FileSystemStatistics) -> Self {
        Self { stats }
    }
}

impl MessageSerializer for FileSystemStatResponse {
    fn to_bytes(&self) -> Vec<u8> {
        self.stats.to_bytes().to_vec()
    }
}

impl MessageDeserializer for FileSystemStatResponse {
    fn try_from_bytes(bytes: &[u8]) -> Result<Self, Error> {
        let bytes: &[u8; FileSystemStatistics::SIZE] = bytes
            .try_into()
            .map_err(|_| Error::new(ErrorCode::InvalidMessage, "invalid statistics size"))?;
        Ok(Self::new(FileSystemStatistics::from_bytes(bytes)))
    }
}

impl MessagePartitioner for FileSystemStatResponse {
    fn new_part(
        tid: ThreadIdentifier,
        total_parts: u16,
        part_number: u16,
        payload_size: u8,
        payload: [u8; SystemCallMessagePart::PAYLOAD_SIZE],
        source: ProcessIdentifier,
        message_type: MessageType,
    ) -> Result<Message, Error> {
        SystemCallMessagePart::build_response(
            tid,
            SystemCallMessageKind::FileSystemStatResponsePart,
            total_parts,
            part_number,
            payload_size,
            payload,
            source,
            message_type,
        )
    }
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(test)]
mod tests;
