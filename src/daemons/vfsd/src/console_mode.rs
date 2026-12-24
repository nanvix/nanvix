// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Mode of the console, which the host sends once vfsd subscribes to console input, before any
//! input notification: whether the console is a terminal, or behaves as a pipe.

//==================================================================================================
// Imports
//==================================================================================================

use ::alloc::collections::VecDeque;
use ::proc::{
    ProcessManagementMessage,
    ProcessManagementMessageHeader,
};
use ::sys::{
    ipc::{
        Message,
        MessageSender,
        MessageType,
        SystemMessage,
        SystemMessageHeader,
    },
    pm::ProcessIdentifier,
};
use ::syscall::{
    SystemCallMessage,
    SystemCallMessageKind,
    poll::input_message::ConsoleMode,
};

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Returns whether the console is a terminal, if `message` is the host's notification of the mode
/// of the console, or `None` for any other message.
fn console_mode(message: &Message) -> Option<bool> {
    let source: MessageSender = message.source;
    if message.message_type != MessageType::Ikc || source != MessageSender::KERNEL {
        return None;
    }
    let syscall_message: SystemCallMessage =
        SystemCallMessage::try_from_bytes(message.payload).ok()?;
    (syscall_message.kind() == SystemCallMessageKind::ConsoleMode)
        .then(|| ConsoleMode::from_bytes(syscall_message.payload).terminal())
}

///
/// # Description
///
/// Waits for the mode of the console, which the host sends once vfsd subscribes to console input,
/// before any input notification and before its reply to the poll that vfsd sends after: a host
/// that sends no mode (an older one) expects a terminal. The guest requests and thread-termination
/// events that arrive meanwhile are buffered, as during the signup, and a shutdown request of procd
/// ends the wait too, so that the VM stops even if the host does not reply.
///
/// # Parameters
///
/// - `receive`: Receives the next message of vfsd.
/// - `buffered`: Messages that vfsd serves once it waits no more.
///
/// # Returns
///
/// Whether the console is a terminal, if the host sent the mode, and whether console input awaits.
///
pub(crate) fn wait(
    mut receive: impl FnMut() -> Message,
    buffered: &mut VecDeque<Message>,
) -> (Option<bool>, bool) {
    let (mut mode, mut input_awaits): (Option<bool>, bool) = (None, false);
    loop {
        let message: Message = receive();
        if let Some(terminal) = console_mode(&message) {
            mode = Some(terminal);
        } else if from_host(&message, SystemCallMessageKind::PollInputResponse) {
            if mode.is_none() {
                ::syslog::warn!("host sent no console mode (another build?), keeping a terminal");
            }
            return (mode, input_awaits);
        } else if from_host(&message, SystemCallMessageKind::ConsoleInputAvailable) {
            input_awaits = true;
        } else if matches!(
            message.message_type,
            MessageType::Ipc | MessageType::ThreadTerminationEvent
        ) {
            // Few messages arrive meanwhile: every process but the daemons waits at its startup
            // barrier until vfsd applies its close-on-exec, after the wait.
            let shutdown: bool = is_shutdown(&message);
            buffered.push_back(message);
            if shutdown {
                return (mode, input_awaits);
            }
        } else {
            ::syslog::error!(
                "discarding message while waiting for the console mode (type={:?})",
                message.message_type
            );
        }
    }
}

/// Returns whether `message` is one of `kind` from the host, which only the kernel sender carries.
fn from_host(message: &Message, kind: SystemCallMessageKind) -> bool {
    let source: MessageSender = message.source;
    message.message_type == MessageType::Ikc
        && source == MessageSender::KERNEL
        && SystemCallMessage::try_from_bytes(message.payload)
            .is_ok_and(|syscall_message| syscall_message.kind() == kind)
}

/// Returns whether `message` is the shutdown request of the process manager daemon, which only it
/// sends.
fn is_shutdown(message: &Message) -> bool {
    let source: MessageSender = message.source;
    message.message_type == MessageType::Ipc
        && source.pid == ProcessIdentifier::PROCD
        && SystemMessage::from_bytes(message.payload)
            .ok()
            .filter(|system| matches!(system.header, SystemMessageHeader::ProcessManagement))
            .and_then(|system| ProcessManagementMessage::from_bytes(system.payload).ok())
            .is_some_and(|pm| matches!(pm.header, ProcessManagementMessageHeader::Shutdown))
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(test)]
mod tests;
