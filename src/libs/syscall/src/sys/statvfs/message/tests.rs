// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use ::alloc::string::ToString;

/// Thread identifier of the client.
const TID: i32 = 1;
/// Process identifier of the daemon.
const DAEMON: i32 = 2;

/// Extracts the parts that `messages` carry, which must all have the message kind `kind`.
fn extract_parts(
    messages: Vec<Message>,
    kind: SystemCallMessageKind,
) -> Vec<SystemCallMessagePart> {
    messages
        .into_iter()
        .map(|message: Message| {
            let message: SystemCallMessage =
                SystemCallMessage::try_from_bytes(message.payload).expect("valid message");
            assert_eq!(message.kind(), kind, "unexpected message kind");
            SystemCallMessagePart::from_bytes(message.payload)
        })
        .collect()
}

/// The descriptor request carries its descriptor in one message.
#[test]
fn stat_request_round_trips() {
    let message: Message = FileSystemStatRequest::build(
        ThreadIdentifier::from(TID),
        -42,
        ProcessIdentifier::from(DAEMON),
        MessageType::Ipc,
    );
    let message: SystemCallMessage =
        SystemCallMessage::try_from_bytes(message.payload).expect("valid message");
    assert_eq!(message.kind(), SystemCallMessageKind::FileSystemStatRequest);
    assert_eq!(FileSystemStatRequest::from_bytes(message.payload).fd, -42);
}

/// The path request spans several parts, which assemble back into it.
#[test]
fn stat_at_request_round_trips() {
    let path: String = "/a/path/that/spans/several/message/parts".repeat(3);
    let messages: Vec<Message> = FileSystemStatAtRequest::new(7, path.clone())
        .expect("valid request")
        .into_parts(ThreadIdentifier::from(TID), ProcessIdentifier::from(DAEMON), MessageType::Ipc)
        .expect("partition should succeed");
    assert!(messages.len() > 1, "the path should span several parts");
    let parts: Vec<SystemCallMessagePart> =
        extract_parts(messages, SystemCallMessageKind::FileSystemStatAtRequestPart);
    let request: FileSystemStatAtRequest =
        FileSystemStatAtRequest::from_parts(&parts).expect("reassembly should succeed");
    assert_eq!((request.dirfd, request.path), (7, path));
}

/// The path request rejects a path that is too long, and a path length that does not match.
#[test]
fn stat_at_request_rejects_invalid_paths() {
    let error: Error = FileSystemStatAtRequest::new(0, "x".repeat(PATH_MAX + 1))
        .expect_err("a path longer than PATH_MAX should be rejected");
    assert_eq!(error.code, ErrorCode::NameTooLong);

    let mut bytes: Vec<u8> = FileSystemStatAtRequest::new(0, "file".to_string())
        .expect("valid request")
        .to_bytes();
    bytes.push(b'x');
    assert!(FileSystemStatAtRequest::try_from_bytes(&bytes).is_err());
    bytes.truncate(FileSystemStatAtRequest::OFFSET_OF_PATH - 1);
    assert!(FileSystemStatAtRequest::try_from_bytes(&bytes).is_err());
}

/// The response spans several parts, which assemble back into the statistics.
#[test]
fn stat_response_round_trips() {
    let stats: FileSystemStatistics = FileSystemStatistics {
        f_bsize: 4096,
        f_blocks: u64::MAX,
        f_ffree: 3,
        f_namemax: 255,
        ..FileSystemStatistics::default()
    };
    let messages: Vec<Message> = FileSystemStatResponse::new(stats)
        .into_parts(ThreadIdentifier::from(TID), ProcessIdentifier::from(DAEMON), MessageType::Ipc)
        .expect("partition should succeed");
    assert!(messages.len() > 1, "the statistics should span several parts");
    let parts: Vec<SystemCallMessagePart> =
        extract_parts(messages, SystemCallMessageKind::FileSystemStatResponsePart);
    let response: FileSystemStatResponse =
        FileSystemStatResponse::from_parts(&parts).expect("reassembly should succeed");
    assert_eq!(response.stats, stats);
    assert!(FileSystemStatResponse::try_from_bytes(&stats.to_bytes()[1..]).is_err());
}
