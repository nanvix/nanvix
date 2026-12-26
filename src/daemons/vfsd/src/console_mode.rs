// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Mode of the console, which the host sends once vfsd subscribes to console input, before any
//! input notification: whether the console is a terminal, or behaves as a pipe.

//==================================================================================================
// Imports
//==================================================================================================

use ::sys::ipc::{
    Message,
    MessageSender,
    MessageType,
};
use ::syscall::{
    SystemCallMessage,
    SystemCallMessageKind,
    poll::input_message::ConsoleMode,
};

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Returns the mode of the console that a message notifies, if it is the notification of the host.
///
/// # Parameters
///
/// - `message`: Message that vfsd received.
///
/// # Returns
///
/// Whether the console is a terminal, if `message` is the host's notification of the mode of the
/// console, or `None` for any other message.
///
pub(crate) fn console_mode(message: &Message) -> Option<bool> {
    let source: MessageSender = message.source;
    if message.message_type != MessageType::Ikc || source != MessageSender::KERNEL {
        return None;
    }
    let syscall_message: SystemCallMessage =
        SystemCallMessage::try_from_bytes(message.payload).ok()?;
    (syscall_message.kind() == SystemCallMessageKind::ConsoleMode)
        .then(|| ConsoleMode::from_bytes(syscall_message.payload).terminal())
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(test)]
mod tests;
