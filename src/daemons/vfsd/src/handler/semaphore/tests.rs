// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use ::alloc::string::{
    String,
    ToString,
};
use ::sys::ipc::RequestIdentifier;
use ::sysapi::{
    fcntl::file_creation_flags::{
        O_CREAT,
        O_EXCL,
    },
    ffi::c_int,
    limits::NAME_MAX,
};
use ::syscall::SystemCallMessage;

/// Answer of the daemon to a request: the kind and the value of the response, or an error.
type Answer = Result<(SystemCallMessageKind, u64), ErrorCode>;

/// Returns the routing metadata of a request of process `pid`. The tests share the table of the
/// daemon, so each one uses its own processes and names.
fn caller(pid: i32) -> ResponseContext {
    let sender: MessageSender =
        MessageSender::new(ProcessIdentifier::from(pid), ThreadIdentifier::from(pid));
    ResponseContext::new(sender, RequestIdentifier::from_raw(1))
}

/// Decodes a response.
fn answer(response: &Message) -> Answer {
    if response.status != 0 {
        return Err(ErrorCode::try_from(response.status).expect("response should carry an error"));
    }
    let message: SystemCallMessage =
        SystemCallMessage::try_from_bytes(response.payload).expect("response should decode");
    Ok((message.kind(), SemaphoreResponse::from_bytes(message.payload).value()))
}

/// Sends a request of `sem_open()` of `pid` with the value 1, which offers `address`.
fn open(pid: i32, name: &str, oflag: c_int, address: u64) -> Answer {
    let name: String = name.to_string();
    let request: SemaphoreOpenRequest = SemaphoreOpenRequest {
        oflag,
        value: 1,
        address,
        name,
    };
    answer(&handle_open(caller(pid), request))
}

/// Sends a request of `sem_unlink()`.
fn unlink(name: &str) -> Answer {
    let name: String = name.to_string();
    answer(&handle_unlink(caller(1), SemaphoreUnlinkRequest { name }))
}

/// Sends a request of kind `kind` of `pid` on the semaphore that it has open at `address`.
fn request(pid: i32, kind: SystemCallMessageKind, address: u64) -> Answer {
    let tid: ThreadIdentifier = ThreadIdentifier::from(pid);
    let message: Message = SemaphoreRequest::build(tid, kind, address, RequestIdentifier::NONE);
    let message: SystemCallMessage =
        SystemCallMessage::try_from_bytes(message.payload).expect("request should decode");
    let request: SemaphoreRequest = SemaphoreRequest::from_bytes(message.payload);
    answer(&handle_request(caller(pid), kind, request).expect("request should be answered"))
}

#[test]
fn requests_on_an_open_semaphore_are_answered_at_once() {
    use SystemCallMessageKind::*;
    let pid: i32 = 101;
    let opened: Answer = open(pid, "/handler-a", O_CREAT | O_EXCL, 0x1000);
    assert_eq!(opened, Ok((SemaphoreOpenResponse, 0x1000)));
    assert_eq!(open(pid, "handler-a", 0, 0x2000), Ok((SemaphoreOpenResponse, 0x1000)), "reopen");
    assert_eq!(request(pid, SemaphoreTryWaitRequest, 0x1000), Ok((SemaphoreTryWaitResponse, 0)));
    assert_eq!(request(pid, SemaphoreTryWaitRequest, 0x1000), Err(ErrorCode::TryAgain));
    assert_eq!(request(pid, SemaphorePostRequest, 0x1000), Ok((SemaphorePostResponse, 0)));
    let value: Answer = request(pid, SemaphoreGetValueRequest, 0x1000);
    assert_eq!(value, Ok((SemaphoreGetValueResponse, 1)));
    let cancelled: Answer = request(pid, SemaphoreWaitCancelRequest, 0x1000);
    assert_eq!(cancelled, Ok((SemaphoreWaitCancelResponse, 0)), "no wait to cancel");
    assert_eq!(request(pid, SemaphoreCloseRequest, 0x1000), Ok((SemaphoreCloseResponse, 0)));
    assert_eq!(request(pid, SemaphoreCloseRequest, 0x1000), Ok((SemaphoreCloseResponse, 1)));
    assert_eq!(request(pid, SemaphoreGetValueRequest, 0x1000), Err(ErrorCode::InvalidArgument));
    assert_eq!(request(pid, SemaphoreOpenResponse, 0x1000), Err(ErrorCode::InvalidMessage));
    assert_eq!(unlink("/handler-a"), Ok((SemaphoreUnlinkResponse, 0)));
    assert_eq!(unlink("/handler-a"), Err(ErrorCode::NoSuchEntry));
}

#[test]
fn names_are_checked_again() {
    assert_eq!(open(102, "/a/b", O_CREAT, 0x1000), Err(ErrorCode::InvalidArgument));
    assert_eq!(open(102, "/", O_CREAT, 0x1000), Err(ErrorCode::InvalidArgument));
    assert_eq!(unlink(&"n".repeat(NAME_MAX + 1)), Err(ErrorCode::NameTooLong));
}

#[test]
fn fork_and_exit_share_and_release_semaphores() {
    use SystemCallMessageKind::*;
    let (parent, child): (i32, i32) = (103, 104);
    let opened: Answer = open(parent, "/handler-b", O_CREAT, 0x1000);
    assert_eq!(opened, Ok((SemaphoreOpenResponse, 0x1000)));
    fork(ProcessIdentifier::from(parent), ProcessIdentifier::from(child));
    release_process(ProcessIdentifier::from(parent));
    assert_eq!(request(parent, SemaphorePostRequest, 0x1000), Err(ErrorCode::InvalidArgument));
    let value: Answer = request(child, SemaphoreGetValueRequest, 0x1000);
    assert_eq!(value, Ok((SemaphoreGetValueResponse, 1)), "the child inherits the semaphore");
    assert_eq!(unlink("/handler-b"), Ok((SemaphoreUnlinkResponse, 0)));
    release_process(ProcessIdentifier::from(child));
    let value: Answer = request(child, SemaphoreGetValueRequest, 0x1000);
    assert_eq!(value, Err(ErrorCode::InvalidArgument), "exit closes the semaphore");
}
