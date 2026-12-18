// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use crate::{
    console_wait::BlockedConsoleReader,
    error::ResponseContext,
    pending::{
        PendingOp,
        PendingOpKind,
    },
    pipe_wait::{
        BlockedReader,
        BlockedWriter,
    },
};
use ::hostfs_api::OperationId;
use ::sys::{
    ExitStatus,
    ipc::{
        MessageReceiver,
        MessageType,
        RequestIdentifier,
    },
    pm::{
        ProcessIdentifier,
        ThreadIdentifier,
    },
};
use ::sysapi::fcntl::file_creation_flags::O_CREAT;
use ::syscall::{
    SystemCallMessage,
    SystemCallMessageKind,
    semaphore::message::{
        SemaphoreOpenRequest,
        SemaphoreRequest,
        SemaphoreResponse,
    },
};
use alloc::{
    string::String,
    vec,
};

/// Identifier of the pipe on which the test threads park.
const PIPE_ID: u64 = 5;

/// Identifiers of the requests that each test thread parks.
const PIPE_READ_REQUEST: RequestIdentifier = RequestIdentifier::from_raw(1);
const PIPE_WRITE_REQUEST: RequestIdentifier = RequestIdentifier::from_raw(2);
const CONSOLE_READ_REQUEST: RequestIdentifier = RequestIdentifier::from_raw(3);
const HOSTFS_REQUEST: RequestIdentifier = RequestIdentifier::from_raw(4);
const SEMAPHORE_WAIT_REQUEST: RequestIdentifier = RequestIdentifier::from_raw(5);
const SEMAPHORE_CANCEL_REQUEST: RequestIdentifier = RequestIdentifier::from_raw(6);

/// Address of the `sem_t` of the semaphore on which the test threads wait.
const SEMAPHORE_ADDRESS: u64 = 0x1000;

fn thread_termination_event(source: MessageSender, info: ThreadTerminationInfo) -> Message {
    let mut message: Message = Message {
        source,
        destination: MessageReceiver::new(ProcessIdentifier::VFSD, ThreadIdentifier::NONE),
        message_type: MessageType::ThreadTerminationEvent,
        ..Message::default()
    };
    let raw_info = info.to_ne_bytes();
    message.payload[..raw_info.len()].copy_from_slice(&raw_info);
    message
}

fn response_context(
    pid: ProcessIdentifier,
    tid: ThreadIdentifier,
    request_id: RequestIdentifier,
) -> ResponseContext {
    ResponseContext::new(MessageSender::new(pid, tid), request_id)
}

/// Parks a pipe read, a pipe write, a console read, and a hostfs operation of a thread.
fn park_requests(
    pid: ProcessIdentifier,
    tid: ThreadIdentifier,
    op_id: OperationId,
    pending: &mut PendingQueue,
    console_wait: &mut ConsoleWaitTable,
    pipe_wait: &mut PipeWaitTable,
) {
    pipe_wait
        .park_reader(
            PIPE_ID,
            BlockedReader {
                response_context: response_context(pid, tid, PIPE_READ_REQUEST),
                source_tid: tid,
                source_pid: pid,
                fd: 3,
                count: 1,
                error: None,
            },
        )
        .expect("the pipe wait table should take the read");
    pipe_wait
        .park_writer(
            PIPE_ID,
            BlockedWriter {
                response_context: response_context(pid, tid, PIPE_WRITE_REQUEST),
                source_tid: tid,
                source_pid: pid,
                fd: 4,
                data: vec![0xa7],
                written: 0,
                total: 1,
            },
        )
        .expect("the pipe wait table should take the write");
    console_wait
        .park(BlockedConsoleReader {
            response_context: response_context(pid, tid, CONSOLE_READ_REQUEST),
            source_pid: pid,
            source_tid: tid,
            fd: 0,
            count: 1,
            error: None,
        })
        .expect("the console wait table should take the read");
    pending
        .insert(
            op_id,
            PendingOp {
                response_context: response_context(pid, tid, HOSTFS_REQUEST),
                source_tid: tid,
                source_pid: pid,
                kind: PendingOpKind::Mkdir,
            },
        )
        .expect("the pending table should have room");
}

/// Sends a request of kind `kind` of thread `tid` of `pid` on the semaphore of the tests, and
/// returns the response to send at once, if any.
fn semaphore_request(
    pid: ProcessIdentifier,
    tid: ThreadIdentifier,
    kind: SystemCallMessageKind,
    request_id: RequestIdentifier,
    target: RequestIdentifier,
) -> Option<Message> {
    let message: Message = SemaphoreRequest::build(tid, kind, SEMAPHORE_ADDRESS, target);
    let message: SystemCallMessage =
        SystemCallMessage::try_from_bytes(message.payload).expect("request should decode");
    let request: SemaphoreRequest = SemaphoreRequest::from_bytes(message.payload);
    handler::semaphore::handle_request(response_context(pid, tid, request_id), kind, request)
}

/// Cancels the `sem_wait()` of thread `tid` of `pid`, and returns whether it was still queued.
fn cancel_semaphore_wait(pid: ProcessIdentifier, tid: ThreadIdentifier) -> bool {
    let kind: SystemCallMessageKind = SystemCallMessageKind::SemaphoreWaitCancelRequest;
    let response: Message =
        semaphore_request(pid, tid, kind, SEMAPHORE_CANCEL_REQUEST, SEMAPHORE_WAIT_REQUEST)
            .expect("the cancellation should be answered");
    let message: SystemCallMessage =
        SystemCallMessage::try_from_bytes(response.payload).expect("response should decode");
    SemaphoreResponse::from_bytes(message.payload).value() != 0
}

#[test]
fn only_kernel_thread_termination_is_accepted() {
    let process: ProcessIdentifier = ProcessIdentifier::from(10);
    let thread: ThreadIdentifier = ThreadIdentifier::from(20);
    let info: ThreadTerminationInfo =
        ThreadTerminationInfo::new(process, thread, ExitStatus::from(0x0102_0304_u32));
    let event: Message = thread_termination_event(MessageSender::KERNEL, info);
    assert_eq!(parse_thread_termination(&event).expect("kernel event should parse"), info);

    let mut assemblers: BTreeMap<AssemblerKey, AssemblerEntry> = BTreeMap::new();
    let mut pending: PendingQueue = PendingQueue::new();
    let mut console_wait: ConsoleWaitTable = ConsoleWaitTable::new();
    let mut pipe_wait: PipeWaitTable = PipeWaitTable::new();
    let op_id: OperationId = OperationId::from_raw(7);
    park_requests(process, thread, op_id, &mut pending, &mut console_wait, &mut pipe_wait);

    // A process may send vfsd a message of this type, but the kernel stamps its real identity.
    let forged: Message =
        thread_termination_event(MessageSender::new(process, ThreadIdentifier::from(21)), info);
    let error: Error = handle_thread_termination(
        &forged,
        &mut assemblers,
        &mut pending,
        &mut console_wait,
        &mut pipe_wait,
    )
    .expect_err("a forged event should be rejected");

    assert_eq!(error.code, ErrorCode::PermissionDenied);
    assert!(pending.get_mut(op_id).is_some(), "the hostfs operation should stay pending");
    assert_eq!(pipe_wait.cancel(process, thread, PIPE_READ_REQUEST), Some((PIPE_ID, 0)));
    assert!(console_wait.cancel(process, thread, CONSOLE_READ_REQUEST));
}

#[test]
fn thread_termination_reclaims_only_the_terminated_thread() {
    let process: ProcessIdentifier = ProcessIdentifier::from(10);
    let terminated: ThreadIdentifier = ThreadIdentifier::from(20);
    let sibling: ThreadIdentifier = ThreadIdentifier::from(21);
    let mut assemblers: BTreeMap<AssemblerKey, AssemblerEntry> = BTreeMap::new();
    let mut pending: PendingQueue = PendingQueue::new();
    let mut console_wait: ConsoleWaitTable = ConsoleWaitTable::new();
    let mut pipe_wait: PipeWaitTable = PipeWaitTable::new();
    let terminated_op: OperationId = OperationId::from_raw(7);
    let sibling_op: OperationId = OperationId::from_raw(8);
    park_requests(
        process,
        terminated,
        terminated_op,
        &mut pending,
        &mut console_wait,
        &mut pipe_wait,
    );
    park_requests(process, sibling, sibling_op, &mut pending, &mut console_wait, &mut pipe_wait);

    // Serving the requests that waited behind the dropped ones takes kernel calls, which the host
    // lacks, so only the purge runs here.
    let (pipes, console): (BTreeSet<u64>, bool) = purge_thread_requests(
        process,
        terminated,
        &mut assemblers,
        &mut pending,
        &mut console_wait,
        &mut pipe_wait,
    );

    assert_eq!(pipes, BTreeSet::from([PIPE_ID]), "the pipe that lost requests should be reported");
    assert!(console, "the dropped console read should be reported");
    // The operation of the terminated thread keeps its identifier as a tombstone, so that its late
    // reply completes nothing.
    assert!(pending.get_mut(terminated_op).is_none(), "the operation should be abandoned");
    assert!(pending.discard_abandoned_operation(terminated_op), "the operation should be buried");
    assert_eq!(pipe_wait.cancel(process, terminated, PIPE_READ_REQUEST), None);
    assert_eq!(pipe_wait.cancel(process, terminated, PIPE_WRITE_REQUEST), None);
    assert!(!console_wait.cancel(process, terminated, CONSOLE_READ_REQUEST));

    assert!(pending.get_mut(sibling_op).is_some(), "the sibling operation should stay pending");
    assert_eq!(pipe_wait.cancel(process, sibling, PIPE_READ_REQUEST), Some((PIPE_ID, 0)));
    assert_eq!(pipe_wait.cancel(process, sibling, PIPE_WRITE_REQUEST), Some((PIPE_ID, 0)));
    assert!(console_wait.cancel(process, sibling, CONSOLE_READ_REQUEST));
}

#[test]
fn thread_termination_drops_the_semaphore_waits_of_the_thread() {
    // The tests share the semaphores of the daemon, so this one uses a process of its own.
    let process: ProcessIdentifier = ProcessIdentifier::from(12);
    let terminated: ThreadIdentifier = ThreadIdentifier::from(30);
    let sibling: ThreadIdentifier = ThreadIdentifier::from(31);
    let open: SemaphoreOpenRequest = SemaphoreOpenRequest {
        oflag: O_CREAT,
        value: 0,
        address: SEMAPHORE_ADDRESS,
        name: String::from("thread-exit"),
    };
    let context: ResponseContext = response_context(process, sibling, SEMAPHORE_WAIT_REQUEST);
    let opened: Message = handler::semaphore::handle_open(context, open);
    let status: i32 = opened.status;
    assert_eq!(status, 0, "the semaphore should open");
    for tid in [terminated, sibling] {
        let kind: SystemCallMessageKind = SystemCallMessageKind::SemaphoreWaitRequest;
        let queued: Option<Message> =
            semaphore_request(process, tid, kind, SEMAPHORE_WAIT_REQUEST, RequestIdentifier::NONE);
        assert!(queued.is_none(), "the wait should be queued");
    }

    purge_thread_requests(
        process,
        terminated,
        &mut BTreeMap::new(),
        &mut PendingQueue::new(),
        &mut ConsoleWaitTable::new(),
        &mut PipeWaitTable::new(),
    );

    assert!(!cancel_semaphore_wait(process, terminated), "the wait should be dropped");
    assert!(cancel_semaphore_wait(process, sibling), "the sibling wait should stay queued");
}
