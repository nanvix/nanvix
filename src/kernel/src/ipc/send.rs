// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    event::EventManager,
    kcall::KcallResult,
    pm::{
        self,
        ProcessManager,
    },
};
use ::core::mem;
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    ipc::{
        Message,
        MessageSender,
        MessageType,
    },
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

//==================================================================================================
// Standalone Functions
//==================================================================================================

fn do_send(pm: &mut ProcessManager, message: Message) -> Result<(), Error> {
    trace!("src={:?}, dst={:?}", { message.source }, { message.destination });

    // TODO: Check if source process has permission to send message to destination process.

    // Post message.
    EventManager::post_message(pm, message.destination, message)
}

///
/// # Description
///
/// Kernel call handler for sending an inter-process message.
///
/// # Parameters
///
/// - `pid`: Identifier of the calling process.
/// - `tid`: Identifier of the calling thread.
/// - `arg0`: User-space pointer to the [`Message`] to send.
///
/// # Returns
///
/// A [`KcallResult`] indicating success or the error code. The kernel call fails with
/// [`ErrorCode::InvalidArgument`] if the type of the message is invalid.
///
pub fn send(pid: ProcessIdentifier, tid: ThreadIdentifier, arg0: u32) -> KcallResult {
    // SAFETY: the process manager is initialized and access is synchronized.
    let pm: &mut ProcessManager = unsafe { ProcessManager::get_mut() };

    let src_pid: ProcessIdentifier = pid;
    let src_tid: ThreadIdentifier = tid;

    // Copy the message to kernel space as bytes. The caller may supply any bytes, but only some of
    // them encode a message type, so they become a message only once they are parsed.
    let mut bytes: [u8; MESSAGE_SIZE] = [0; MESSAGE_SIZE];
    if let Err(e) = pm::copy_from_user(pm, src_pid, &mut bytes, arg0 as *const [u8; MESSAGE_SIZE]) {
        return KcallResult::Error(e.code.into());
    }

    // Parse the message, which fails if its type is invalid.
    let mut message: Message = match Message::try_from_bytes(bytes) {
        Ok(message) => message,
        Err(e) => {
            let reason: &str = "invalid message";
            error!("{reason} (pid={src_pid:?}, tid={src_tid:?}, error={e:?})");
            return KcallResult::Error(ErrorCode::InvalidArgument.into());
        },
    };

    // Stamp the kernel-attested caller identity over whatever the sender supplied. The kernel knows
    // the authoritative (pid, tid) of the calling thread, so a sender cannot forge `source`: a
    // server may therefore trust `message.source.pid` for attribution (correct across
    // `fork()` + `execv()` and for non-main threads, where TID != PID) and `message.source.tid` to
    // route a reply to the exact calling thread (nanvix/nanvix#2662, #2650, #2529).
    message.source = MessageSender::new(src_pid, src_tid);

    // Route message based on its type.
    match message.message_type {
        // Inter-kernel communication.
        MessageType::Ikc => {
            cfg_if::cfg_if! {
                // Check if standard input/output is available.
                if #[cfg(feature = "stdio")] {
                    // It is, so write message to standard output.
                    match crate::stdio::write(message) {
                        Ok(_) => KcallResult::ok(),
                        Err(e) => KcallResult::Error(e.code.into()),
                    }
                } else {
                    // Standard input/output is not available.
                    error!("stdio is not available");
                    KcallResult::Error(sys::error::ErrorCode::ProtocolNotSupported.into())
                }
            }
        },
        // Local-host communication.
        _ => {
            // Post message.
            match do_send(pm, message) {
                Ok(()) => KcallResult::ok(),
                Err(e) => KcallResult::Error(e.code.into()),
            }
        },
    }
}
