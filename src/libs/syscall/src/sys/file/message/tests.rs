// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use ::sysapi::sys_file::LOCK_UN;

/// Decodes the system call message that `message` carries.
fn decode(message: &Message) -> SystemCallMessage {
    SystemCallMessage::try_from_bytes(message.payload).expect("message should decode")
}

/// Tests that only a request for a lock without `LOCK_NB` may wait.
#[test]
fn only_blocking_locks_wait() {
    assert!(FileLockRequest::waits(LOCK_SH), "a shared lock waits");
    assert!(FileLockRequest::waits(LOCK_EX), "an exclusive lock waits");
    assert!(!FileLockRequest::waits(LOCK_SH | LOCK_NB), "LOCK_NB never waits");
    assert!(!FileLockRequest::waits(LOCK_EX | LOCK_NB), "LOCK_NB never waits");
    assert!(!FileLockRequest::waits(LOCK_UN), "an unlock never waits");
    assert!(!FileLockRequest::waits(0), "no operation never waits");
}

/// Tests that requests and responses round trip.
#[test]
fn messages_round_trip() {
    let tid: ThreadIdentifier = ThreadIdentifier::from(7);
    let target: RequestIdentifier = RequestIdentifier::from_raw(42);
    let kind: SystemCallMessageKind = SystemCallMessageKind::FileLockCancelRequest;
    let message: SystemCallMessage = decode(&FileLockRequest::build(tid, kind, 5, LOCK_EX, target));
    assert_eq!(message.kind(), kind, "the request should keep its kind");
    let request: FileLockRequest = FileLockRequest::from_bytes(message.payload);
    assert_eq!((request.fd(), request.operation()), (5, LOCK_EX), "the request should round trip");
    assert_eq!(request.target(), target, "the target should round trip");

    let kind: SystemCallMessageKind = SystemCallMessageKind::FileLockCancelResponse;
    let message: SystemCallMessage = decode(&FileLockResponse::build(tid, kind, 1));
    assert_eq!(message.kind(), kind, "the response should keep its kind");
    assert_eq!(FileLockResponse::from_bytes(message.payload).value(), 1, "the value should stay");
}
