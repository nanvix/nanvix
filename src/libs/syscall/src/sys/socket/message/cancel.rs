// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    SystemCallMessage,
    SystemCallMessageKind,
};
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

//==================================================================================================
// SocketCancel
//==================================================================================================

/// Builds and decodes the messages that cancel a networkd call that a signal interrupted.
pub struct SocketCancel;

impl SocketCancel {
    /// Builds a request of the thread `tid` that cancels its call `target` on the networkd
    /// descriptor `sockfd`.
    pub fn build_request(tid: ThreadIdentifier, sockfd: i32, target: RequestIdentifier) -> Message {
        let mut payload: [u8; SystemCallMessage::PAYLOAD_SIZE] =
            [0u8; SystemCallMessage::PAYLOAD_SIZE];
        payload[..4].copy_from_slice(&target.raw().to_ne_bytes());
        payload[4..8].copy_from_slice(&sockfd.to_ne_bytes());
        let message: SystemCallMessage =
            SystemCallMessage::new(SystemCallMessageKind::SocketCancelRequest, payload);
        Message::new(
            MessageSender::new(ProcessIdentifier::from(i32::from(tid)), tid),
            MessageReceiver::new(crate::NETWORK_DESTINATION, ThreadIdentifier::NONE),
            MessageType::Ikc,
            None,
            message.into_bytes(),
        )
    }

    /// Returns the call that the cancellation request `payload` targets.
    pub fn target(payload: &[u8; SystemCallMessage::PAYLOAD_SIZE]) -> RequestIdentifier {
        RequestIdentifier::from_raw(u32::from_ne_bytes([
            payload[0], payload[1], payload[2], payload[3],
        ]))
    }

    /// Returns the networkd descriptor of the call that the cancellation request `payload` targets.
    pub fn sockfd(payload: &[u8; SystemCallMessage::PAYLOAD_SIZE]) -> i32 {
        i32::from_ne_bytes([payload[4], payload[5], payload[6], payload[7]])
    }

    /// Builds the answer to a cancellation request of the thread `tid`.
    pub fn build_response(tid: ThreadIdentifier, cancelled: bool) -> Message {
        let mut payload: [u8; SystemCallMessage::PAYLOAD_SIZE] =
            [0u8; SystemCallMessage::PAYLOAD_SIZE];
        payload[0] = u8::from(cancelled);
        let message: SystemCallMessage =
            SystemCallMessage::new(SystemCallMessageKind::SocketCancelResponse, payload);
        Message::new(
            MessageSender::new(crate::NETWORK_SOURCE, ThreadIdentifier::NONE),
            MessageReceiver::new(ProcessIdentifier::from(i32::from(tid)), tid),
            MessageType::Ikc,
            None,
            message.into_bytes(),
        )
    }

    /// Returns whether the cancellation that the response `payload` answers came before the call
    /// completed, in which case the call is not answered. Otherwise, the call completed, or was not
    /// found, and its caller must drain its answer.
    pub fn cancelled(payload: &[u8; SystemCallMessage::PAYLOAD_SIZE]) -> bool {
        payload[0] != 0
    }
}
