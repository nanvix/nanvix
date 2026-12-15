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

/// Decodes the request that `message` carries.
fn decode(message: Message) -> (SystemCallMessageKind, MessageQueueRequest) {
    let message: SystemCallMessage =
        SystemCallMessage::try_from_bytes(message.payload).expect("valid message");
    (message.kind(), MessageQueueRequest::from_bytes(message.payload))
}

#[test]
fn queue_name_follows_the_rules_of_semaphore_names() {
    assert_eq!(queue_name("//queue").map_err(|error| error.code), Ok("queue"));
    assert_eq!(queue_name("/a/b").map_err(|error| error.code), Err(ErrorCode::InvalidArgument));
    let too_long: String = "q".repeat(NAME_MAX + 1);
    assert_eq!(queue_name(&too_long).map_err(|error| error.code), Err(ErrorCode::NameTooLong));
}

#[test]
fn name_requests_round_trip() {
    let name: String = "q".repeat(NAME_MAX);
    let request: MessageQueueOpenRequest = MessageQueueOpenRequest {
        oflag: 0x4a02,
        max_messages: -1,
        message_size: i64::MAX,
        name: name.clone(),
    };
    let decoded: MessageQueueOpenRequest =
        round_trip(request, SystemCallMessageKind::MessageQueueOpenRequestPart);
    let fields: (c_int, i64, i64) = (decoded.oflag, decoded.max_messages, decoded.message_size);
    assert_eq!(fields, (0x4a02, -1, i64::MAX));
    assert_eq!(decoded.name, name);

    let request: MessageQueueUnlinkRequest = MessageQueueUnlinkRequest {
        name: "queue".to_string(),
    };
    let decoded: MessageQueueUnlinkRequest =
        round_trip(request, SystemCallMessageKind::MessageQueueUnlinkRequestPart);
    assert_eq!(decoded.name, "queue");
}

#[test]
fn name_requests_reject_malformed_bodies() {
    let short: Result<MessageQueueOpenRequest, Error> =
        MessageQueueOpenRequest::try_from_bytes(&[0; MessageQueueOpenRequest::HEADER_SIZE - 1]);
    assert_eq!(short.map(|_| ()).map_err(|error| error.code), Err(ErrorCode::InvalidArgument));
    let long: Vec<u8> = ::alloc::vec![b'q'; NAME_MAX + 1];
    let unlink: Result<MessageQueueUnlinkRequest, Error> =
        MessageQueueUnlinkRequest::try_from_bytes(&long);
    assert_eq!(unlink.map(|_| ()).map_err(|error| error.code), Err(ErrorCode::InvalidArgument));
    let invalid: Result<MessageQueueUnlinkRequest, Error> =
        MessageQueueUnlinkRequest::try_from_bytes(&[0xff]);
    assert_eq!(invalid.map(|_| ()).map_err(|error| error.code), Err(ErrorCode::InvalidArgument));
}

#[test]
fn requests_and_responses_carry_their_fields() {
    let tid: ThreadIdentifier = ThreadIdentifier::from(7);
    let kind: SystemCallMessageKind = SystemCallMessageKind::MessageQueueSendRequest;
    let (decoded_kind, request) =
        decode(MessageQueueRequest::new(3, 100, 31, 0x4000).build(tid, kind));
    assert_eq!(decoded_kind, kind);
    let fields: (mqd_t, u32, u32, c_int) =
        (request.descriptor(), request.length(), request.priority(), request.flags());
    assert_eq!(fields, (3, 100, 31, 0x4000));

    let target: RequestIdentifier = RequestIdentifier::from_raw(u32::MAX);
    let kind: SystemCallMessageKind = SystemCallMessageKind::MessageQueueCancelRequest;
    let (_, request) =
        decode(MessageQueueRequest::targeting(u64::from(target.raw())).build(tid, kind));
    assert_eq!(request.target(), target);
    let kind: SystemCallMessageKind = SystemCallMessageKind::MessageQueueRetry;
    let (_, request) = decode(MessageQueueRequest::targeting(u64::MAX).build(tid, kind));
    assert_eq!(request.queue(), u64::MAX);

    let kind: SystemCallMessageKind = SystemCallMessageKind::MessageQueueGetAttrResponse;
    let response: Message = MessageQueueResponse::build(tid, kind, [1, 2, 3, u32::MAX]);
    let message: SystemCallMessage =
        SystemCallMessage::try_from_bytes(response.payload).expect("valid message");
    assert_eq!(message.kind(), kind);
    assert_eq!(MessageQueueResponse::from_bytes(message.payload).values(), [1, 2, 3, u32::MAX]);
}
