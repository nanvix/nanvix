// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use super::{
    HostSignalRequest,
    HostSignalResponse,
};
use crate::{
    error::ErrorCode,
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

//==================================================================================================
// Unit Tests
//==================================================================================================

/// A request survives its message, which only the guest kernel takes as a request.
#[test]
fn test_host_signal_request_round_trip() {
    let request: HostSignalRequest = HostSignalRequest {
        id: 0x0102_0304,
        signal: 15,
    };
    let message: Message = request.into_message();
    assert_eq!(HostSignalRequest::from_message(&message), Some(request));

    // A message for a guest process, or a response, is not a request.
    let mut for_process: Message = message.clone();
    for_process.destination = MessageReceiver::new(ProcessIdentifier::INIT, ThreadIdentifier::NONE);
    assert_eq!(HostSignalRequest::from_message(&for_process), None);
    let response: Message = HostSignalResponse {
        id: request.id,
        error: None,
    }
    .into_message();
    assert_eq!(HostSignalRequest::from_message(&response), None);
}

/// A response survives its message, error included, and only the guest kernel can send one.
#[test]
fn test_host_signal_response_round_trip() {
    for error in [None, Some(ErrorCode::NoSuchProcess)] {
        let response: HostSignalResponse = HostSignalResponse { id: 7, error };
        let message: Message = response.into_message();
        assert_eq!(HostSignalResponse::from_message(&message), Some(response));
    }

    // The guest kernel stamps the source of the messages of guest processes, so a response from a
    // guest process is forged.
    let mut forged: Message = HostSignalResponse { id: 7, error: None }.into_message();
    forged.source = MessageSender::new(ProcessIdentifier::INIT, ThreadIdentifier::NONE);
    assert_eq!(HostSignalResponse::from_message(&forged), None);

    // A message of another type is not a response.
    let mut local: Message = HostSignalResponse { id: 7, error: None }.into_message();
    local.message_type = MessageType::Ipc;
    assert_eq!(HostSignalResponse::from_message(&local), None);
}
