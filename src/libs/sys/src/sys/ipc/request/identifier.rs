// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use super::super::message::{
    Message,
    REQUEST_IDENTIFIER_OFFSET,
    REQUEST_IDENTIFIER_SIZE,
};
use ::core::{
    mem::MaybeUninit,
    ptr,
};

//==================================================================================================
// Structures
//==================================================================================================

/// Identifies one request within a thread's in-flight request window.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(transparent)]
pub struct RequestIdentifier(u32);
::static_assert::assert_eq_size!(RequestIdentifier, REQUEST_IDENTIFIER_SIZE);
::static_assert::assert_eq!(
    RequestIdentifier::OFFSET + RequestIdentifier::SIZE <= Message::PAYLOAD_SIZE
);

//==================================================================================================
// Implementations
//==================================================================================================

impl RequestIdentifier {
    /// Identifier used by messages that do not expect a response.
    pub const NONE: Self = Self(0);

    /// Byte offset of the identifier in a request/response message payload.
    const OFFSET: usize = REQUEST_IDENTIFIER_OFFSET;

    /// Size of a request identifier in bytes.
    pub const SIZE: usize = REQUEST_IDENTIFIER_SIZE;

    /// Creates an identifier from its wire representation.
    pub const fn from_raw(raw: u32) -> Self {
        Self(raw)
    }

    /// Returns the wire representation of this identifier.
    pub const fn raw(self) -> u32 {
        self.0
    }

    /// Reads an identifier from a message payload.
    pub fn read_from(message: &Message) -> Self {
        Self(u32::from_ne_bytes([
            message.payload[Self::OFFSET],
            message.payload[Self::OFFSET + 1],
            message.payload[Self::OFFSET + 2],
            message.payload[Self::OFFSET + 3],
        ]))
    }

    /// Writes this identifier to a message payload.
    pub fn write_to(self, message: &mut Message) {
        message.payload[Self::OFFSET..Self::OFFSET + Self::SIZE]
            .copy_from_slice(&self.0.to_ne_bytes());
    }

    /// Writes this identifier to the payload of a message whose payload may hold uninitialized
    /// bytes, as [`Self::write_to()`] does, without reading the message.
    pub fn write_to_uninit(self, message: &mut MaybeUninit<Message>) {
        let bytes: [u8; Self::SIZE] = self.0.to_ne_bytes();
        // SAFETY: the identifier lies within the payload of the message, as asserted above, and the
        // bytes are written through a raw pointer, which reads nothing from the message.
        unsafe {
            let payload: *mut u8 = (&raw mut (*message.as_mut_ptr()).payload).cast::<u8>();
            ptr::copy_nonoverlapping(bytes.as_ptr(), payload.add(Self::OFFSET), Self::SIZE);
        }
    }
}
