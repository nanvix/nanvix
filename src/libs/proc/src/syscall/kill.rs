// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::message::{
    self,
    KillResponseMessage,
    ProcessManagementMessage,
    ProcessManagementMessageHeader,
};
use ::core::mem::MaybeUninit;
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    ipc::{
        Message,
        MessageType,
        RequestToken,
        SystemMessage,
        SystemMessageHeader,
    },
    pm::{
        sigval,
        ProcessIdentifier,
    },
};

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Posts a signal to a target process by routing the request through the process manager daemon,
/// which enforces the cross-process permission policy (`kill()`).
///
/// # Parameters
///
/// - `target`: Process identifier of the target process.
/// - `signum`: Signal number to post, or zero for the null-signal probe.
///
/// # Returns
///
/// Upon successful completion, empty is returned. Upon failure, an error is returned instead.
///
pub fn kill(target: ProcessIdentifier, signum: i32) -> Result<(), Error> {
    let caller: ProcessIdentifier = ::sys::kcall::pm::getpid()?;
    post(message::kill_request(caller, target, signum)?)
}

///
/// # Description
///
/// Posts a signal with a value to a target process by routing the request through the process
/// manager daemon, which enforces the cross-process permission policy and reports the calling
/// process as the sender of the signal (`sigqueue()`).
///
/// # Parameters
///
/// - `target`: Process identifier of the target process.
/// - `signum`: Signal number to post, or zero for the null-signal probe.
/// - `value`: Value that accompanies the signal, which is copied without being read, as the caller
///   may have set only one member of the union.
///
/// # Returns
///
/// Upon successful completion, empty is returned. Upon failure, an error is returned instead.
///
pub fn sigqueue(target: ProcessIdentifier, signum: i32, value: sigval) -> Result<(), Error> {
    let caller: ProcessIdentifier = ::sys::kcall::pm::getpid()?;
    let mut request: MaybeUninit<Message> =
        message::sigqueue_request(caller, target, signum, value)?;
    // SAFETY: the header of the request holds valid values: only the value in its payload may hold
    // uninitialized bytes.
    let token: RequestToken = unsafe { super::rpc::send_request_uninit(&mut request) }?;
    outcome(&token)
}

/// Sends a kill request to the process manager daemon and waits for its outcome.
fn post(mut message: Message) -> Result<(), Error> {
    let token: RequestToken = super::rpc::send_request(&mut message)?;
    outcome(&token)
}

/// Waits for the response of the process manager daemon to the kill request of `token`, and returns
/// its outcome.
fn outcome(token: &RequestToken) -> Result<(), Error> {
    // Wait response from the process manager daemon.
    let message: Message = super::rpc::recv_response(token)?;

    // Parse response.
    match message.message_type {
        MessageType::Ipc => {
            let message: SystemMessage = SystemMessage::from_bytes(message.payload)?;

            // Parse message.
            match message.header {
                // Parse process management message.
                SystemMessageHeader::ProcessManagement => {
                    let message: ProcessManagementMessage =
                        ProcessManagementMessage::from_bytes(message.payload)?;

                    // Parse operation.
                    match message.header {
                        ProcessManagementMessageHeader::KillResponse => {
                            let message: KillResponseMessage =
                                KillResponseMessage::from_bytes(message.payload);

                            // Check for errors.
                            if message.error != 0 {
                                return Err(Error::new(
                                    ErrorCode::try_from(message.error)?,
                                    "failed to post signal to target process",
                                ));
                            }

                            Ok(())
                        },
                        _ => Err(Error::new(
                            ErrorCode::InvalidMessage,
                            "unexpected process management message",
                        )),
                    }
                },
                _ => Err(Error::new(ErrorCode::InvalidMessage, "invalid system message type")),
            }
        },
        _ => Err(Error::new(ErrorCode::InvalidMessage, "invalid message type")),
    }
}
