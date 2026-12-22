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
use ::sysapi::ffi::c_short;

//==================================================================================================
// Structures
//==================================================================================================

/// Request for a socket readiness snapshot, or for a wait until the socket is ready.
#[derive(Debug)]
#[repr(C, packed)]
pub struct PollSocketRequest {
    sockfd: i32,
    events: c_short,
    /// Whether networkd answers only once one of the events can complete.
    wait: u8,
    _padding: [u8; Self::PADDING_SIZE],
}
::static_assert::assert_eq_size!(PollSocketRequest, SystemCallMessage::PAYLOAD_SIZE);

impl PollSocketRequest {
    const PADDING_SIZE: usize = SystemCallMessage::PAYLOAD_SIZE
        - mem::size_of::<i32>()
        - mem::size_of::<c_short>()
        - mem::size_of::<u8>();

    /// Creates a socket poll request.
    pub fn new(sockfd: i32, events: c_short) -> Self {
        Self {
            sockfd,
            events,
            wait: 0,
            _padding: [0; Self::PADDING_SIZE],
        }
    }

    /// Deserializes a socket poll request.
    pub fn from_bytes(bytes: [u8; SystemCallMessage::PAYLOAD_SIZE]) -> Self {
        unsafe { mem::transmute(bytes) }
    }

    /// Returns the networkd socket descriptor.
    pub fn sockfd(&self) -> i32 {
        self.sockfd
    }

    /// Returns the requested events.
    pub fn events(&self) -> c_short {
        self.events
    }

    /// Returns whether networkd answers only once one of the requested events can complete.
    pub fn waits(&self) -> bool {
        self.wait != 0
    }

    fn into_bytes(self) -> [u8; SystemCallMessage::PAYLOAD_SIZE] {
        unsafe { mem::transmute(self) }
    }

    /// Builds a socket poll request message.
    pub fn build(tid: ThreadIdentifier, sockfd: i32, events: c_short) -> Message {
        Self::new(sockfd, events).into_message(tid)
    }

    /// Builds a socket poll request message that networkd answers only once one of `events` can
    /// complete, or on an error or a hang-up, unless the caller cancels it (`SocketCancelRequest`).
    pub fn build_waiting(tid: ThreadIdentifier, sockfd: i32, events: c_short) -> Message {
        Self {
            wait: 1,
            ..Self::new(sockfd, events)
        }
        .into_message(tid)
    }

    /// Builds the message of the request, from the calling thread `tid`.
    fn into_message(self, tid: ThreadIdentifier) -> Message {
        let message: SystemCallMessage =
            SystemCallMessage::new(SystemCallMessageKind::PollSocketRequest, self.into_bytes());
        Message::new(
            MessageSender::new(ProcessIdentifier::from(i32::from(tid)), tid),
            MessageReceiver::new(crate::NETWORK_DESTINATION, ThreadIdentifier::NONE),
            MessageType::Ikc,
            None,
            message.into_bytes(),
        )
    }
}

/// Response to a non-blocking socket readiness snapshot.
#[derive(Debug)]
#[repr(C, packed)]
pub struct PollSocketResponse {
    revents: c_short,
    _padding: [u8; Self::PADDING_SIZE],
}
::static_assert::assert_eq_size!(PollSocketResponse, SystemCallMessage::PAYLOAD_SIZE);

impl PollSocketResponse {
    const PADDING_SIZE: usize = SystemCallMessage::PAYLOAD_SIZE - mem::size_of::<c_short>();

    /// Creates a socket poll response.
    pub fn new(revents: c_short) -> Self {
        Self {
            revents,
            _padding: [0; Self::PADDING_SIZE],
        }
    }

    /// Deserializes a socket poll response.
    pub fn from_bytes(bytes: [u8; SystemCallMessage::PAYLOAD_SIZE]) -> Self {
        unsafe { mem::transmute(bytes) }
    }

    /// Returns the reported events.
    pub fn revents(&self) -> c_short {
        self.revents
    }

    fn into_bytes(self) -> [u8; SystemCallMessage::PAYLOAD_SIZE] {
        unsafe { mem::transmute(self) }
    }

    /// Builds a socket poll response message.
    pub fn build(tid: ThreadIdentifier, revents: c_short) -> Message {
        let response: Self = Self::new(revents);
        let message: SystemCallMessage = SystemCallMessage::new(
            SystemCallMessageKind::PollSocketResponse,
            response.into_bytes(),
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

//==================================================================================================
// Tests
//==================================================================================================

#[cfg(test)]
mod tests;
