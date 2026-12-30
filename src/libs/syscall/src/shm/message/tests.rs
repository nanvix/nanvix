// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;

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
fn object_names_follow_semaphore_names() {
    assert_eq!(object_name("//shm").map_err(|error| error.code), Ok("shm"));
    for name in ["", "/", "/..", "/a/b", "/a\0b"] {
        let checked: Result<&str, ErrorCode> = object_name(name).map_err(|error| error.code);
        assert_eq!(checked, Err(ErrorCode::InvalidArgument), "name {name:?}");
    }
    let too_long: String = "s".repeat(NAME_MAX + 1);
    let checked: Result<&str, ErrorCode> = object_name(&too_long).map_err(|error| error.code);
    assert_eq!(checked, Err(ErrorCode::NameTooLong));
}

#[test]
fn name_requests_round_trip() {
    let name: String = "n".repeat(NAME_MAX);
    let request: SharedMemoryOpenRequest = SharedMemoryOpenRequest {
        oflag: 0x0a02,
        mode: 0o640,
        name: name.clone(),
    };
    let decoded: SharedMemoryOpenRequest =
        round_trip(request, SystemCallMessageKind::SharedMemoryOpenRequestPart);
    assert_eq!((decoded.oflag, decoded.mode), (0x0a02, 0o640));
    assert_eq!(decoded.name, name);

    let request: SharedMemoryUnlinkRequest = SharedMemoryUnlinkRequest { name: name.clone() };
    let decoded: SharedMemoryUnlinkRequest =
        round_trip(request, SystemCallMessageKind::SharedMemoryUnlinkRequestPart);
    assert_eq!(decoded.name, name);
}

#[test]
fn name_requests_reject_malformed_bodies() {
    let short: Result<SharedMemoryOpenRequest, Error> =
        SharedMemoryOpenRequest::try_from_bytes(&[0; 7]);
    assert_eq!(short.map(|_| ()).map_err(|error| error.code), Err(ErrorCode::InvalidArgument));
    let long: Vec<u8> = ::alloc::vec![b'n'; NAME_MAX + 1];
    let unlink: Result<SharedMemoryUnlinkRequest, Error> =
        SharedMemoryUnlinkRequest::try_from_bytes(&long);
    assert_eq!(unlink.map(|_| ()).map_err(|error| error.code), Err(ErrorCode::InvalidArgument));
    let invalid: Result<SharedMemoryUnlinkRequest, Error> =
        SharedMemoryUnlinkRequest::try_from_bytes(&[0xff]);
    assert_eq!(invalid.map(|_| ()).map_err(|error| error.code), Err(ErrorCode::InvalidArgument));
}

#[test]
fn empty_unlink_requests_are_not_partitioned() {
    let empty: SharedMemoryUnlinkRequest = SharedMemoryUnlinkRequest { name: "".into() };
    let parts: Result<Vec<Message>, Error> =
        empty.into_parts(ThreadIdentifier::NONE, crate::VFS_DESTINATION, crate::VFS_MESSAGE_TYPE);
    assert_eq!(parts.map(|_| ()).map_err(|error| error.code), Err(ErrorCode::InvalidMessage));
}

#[test]
fn map_requests_and_responses_round_trip() {
    let tid: ThreadIdentifier = ThreadIdentifier::from(1);
    let message: SystemCallMessage =
        SystemCallMessage::try_from_bytes(SharedMemoryMapRequest::build(tid, 7).payload)
            .expect("request should decode");
    assert_eq!(message.kind(), SystemCallMessageKind::SharedMemoryMapRequest);
    assert_eq!(SharedMemoryMapRequest::from_bytes(message.payload).fd(), 7);

    let open: SystemCallMessageKind = SystemCallMessageKind::SharedMemoryOpenResponse;
    let map: SystemCallMessageKind = SystemCallMessageKind::SharedMemoryMapResponse;
    for (kind, epoch, writable) in [(open, 1_u64 << 40, false), (map, 0, false), (map, 0, true)] {
        let response: Message = SharedMemoryResponse::build(tid, kind, 0x51, epoch, writable);
        let message: SystemCallMessage =
            SystemCallMessage::try_from_bytes(response.payload).expect("response should decode");
        assert_eq!(message.kind(), kind);
        let response: SharedMemoryResponse = SharedMemoryResponse::from_bytes(message.payload);
        let decoded: (u64, u64, bool) = (response.value(), response.epoch(), response.writable());
        assert_eq!(decoded, (0x51, epoch, writable));
    }
}
