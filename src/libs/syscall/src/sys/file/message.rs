// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Messages between the C library and the VFS daemon for `flock()`.
//!
//! A [`FileLockRequest`] carries the descriptor and the operation of a `flock()` call, or the
//! request that a `FileLockCancelRequest` withdraws. The daemon answers a request that may wait
//! (see [`FileLockRequest::waits()`]) once it completes, and every other request at once. Every
//! response is a [`FileLockResponse`] or an error status.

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
        RequestIdentifier,
    },
    pm::{
        ProcessIdentifier,
        ThreadIdentifier,
    },
};
use ::sysapi::{
    ffi::c_int,
    sys_file::{
        LOCK_EX,
        LOCK_NB,
        LOCK_SH,
    },
};

//==================================================================================================
// FileLockRequest
//==================================================================================================

/// Request of `flock()`, or the cancellation of one.
#[derive(Debug)]
#[repr(C, packed)]
pub struct FileLockRequest {
    /// Descriptor to lock.
    fd: c_int,
    /// Operation: `LOCK_SH`, `LOCK_EX`, or `LOCK_UN`, with `LOCK_NB` or not.
    operation: c_int,
    /// Identifier of the request that a `FileLockCancelRequest` withdraws.
    target: u32,
    _padding: [u8; Self::PADDING_SIZE],
}
::static_assert::assert_eq_size!(FileLockRequest, SystemCallMessage::PAYLOAD_SIZE);

impl FileLockRequest {
    const PADDING_SIZE: usize =
        SystemCallMessage::PAYLOAD_SIZE - 2 * mem::size_of::<c_int>() - mem::size_of::<u32>();

    /// Returns whether a request with operation `operation` may wait for its lock: whether it
    /// requests a lock without `LOCK_NB`.
    pub fn waits(operation: c_int) -> bool {
        (operation & LOCK_NB) == 0 && (operation & (LOCK_SH | LOCK_EX)) != 0
    }

    /// Deserializes a request.
    pub fn from_bytes(bytes: [u8; SystemCallMessage::PAYLOAD_SIZE]) -> Self {
        unsafe { mem::transmute(bytes) }
    }

    /// Returns the descriptor to lock.
    pub fn fd(&self) -> c_int {
        self.fd
    }

    /// Returns the operation.
    pub fn operation(&self) -> c_int {
        self.operation
    }

    /// Returns the identifier of the request that a cancellation withdraws.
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
        fd: c_int,
        operation: c_int,
        target: RequestIdentifier,
    ) -> Message {
        let request: Self = Self {
            fd,
            operation,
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
// FileLockResponse
//==================================================================================================

/// Response to a request of `flock()`, or to a cancellation, which carries whether the request
/// still waited.
#[derive(Debug)]
#[repr(C, packed)]
pub struct FileLockResponse {
    value: u32,
    _padding: [u8; Self::PADDING_SIZE],
}
::static_assert::assert_eq_size!(FileLockResponse, SystemCallMessage::PAYLOAD_SIZE);

impl FileLockResponse {
    const PADDING_SIZE: usize = SystemCallMessage::PAYLOAD_SIZE - mem::size_of::<u32>();

    /// Deserializes a response.
    pub fn from_bytes(bytes: [u8; SystemCallMessage::PAYLOAD_SIZE]) -> Self {
        unsafe { mem::transmute(bytes) }
    }

    /// Returns the value that the response carries.
    pub fn value(&self) -> u32 {
        self.value
    }

    fn into_bytes(self) -> [u8; SystemCallMessage::PAYLOAD_SIZE] {
        unsafe { mem::transmute(self) }
    }

    /// Builds a response of kind `kind` to thread `tid`.
    pub fn build(tid: ThreadIdentifier, kind: SystemCallMessageKind, value: u32) -> Message {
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
