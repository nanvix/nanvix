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
    mem,
    time::Duration,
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
use ::sysapi::ffi::c_short;

//==================================================================================================
// Structures
//==================================================================================================

/// Time that a receive may still wait for data, over all the polls with which it waits.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WaitBudget {
    /// The receive did not wait yet: networkd reads the receive timeout of the socket.
    Initial,
    /// The receive may still wait for this long, or for as long as it needs if `None`.
    Left(Option<Duration>),
}

/// Request for a socket readiness snapshot, or for a wait until the socket is ready.
#[derive(Debug)]
#[repr(C, packed)]
pub struct PollSocketRequest {
    sockfd: i32,
    events: c_short,
    /// Whether networkd answers only once one of the events can complete.
    wait: u8,
    /// Whether the receive that waits with the poll waited before, and may still wait for `left`.
    continues: u8,
    /// Time, in microseconds, that the receive may still wait, `u64::MAX` for no limit.
    left: u64,
    _padding: [u8; Self::PADDING_SIZE],
}
::static_assert::assert_eq_size!(PollSocketRequest, SystemCallMessage::PAYLOAD_SIZE);

impl PollSocketRequest {
    const PADDING_SIZE: usize = SystemCallMessage::PAYLOAD_SIZE
        - mem::size_of::<i32>()
        - mem::size_of::<c_short>()
        - 2 * mem::size_of::<u8>()
        - mem::size_of::<u64>();

    /// Creates a socket poll request.
    pub fn new(sockfd: i32, events: c_short) -> Self {
        Self {
            sockfd,
            events,
            wait: 0,
            continues: 0,
            left: 0,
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

    /// Returns what the receive that waits with the poll may still wait.
    pub fn budget(&self) -> WaitBudget {
        match self.continues {
            0 => WaitBudget::Initial,
            _ => WaitBudget::Left(from_micros(self.left)),
        }
    }

    fn into_bytes(self) -> [u8; SystemCallMessage::PAYLOAD_SIZE] {
        unsafe { mem::transmute(self) }
    }

    /// Builds a socket poll request message.
    pub fn build(tid: ThreadIdentifier, sockfd: i32, events: c_short) -> Message {
        Self::new(sockfd, events).into_message(tid)
    }

    /// Builds a socket poll request message that networkd answers only once one of `events` can
    /// complete, or on an error or a hang-up, unless the caller cancels it (`SocketCancelRequest`),
    /// or the receive that waits with the poll used up its `budget`.
    pub fn build_waiting(
        tid: ThreadIdentifier,
        sockfd: i32,
        events: c_short,
        budget: WaitBudget,
    ) -> Message {
        Self::waiting(sockfd, events, budget).into_message(tid)
    }

    /// Creates a socket poll request that waits, for a receive that may still wait for `budget`.
    fn waiting(sockfd: i32, events: c_short, budget: WaitBudget) -> Self {
        let (continues, left): (u8, Option<Duration>) = match budget {
            WaitBudget::Initial => (0, None),
            WaitBudget::Left(left) => (1, left),
        };
        Self {
            wait: 1,
            continues,
            left: to_micros(left),
            ..Self::new(sockfd, events)
        }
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

/// Response to a socket poll.
#[derive(Debug)]
#[repr(C, packed)]
pub struct PollSocketResponse {
    revents: c_short,
    /// Time, in microseconds, that the receive which waited with the poll may still wait,
    /// `u64::MAX` for no limit.
    left: u64,
    _padding: [u8; Self::PADDING_SIZE],
}
::static_assert::assert_eq_size!(PollSocketResponse, SystemCallMessage::PAYLOAD_SIZE);

impl PollSocketResponse {
    const PADDING_SIZE: usize =
        SystemCallMessage::PAYLOAD_SIZE - mem::size_of::<c_short>() - mem::size_of::<u64>();

    /// Creates a socket poll response, which reports `revents`, and the time `left` that the
    /// receive which waited with the poll may still wait, if limited.
    pub fn new(revents: c_short, left: Option<Duration>) -> Self {
        Self {
            revents,
            left: to_micros(left),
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

    /// Returns the time that the receive which waited with the poll may still wait, if limited:
    /// what its earlier waits left of the receive timeout that its first wait read, less the time
    /// of this one. A receive that waits again carries it with its next poll (see
    /// [`WaitBudget::Left`]).
    pub fn left(&self) -> Option<Duration> {
        from_micros(self.left)
    }

    fn into_bytes(self) -> [u8; SystemCallMessage::PAYLOAD_SIZE] {
        unsafe { mem::transmute(self) }
    }

    /// Builds a socket poll response message (see [`PollSocketResponse::new`]).
    pub fn build(tid: ThreadIdentifier, revents: c_short, left: Option<Duration>) -> Message {
        let response: Self = Self::new(revents, left);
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
// Private Functions
//==================================================================================================

/// Converts `duration` to microseconds, or to `u64::MAX`, for no limit, if it is `None` or longer.
fn to_micros(duration: Option<Duration>) -> u64 {
    duration.map_or(u64::MAX, |duration| u64::try_from(duration.as_micros()).unwrap_or(u64::MAX))
}

/// Converts `micros` microseconds to a duration, or to `None`, for no limit, if it is `u64::MAX`.
fn from_micros(micros: u64) -> Option<Duration> {
    (micros != u64::MAX).then(|| Duration::from_micros(micros))
}

//==================================================================================================
// Tests
//==================================================================================================

#[cfg(test)]
mod tests;
