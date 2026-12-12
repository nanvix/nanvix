// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use ::alloc::string::ToString;

/// Splits `request` into parts of kind `kind`, and reassembles them.
fn round_trip<T: MessagePartitioner>(request: T, kind: SystemCallMessageKind) -> T {
    let messages: Vec<Message> = request
        .into_parts(ThreadIdentifier::from(1), crate::VFS_DESTINATION, crate::VFS_MESSAGE_TYPE)
        .expect("partition should succeed");
    let parts: Vec<SystemCallMessagePart> = messages
        .into_iter()
        .map(|message| {
            let message: SystemCallMessage =
                SystemCallMessage::try_from_bytes(message.payload).expect("valid message");
            assert_eq!(message.kind(), kind, "unexpected part kind");
            SystemCallMessagePart::from_bytes(message.payload)
        })
        .collect();
    T::from_parts(&parts).expect("reassembly should succeed")
}

#[test]
fn semaphore_name_strips_leading_slashes() {
    for name in ["/sem", "//sem", "sem"] {
        assert_eq!(semaphore_name(name).map_err(|error| error.code), Ok("sem"), "name {name:?}");
    }
    for name in ["", "/", "//", "/.", "/..", "/a/b", "a/"] {
        let checked: Result<&str, ErrorCode> = semaphore_name(name).map_err(|error| error.code);
        assert_eq!(checked, Err(ErrorCode::InvalidArgument), "name {name:?}");
    }
    let longest: String = "s".repeat(NAME_MAX);
    let slashed: String = ::alloc::format!("/{longest}");
    assert_eq!(semaphore_name(&slashed).map_err(|error| error.code), Ok(longest.as_str()));
    let too_long: String = ::alloc::format!("{slashed}s");
    let checked: Result<&str, ErrorCode> = semaphore_name(&too_long).map_err(|error| error.code);
    assert_eq!(checked, Err(ErrorCode::NameTooLong));
}

#[test]
fn name_requests_round_trip() {
    let name: String = "n".repeat(NAME_MAX);
    let request: SemaphoreOpenRequest = SemaphoreOpenRequest {
        oflag: 0x0a00,
        value: 7,
        address: 0x1234_5678_9abc,
        name: name.clone(),
    };
    let decoded: SemaphoreOpenRequest =
        round_trip(request, SystemCallMessageKind::SemaphoreOpenRequestPart);
    assert_eq!((decoded.oflag, decoded.value, decoded.address), (0x0a00, 7, 0x1234_5678_9abc));
    assert_eq!(decoded.name, name);

    let request: SemaphoreUnlinkRequest = SemaphoreUnlinkRequest {
        name: "sem".to_string(),
    };
    let decoded: SemaphoreUnlinkRequest =
        round_trip(request, SystemCallMessageKind::SemaphoreUnlinkRequestPart);
    assert_eq!(decoded.name, "sem");
}

#[test]
fn name_requests_reject_malformed_bodies() {
    let short: Result<SemaphoreOpenRequest, Error> = SemaphoreOpenRequest::try_from_bytes(&[0; 15]);
    assert_eq!(short.map(|_| ()).map_err(|error| error.code), Err(ErrorCode::InvalidArgument));
    let long: Vec<u8> = ::alloc::vec![b'n'; NAME_MAX + 1];
    let unlink: Result<SemaphoreUnlinkRequest, Error> =
        SemaphoreUnlinkRequest::try_from_bytes(&long);
    assert_eq!(unlink.map(|_| ()).map_err(|error| error.code), Err(ErrorCode::InvalidArgument));
    let invalid: Result<SemaphoreUnlinkRequest, Error> =
        SemaphoreUnlinkRequest::try_from_bytes(&[0xff]);
    assert_eq!(invalid.map(|_| ()).map_err(|error| error.code), Err(ErrorCode::InvalidArgument));
}
