// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Messages between the C library and the VFS daemon for the record locks of `fcntl()`.
//!
//! A [`RecordLockRequest`] carries the descriptor, the command (`F_GETLK`, `F_SETLK`, or
//! `F_SETLKW`), and the `struct flock` of a call, or the request that a `RecordLockCancelRequest`
//! withdraws. The range of the lock starts from the start of the file (`SEEK_SET`) or from the
//! offset of the descriptor (`SEEK_CUR`): the C library turns a range from the end of the file into
//! one from its start. The daemon answers a request that may wait (see
//! [`RecordLockRequest::waits()`]) once it completes, and every other request at once. Every
//! response is a [`RecordLockResponse`] or an error status.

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
    fcntl::{
        file_control_request::F_SETLKW,
        file_lock_type::{
            F_RDLCK,
            F_WRLCK,
        },
        flock,
    },
    ffi::{
        c_int,
        c_short,
    },
    sys_types::{
        off_t,
        pid_t,
    },
    unistd::file_seek::SEEK_SET,
};

//==================================================================================================
// Constants
//==================================================================================================

/// Origin of the ranges of the locks that responses report, which start from the start of the file.
// `SEEK_SET` is zero, which a `c_short` holds.
const FROM_START: c_short = SEEK_SET as c_short;

//==================================================================================================
// RecordLockRequest
//==================================================================================================

/// Request of a record lock command of `fcntl()`, or the cancellation of one.
#[derive(Debug)]
#[repr(C, packed)]
pub struct RecordLockRequest {
    /// Descriptor of the file.
    fd: c_int,
    /// Command: `F_GETLK`, `F_SETLK`, or `F_SETLKW`.
    command: c_int,
    /// Type of the lock (`l_type`).
    kind: c_short,
    /// Origin of the range of the lock (`l_whence`): `SEEK_SET` or `SEEK_CUR`.
    whence: c_short,
    /// Offset of the range from its origin (`l_start`).
    start: off_t,
    /// Length of the range (`l_len`).
    len: off_t,
    /// Identifier of the request that a `RecordLockCancelRequest` withdraws.
    target: u32,
    _padding: [u8; Self::PADDING_SIZE],
}
::static_assert::assert_eq_size!(RecordLockRequest, SystemCallMessage::PAYLOAD_SIZE);

impl RecordLockRequest {
    const PADDING_SIZE: usize = SystemCallMessage::PAYLOAD_SIZE
        - 2 * mem::size_of::<c_int>()
        - 2 * mem::size_of::<c_short>()
        - 2 * mem::size_of::<off_t>()
        - mem::size_of::<u32>();

    /// Returns whether a request of command `command` for a lock of type `kind` may wait for its
    /// lock: whether it sets a read or a write lock with `F_SETLKW`.
    pub fn waits(command: c_int, kind: c_short) -> bool {
        command == F_SETLKW && (kind == F_RDLCK || kind == F_WRLCK)
    }

    /// Deserializes a request.
    pub fn from_bytes(bytes: [u8; SystemCallMessage::PAYLOAD_SIZE]) -> Self {
        unsafe { mem::transmute(bytes) }
    }

    /// Returns the descriptor of the file.
    pub fn fd(&self) -> c_int {
        self.fd
    }

    /// Returns the command.
    pub fn command(&self) -> c_int {
        self.command
    }

    /// Returns the lock of the request, without the process that `l_pid` names.
    pub fn lock(&self) -> flock {
        flock {
            l_type: self.kind,
            l_whence: self.whence,
            l_start: self.start,
            l_len: self.len,
            l_pid: 0,
        }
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
        command: c_int,
        lock: &flock,
        target: RequestIdentifier,
    ) -> Message {
        let request: Self = Self {
            fd,
            command,
            kind: lock.l_type,
            whence: lock.l_whence,
            start: lock.l_start,
            len: lock.l_len,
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
// RecordLockResponse
//==================================================================================================

/// Response to a record lock command of `fcntl()`, which carries the lock that `F_GETLK` reports,
/// or to a cancellation, which carries whether the request still waited.
#[derive(Debug)]
#[repr(C, packed)]
pub struct RecordLockResponse {
    /// Whether a cancelled request still waited.
    waited: u32,
    /// Type of the reported lock (`l_type`), `F_UNLCK` if there is none.
    kind: c_short,
    /// Offset of the first byte of the reported lock.
    start: off_t,
    /// Length of the reported lock, zero if it extends to the end of the file.
    len: off_t,
    /// Process that holds the reported lock.
    pid: pid_t,
    _padding: [u8; Self::PADDING_SIZE],
}
::static_assert::assert_eq_size!(RecordLockResponse, SystemCallMessage::PAYLOAD_SIZE);

impl RecordLockResponse {
    const PADDING_SIZE: usize = SystemCallMessage::PAYLOAD_SIZE
        - mem::size_of::<u32>()
        - mem::size_of::<c_short>()
        - 2 * mem::size_of::<off_t>()
        - mem::size_of::<pid_t>();

    /// Deserializes a response.
    pub fn from_bytes(bytes: [u8; SystemCallMessage::PAYLOAD_SIZE]) -> Self {
        unsafe { mem::transmute(bytes) }
    }

    /// Returns whether the request that a cancellation withdrew still waited.
    pub fn waited(&self) -> bool {
        self.waited != 0
    }

    /// Returns the lock that the response reports, whose range starts from the start of the file.
    pub fn lock(&self) -> flock {
        flock {
            l_type: self.kind,
            l_whence: FROM_START,
            l_start: self.start,
            l_len: self.len,
            l_pid: self.pid,
        }
    }

    fn into_bytes(self) -> [u8; SystemCallMessage::PAYLOAD_SIZE] {
        unsafe { mem::transmute(self) }
    }

    /// Builds a response of kind `kind` to thread `tid`, which reports `lock`, whose range starts
    /// from the start of the file, and tells whether a cancelled request still `waited`.
    pub fn build(
        tid: ThreadIdentifier,
        kind: SystemCallMessageKind,
        waited: bool,
        lock: &flock,
    ) -> Message {
        let response: Self = Self {
            waited: u32::from(waited),
            kind: lock.l_type,
            start: lock.l_start,
            len: lock.l_len,
            pid: lock.l_pid,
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
