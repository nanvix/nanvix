// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! # Message-Type Validation Regression Tests
//!
//! The kernel used to copy the message of a `send()` from user space straight into a `Message`,
//! whose type is an enum with no variant for most byte values. A message whose type byte was zero or
//! out of range thus made the kernel hold an invalid value, which is undefined behavior. The kernel
//! now copies the message as bytes and parses it, and fails the kernel call with `EINVAL` if the
//! type is invalid.
//!
//! The tests below verify that:
//!
//! 1. A `send()` of a message whose type byte is zero or out of range fails with `EINVAL`.
//! 2. The kernel delivers none of these messages and keeps working: a valid message that the
//!    process then sends to itself is the next message that it receives.

//==================================================================================================
// Imports
//==================================================================================================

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
    kcall::pm,
    number::KcallNumber,
    pm::{
        ProcessIdentifier,
        ThreadIdentifier,
    },
};

//==================================================================================================
// Constants
//==================================================================================================

/// Size of a message, in bytes.
const MESSAGE_SIZE: usize = mem::size_of::<Message>();

/// Offset of the type of a message, in bytes.
const TYPE_OFFSET: usize = mem::offset_of!(Message, message_type);

/// Offset of the payload of a message, in bytes.
const PAYLOAD_OFFSET: usize = mem::offset_of!(Message, payload);

/// Type bytes that encode no message type: zero, which lies below the first type, and the largest
/// byte, which lies above the last one.
const INVALID_TYPES: [u8; 2] = [0, u8::MAX];

/// Marker in the payload of the valid message.
const PAYLOAD_MARKER: u8 = 0x6b;

//==================================================================================================
// Helper Functions
//==================================================================================================

/// Converts an address into a kernel-call argument.
fn to_argument(address: usize) -> Result<u32, Error> {
    u32::try_from(address).map_err(|_| Error::new(ErrorCode::ValueOutOfRange, "address too large"))
}

/// Converts the result of a raw kernel call into a [`Result`].
fn to_result(result: i64) -> Result<(), Error> {
    if result < 0 {
        Err(Error::new(ErrorCode::try_from(result)?, "kernel call failed"))
    } else {
        Ok(())
    }
}

/// Reports a failure of test `test`.
fn fail(test: &str, reason: &'static str) -> Result<(), Error> {
    ::syslog::error!("test-kernel: message_type: {test}: FAIL - {reason}");
    Err(Error::new(ErrorCode::InvalidArgument, reason))
}

/// Sends the message whose bytes are `bytes`.
fn send_raw(bytes: &[u8; MESSAGE_SIZE]) -> Result<(), Error> {
    // The kernel call is issued directly, because its wrapper only takes a valid message, while the
    // tests deliberately hand the kernel messages whose type is invalid.
    let result: i64 = ::sys::kcall1!(KcallNumber::Send.into(), to_argument(bytes.as_ptr().addr())?);
    to_result(result)
}

/// Receives the next message of the calling process, as bytes.
fn recv_raw() -> Result<[u8; MESSAGE_SIZE], Error> {
    let mut bytes: [u8; MESSAGE_SIZE] = [0; MESSAGE_SIZE];
    // The kernel call is issued directly, so that a message with an invalid type, if the kernel
    // delivered one, is never read as a `Message`.
    let result: i64 =
        ::sys::kcall1!(KcallNumber::Recv.into(), to_argument(bytes.as_mut_ptr().addr())?);
    to_result(result)?;
    Ok(bytes)
}

//==================================================================================================
// Test Cases
//==================================================================================================

/// Verifies that `send()` fails with `EINVAL` for a message whose type is invalid, that the kernel
/// delivers no such message, and that it still delivers a valid message afterwards.
fn test_invalid_type_is_rejected() -> Result<(), Error> {
    const TEST: &str = "invalid_type_is_rejected";
    let pid: ProcessIdentifier = pm::getpid_uncached()?;
    let mut payload: [u8; Message::PAYLOAD_SIZE] = [0; Message::PAYLOAD_SIZE];
    payload[0] = PAYLOAD_MARKER;
    // The message is addressed to ourselves so that delivery has no external side effects.
    let valid: [u8; MESSAGE_SIZE] = Message::new(
        MessageSender::new(pid, ThreadIdentifier::NONE),
        MessageReceiver::new(pid, ThreadIdentifier::NONE),
        MessageType::Ipc,
        None,
        payload,
    )
    .to_bytes();

    for invalid_type in INVALID_TYPES {
        // Guard against sending a valid message if a message type ever takes this value.
        if MessageType::try_from_bytes([invalid_type]).is_ok() {
            return fail(TEST, "a type byte of the test encodes a message type");
        }

        // Only the type byte differs from the valid message, so the type is the only reason for
        // the kernel to reject the message.
        let mut invalid: [u8; MESSAGE_SIZE] = valid;
        invalid[TYPE_OFFSET] = invalid_type;
        match send_raw(&invalid) {
            Err(error) if error.code == ErrorCode::InvalidArgument => {},
            result => {
                ::syslog::error!(
                    "test-kernel: message_type: {TEST}: FAIL - no EINVAL for type byte \
                     {invalid_type:#04x} (result={result:?})"
                );
                return Err(Error::new(
                    ErrorCode::InvalidArgument,
                    "send() did not fail with EINVAL",
                ));
            },
        }
    }

    // The kernel still delivers a valid message, and it is the next message received, since the
    // kernel delivered none of the invalid ones.
    send_raw(&valid)?;
    let received: [u8; MESSAGE_SIZE] = recv_raw()?;
    if [received[TYPE_OFFSET]] != MessageType::Ipc.to_bytes()
        || received[PAYLOAD_OFFSET] != PAYLOAD_MARKER
    {
        return fail(TEST, "the next message received is not the valid one");
    }

    Ok(())
}

//==================================================================================================
// Public Interface
//==================================================================================================

///
/// # Description
///
/// Runs all message-type validation regression tests.
///
/// # Returns
///
/// Upon successful completion, empty is returned. Otherwise, an error is returned instead.
///
/// # Errors
///
/// Returns the first error encountered by any test case.
///
pub fn run() -> Result<(), Error> {
    ::syslog::info!("test-kernel: message_type: starting message-type validation regression tests");

    test_invalid_type_is_rejected()?;
    ::syslog::info!("test-kernel: message_type: PASS - invalid_type_is_rejected");

    ::syslog::info!("test-kernel: message_type: all tests passed");

    Ok(())
}
