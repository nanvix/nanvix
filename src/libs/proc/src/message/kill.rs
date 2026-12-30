// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::message::{
    ProcessManagementMessage,
    ProcessManagementMessageHeader,
};
use ::core::mem::{
    self,
    MaybeUninit,
};
use ::sys::{
    error::Error,
    ipc::{
        Message,
        MessageReceiver,
        MessageSender,
        MessageType,
        SystemMessage,
        SystemMessageHeader,
    },
    pm::{
        sigval,
        ProcessIdentifier,
        ThreadIdentifier,
        SI_QUEUE,
        SI_USER,
    },
};

//==================================================================================================
// Structures
//==================================================================================================

///
/// # Description
///
/// A message that encodes a kill operation. It is sent by a process to the process manager daemon
/// to post a signal to a target process (`kill()`), or a signal with a value to a single process
/// (`sigqueue()`).
///
#[repr(C, packed)]
pub struct KillMessage {
    /// Process identifier of the target process.
    pub target: ProcessIdentifier,
    /// Signal number to post, or zero for the null-signal probe.
    pub signum: i32,
    /// Origin of the signal: `SI_USER` for `kill()`, or `SI_QUEUE` for `sigqueue()`.
    pub code: i32,
    /// Value that accompanies the signal of `sigqueue()`: the bytes of the C `union sigval` of the
    /// caller (see [`sigqueue_request()`]).
    pub value: usize,
    _padding: [u8; Self::PADDING_SIZE],
}

// NOTE: The size of a kill message must match the size of a process management message payload.
::static_assert::assert_eq_size!(KillMessage, ProcessManagementMessage::PAYLOAD_SIZE);

// The value of a kill message holds a C `union sigval`.
::static_assert::assert_eq_size!(sigval, mem::size_of::<usize>());

///
/// # Description
///
/// A message that encodes the response of a kill operation.
///
#[repr(C, packed)]
pub struct KillResponseMessage {
    /// Error code of the kill operation (`0` on success).
    pub error: i32,
    _padding: [u8; Self::PADDING_SIZE],
}

// NOTE: The size of a kill response message must match the size of a process management message payload.
::static_assert::assert_eq_size!(KillResponseMessage, ProcessManagementMessage::PAYLOAD_SIZE);

//==================================================================================================
// Implementations
//==================================================================================================

impl KillMessage {
    /// Size of padding.
    pub const PADDING_SIZE: usize = ProcessManagementMessage::PAYLOAD_SIZE
        - mem::size_of::<ProcessIdentifier>()
        - 2 * mem::size_of::<i32>()
        - mem::size_of::<usize>();

    /// Offset of the value of a kill message in its IPC message, in bytes.
    const MESSAGE_VALUE_OFFSET: usize = mem::offset_of!(Message, payload)
        + mem::offset_of!(SystemMessage, payload)
        + mem::offset_of!(ProcessManagementMessage, payload)
        + mem::offset_of!(KillMessage, value);

    ///
    /// # Description
    ///
    /// Instantiates a new kill message.
    ///
    /// # Parameters
    ///
    /// - `target`: Process identifier of the target process.
    /// - `signum`: Signal number to post.
    /// - `code`: Origin of the signal: `SI_USER` or `SI_QUEUE`.
    /// - `value`: Value that accompanies the signal.
    ///
    pub fn new(target: ProcessIdentifier, signum: i32, code: i32, value: usize) -> Self {
        Self {
            target,
            signum,
            code,
            value,
            _padding: [0; Self::PADDING_SIZE],
        }
    }

    ///
    /// # Description
    ///
    /// Converts a byte array into a kill message.
    ///
    /// # Parameters
    ///
    /// - `bytes`: Byte array.
    ///
    /// # Returns
    ///
    /// A kill message.
    ///
    pub fn from_bytes(bytes: [u8; ProcessManagementMessage::PAYLOAD_SIZE]) -> Self {
        unsafe { mem::transmute(bytes) }
    }

    ///
    /// # Description
    ///
    /// Converts a kill message into a byte array.
    ///
    /// # Returns
    ///
    /// The corresponding byte array.
    ///
    pub fn into_bytes(self) -> [u8; ProcessManagementMessage::PAYLOAD_SIZE] {
        unsafe { mem::transmute(self) }
    }
}

impl KillResponseMessage {
    /// Size of padding.
    pub const PADDING_SIZE: usize = ProcessManagementMessage::PAYLOAD_SIZE - mem::size_of::<i32>();

    ///
    /// # Description
    ///
    /// Instantiates a new kill response message.
    ///
    /// # Parameters
    ///
    /// - `error`: Error code of the kill operation.
    ///
    pub fn new(error: i32) -> Self {
        Self {
            error,
            _padding: [0; Self::PADDING_SIZE],
        }
    }

    ///
    /// # Description
    ///
    /// Converts a byte array into a kill response message.
    ///
    /// # Parameters
    ///
    /// - `bytes`: Byte array.
    ///
    /// # Returns
    ///
    /// A kill response message.
    ///
    pub fn from_bytes(bytes: [u8; ProcessManagementMessage::PAYLOAD_SIZE]) -> Self {
        unsafe { mem::transmute(bytes) }
    }

    ///
    /// # Description
    ///
    /// Converts a kill response message into a byte array.
    ///
    /// # Returns
    ///
    /// The corresponding byte array.
    ///
    pub fn into_bytes(self) -> [u8; ProcessManagementMessage::PAYLOAD_SIZE] {
        unsafe { mem::transmute(self) }
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Builds a kill request message.
///
/// # Parameters
///
/// - `caller`: Process identifier of the calling process (and message sender).
/// - `target`: Process identifier of the target process.
/// - `signum`: Signal number to post.
///
/// # Returns
///
/// Upon successful completion, a kill request message is returned. Otherwise, an error is returned
/// instead.
///
pub fn kill_request(
    caller: ProcessIdentifier,
    target: ProcessIdentifier,
    signum: i32,
) -> Result<Message, Error> {
    signal_request(KillMessage::new(target, signum, SI_USER, 0), caller)
}

///
/// # Description
///
/// Builds a request that posts a signal with a value to a single process (`sigqueue()`).
///
/// The value is the C `union sigval` of the caller, which may have set only one of its members, so
/// it is copied into the request as raw memory, without being read.
///
/// # Parameters
///
/// - `caller`: Process identifier of the calling process (and message sender).
/// - `target`: Process identifier of the target process.
/// - `signum`: Signal number to post, or zero for the null-signal probe.
/// - `value`: Value that accompanies the signal.
///
/// # Returns
///
/// Upon successful completion, the request message is returned. Its header holds valid values, but
/// its payload may hold uninitialized bytes of the value, so it must be sent without being read as
/// a [`Message`] value. Otherwise, an error is returned instead.
///
pub fn sigqueue_request(
    caller: ProcessIdentifier,
    target: ProcessIdentifier,
    signum: i32,
    value: sigval,
) -> Result<MaybeUninit<Message>, Error> {
    let mut message: MaybeUninit<Message> =
        MaybeUninit::new(signal_request(KillMessage::new(target, signum, SI_QUEUE, 0), caller)?);
    // SAFETY: the value lies within the message. The union is written whole through a raw pointer,
    // which keeps the bytes that the caller left uninitialized as such, and reads nothing from the
    // message, which may hold them, as it is a `MaybeUninit`.
    unsafe {
        message
            .as_mut_ptr()
            .cast::<u8>()
            .add(KillMessage::MESSAGE_VALUE_OFFSET)
            .cast::<sigval>()
            .write_unaligned(value);
    }
    Ok(message)
}

/// Builds the IPC message of a kill request that `caller` sends.
fn signal_request(kill_message: KillMessage, caller: ProcessIdentifier) -> Result<Message, Error> {
    // Construct a process management message.
    let pm_message: ProcessManagementMessage = ProcessManagementMessage::new(
        ProcessManagementMessageHeader::Kill,
        kill_message.into_bytes(),
    );

    // Construct a system message.
    let system_message: SystemMessage =
        SystemMessage::new(SystemMessageHeader::ProcessManagement, pm_message.into_bytes());

    // Construct an IPC message.
    let ipc_message: Message = Message::new(
        MessageSender::new(caller, ThreadIdentifier::NONE),
        MessageReceiver::new(ProcessIdentifier::PROCD, ThreadIdentifier::NONE),
        MessageType::Ipc,
        None,
        system_message.into_bytes(),
    );

    Ok(ipc_message)
}

///
/// # Description
///
/// Builds a kill response message.
///
/// # Parameters
///
/// - `destination`: Destination process.
/// - `error`: Error code of the kill operation.
///
/// # Returns
///
/// Upon successful completion, a kill response message is returned. Otherwise, an error is returned
/// instead.
///
pub fn kill_response(destination: ProcessIdentifier, error: i32) -> Result<Message, Error> {
    // Construct a kill response message.
    let kill_response_message: KillResponseMessage = KillResponseMessage::new(error);

    // Construct a process management message.
    let pm_message: ProcessManagementMessage = ProcessManagementMessage::new(
        ProcessManagementMessageHeader::KillResponse,
        kill_response_message.into_bytes(),
    );

    // Construct a system message.
    let system_message: SystemMessage =
        SystemMessage::new(SystemMessageHeader::ProcessManagement, pm_message.into_bytes());

    // Construct an IPC message.
    let ipc_message: Message = Message::new(
        MessageSender::new(ProcessIdentifier::PROCD, ThreadIdentifier::NONE),
        MessageReceiver::new(destination, ThreadIdentifier::NONE),
        MessageType::Ipc,
        None,
        system_message.into_bytes(),
    );

    Ok(ipc_message)
}
