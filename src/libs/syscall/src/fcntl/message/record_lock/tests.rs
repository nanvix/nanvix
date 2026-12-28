// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use ::sysapi::fcntl::{
    file_control_request::{
        F_GETLK,
        F_SETLK,
    },
    file_lock_type::F_UNLCK,
};

/// Decodes the system call message that `message` carries.
fn decode(message: &Message) -> SystemCallMessage {
    SystemCallMessage::try_from_bytes(message.payload).expect("message should decode")
}

/// Tests that only a request of `F_SETLKW` that sets a lock may wait.
#[test]
fn only_blocking_locks_wait() {
    assert!(RecordLockRequest::waits(F_SETLKW, F_RDLCK), "a read lock waits");
    assert!(RecordLockRequest::waits(F_SETLKW, F_WRLCK), "a write lock waits");
    assert!(!RecordLockRequest::waits(F_SETLKW, F_UNLCK), "an unlock never waits");
    assert!(!RecordLockRequest::waits(F_SETLKW, 42), "an invalid type never waits");
    assert!(!RecordLockRequest::waits(F_SETLK, F_WRLCK), "F_SETLK never waits");
    assert!(!RecordLockRequest::waits(F_GETLK, F_WRLCK), "F_GETLK never waits");
}

/// Tests that requests and responses round trip.
#[test]
fn messages_round_trip() {
    let tid: ThreadIdentifier = ThreadIdentifier::from(7);
    let target: RequestIdentifier = RequestIdentifier::from_raw(42);
    let lock: flock = flock {
        l_type: F_WRLCK,
        l_whence: 1,
        l_start: -3,
        l_len: off_t::MAX,
        l_pid: 0,
    };
    let kind: SystemCallMessageKind = SystemCallMessageKind::RecordLockRequest;
    let message: SystemCallMessage =
        decode(&RecordLockRequest::build(tid, kind, 5, F_SETLKW, &lock, target));
    assert_eq!(message.kind(), kind, "the request should keep its kind");
    let request: RecordLockRequest = RecordLockRequest::from_bytes(message.payload);
    assert_eq!((request.fd(), request.command()), (5, F_SETLKW), "the request should round trip");
    let decoded: flock = request.lock();
    let fields = |lock: flock| (lock.l_type, lock.l_whence, lock.l_start, lock.l_len, lock.l_pid);
    assert_eq!(fields(decoded), fields(lock), "the lock should round trip");
    assert_eq!(request.target(), target, "the target should round trip");

    let held: flock = flock {
        l_type: F_RDLCK,
        l_whence: FROM_START,
        l_start: 10,
        l_len: 0,
        l_pid: 99,
    };
    let kind: SystemCallMessageKind = SystemCallMessageKind::RecordLockCancelResponse;
    let message: SystemCallMessage = decode(&RecordLockResponse::build(tid, kind, true, &held));
    assert_eq!(message.kind(), kind, "the response should keep its kind");
    let response: RecordLockResponse = RecordLockResponse::from_bytes(message.payload);
    assert!(response.waited(), "the flag should round trip");
    assert_eq!(fields(response.lock()), fields(held), "the reported lock should round trip");
}
