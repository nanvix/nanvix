// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    error::ErrorCode,
    ipc::{
        Message,
        MessageReceiver,
        MessageSender,
        MessageType,
    },
    pm::ProcessIdentifier,
};
use ::core::mem;

//==================================================================================================
// Constants
//==================================================================================================

/// Kind of a [`HostSignalRequest`], stored in the first byte of the payload of its message.
const REQUEST_KIND: u8 = 1;

/// Kind of a [`HostSignalResponse`], stored in the first byte of the payload of its message.
const RESPONSE_KIND: u8 = 2;

/// Offset of the identifier of the request in the payload of both messages.
const ID_OFFSET: usize = mem::size_of::<u8>();

/// Offset of the signal number in the payload of a request.
const SIGNAL_OFFSET: usize = ID_OFFSET + mem::size_of::<u32>();

::static_assert::assert_eq!(SIGNAL_OFFSET + mem::size_of::<u32>() <= Message::PAYLOAD_SIZE);

//==================================================================================================
// Structures
//==================================================================================================

///
/// # Description
///
/// Request of the host to deliver a signal to the initial process of the guest, the first process
/// that the guest kernel spawned that is not a system daemon.
///
/// The host sends the request in an inter-kernel message addressed to the guest kernel, which
/// delivers the signal as `kill()` does, and acknowledges the request with a
/// [`HostSignalResponse`]. A message addressed to the guest kernel carries no other request of the
/// host.
///
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HostSignalRequest {
    /// Identifier of the request, which its response carries.
    pub id: u32,
    /// Number of the signal to deliver.
    pub signal: u32,
}

///
/// # Description
///
/// Acknowledgment of a [`HostSignalRequest`] by the guest kernel, which it sends once it delivered
/// the signal, or failed to.
///
/// The guest kernel sends the response in an inter-kernel message whose source is the guest
/// kernel, which no guest process can forge: the guest kernel stamps the source of every message
/// that a process sends.
///
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HostSignalResponse {
    /// Identifier of the request.
    pub id: u32,
    /// Error with which the delivery failed, or [`None`] if the signal was delivered.
    pub error: Option<ErrorCode>,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl HostSignalRequest {
    ///
    /// # Description
    ///
    /// Builds the inter-kernel message that carries this request to the guest kernel.
    ///
    /// # Returns
    ///
    /// The message.
    ///
    pub fn into_message(self) -> Message {
        let mut payload: [u8; Message::PAYLOAD_SIZE] = [0; Message::PAYLOAD_SIZE];
        payload[0] = REQUEST_KIND;
        write_u32(&mut payload, ID_OFFSET, self.id);
        write_u32(&mut payload, SIGNAL_OFFSET, self.signal);
        Message::new(
            MessageSender::KERNEL,
            MessageReceiver::KERNEL,
            MessageType::Ikc,
            None,
            payload,
        )
    }

    ///
    /// # Description
    ///
    /// Parses the request that a message carries.
    ///
    /// # Parameters
    ///
    /// - `message`: Message to parse.
    ///
    /// # Returns
    ///
    /// The request, or [`None`] if `message` is not an inter-kernel message for the guest kernel
    /// that carries a request.
    ///
    pub fn from_message(message: &Message) -> Option<Self> {
        let destination: MessageReceiver = message.destination;
        if { message.message_type } != MessageType::Ikc
            || destination.pid != ProcessIdentifier::KERNEL
            || message.payload[0] != REQUEST_KIND
        {
            return None;
        }
        Some(Self {
            id: read_u32(&message.payload, ID_OFFSET),
            signal: read_u32(&message.payload, SIGNAL_OFFSET),
        })
    }
}

impl HostSignalResponse {
    ///
    /// # Description
    ///
    /// Builds the inter-kernel message that carries this response to the host.
    ///
    /// # Returns
    ///
    /// The message.
    ///
    pub fn into_message(self) -> Message {
        let mut payload: [u8; Message::PAYLOAD_SIZE] = [0; Message::PAYLOAD_SIZE];
        payload[0] = RESPONSE_KIND;
        write_u32(&mut payload, ID_OFFSET, self.id);
        Message::new(
            MessageSender::KERNEL,
            MessageReceiver::KERNEL,
            MessageType::Ikc,
            self.error,
            payload,
        )
    }

    ///
    /// # Description
    ///
    /// Parses the response that a message carries.
    ///
    /// # Parameters
    ///
    /// - `message`: Message to parse.
    ///
    /// # Returns
    ///
    /// The response, or [`None`] if `message` is not an inter-kernel message from the guest kernel
    /// that carries a response. A response whose status is not a known error code reports
    /// [`ErrorCode::InvalidMessage`].
    ///
    pub fn from_message(message: &Message) -> Option<Self> {
        let source: MessageSender = message.source;
        if { message.message_type } != MessageType::Ikc
            || source.pid != ProcessIdentifier::KERNEL
            || message.payload[0] != RESPONSE_KIND
        {
            return None;
        }
        let status: i32 = message.status;
        let error: Option<ErrorCode> = match status {
            0 => None,
            status => Some(ErrorCode::try_from(status).unwrap_or(ErrorCode::InvalidMessage)),
        };
        Some(Self {
            id: read_u32(&message.payload, ID_OFFSET),
            error,
        })
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Writes a little-endian `u32` at an offset of a message payload.
fn write_u32(payload: &mut [u8; Message::PAYLOAD_SIZE], offset: usize, value: u32) {
    payload[offset..offset + mem::size_of::<u32>()].copy_from_slice(&value.to_le_bytes());
}

/// Reads a little-endian `u32` at an offset of a message payload.
fn read_u32(payload: &[u8; Message::PAYLOAD_SIZE], offset: usize) -> u32 {
    let mut bytes: [u8; mem::size_of::<u32>()] = [0; mem::size_of::<u32>()];
    bytes.copy_from_slice(&payload[offset..offset + mem::size_of::<u32>()]);
    u32::from_le_bytes(bytes)
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(test)]
mod tests;
