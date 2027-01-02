// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use crate::host_io::SnapshotCheck;
use ::syscall::{
    netinet::in_::{
        Ipv4Addr,
        Protocol,
        SocketAddrV4,
    },
    session::{
        SessionCommand,
        SessionEvent,
        SessionExecAssembler,
        SessionExecRequest,
    },
    sys::socket::{
        AddressFamily,
        SocketAddr,
        SocketAddress,
        SocketType,
        message::{
            BindSocketRequest,
            CreateSocketRequest,
            CreateSocketResponse,
            SocketCancel,
        },
    },
    unistd::message::CloseRequest,
};

#[tokio::test]
async fn shutdown_requests_vcpu_stop_and_waits_for_completion() {
    let (io_cmd_tx, mut io_cmd_rx) = mpsc::channel(1);
    let (_io_resp_tx, io_resp_rx) = mpsc::channel(1);
    let (requested_tx, requested_rx) = tokio::sync::oneshot::channel();
    let (exit_tx, exit_rx) = tokio::sync::oneshot::channel();
    let handle: StandaloneVmHandle = StandaloneVmHandle {
        vmm_handle: tokio::spawn(async move {
            assert!(matches!(io_cmd_rx.recv().await, Some(IoControlCommand::Shutdown)));
            requested_tx.send(()).expect("shutdown observer");
            exit_rx.await.expect("VM exit signal");
            Ok(7)
        }),
        io_handle: tokio::spawn(async {}),
        watchdog_handle: tokio::spawn(::std::future::pending()),
        _io_cmd_tx: io_cmd_tx,
        _io_resp_rx: io_resp_rx,
        signal_requests: closed_signal_requests(),
        session: None,
        #[cfg(feature = "profile-time")]
        perf_timings: PerfTimings::new(),
    };
    let shutdown: JoinHandle<Result<u16>> = tokio::spawn(handle.shutdown());
    tokio::time::timeout(REPLY_TIMEOUT, requested_rx)
        .await
        .expect("shutdown must reach the orchestrator")
        .expect("shutdown request");
    assert!(!shutdown.is_finished(), "shutdown must join the running VM");
    exit_tx.send(()).expect("release VM");
    assert_eq!(
        tokio::time::timeout(REPLY_TIMEOUT, shutdown)
            .await
            .expect("shutdown must finish")
            .expect("shutdown task")
            .expect("VM exit"),
        7
    );
}

#[tokio::test]
async fn controller_aborts_vm_while_handle_waits() {
    let (io_cmd_tx, _io_cmd_rx) = mpsc::channel(1);
    let (_io_resp_tx, io_resp_rx) = mpsc::channel(1);
    let handle: StandaloneVmHandle = StandaloneVmHandle {
        vmm_handle: tokio::spawn(::std::future::pending::<Result<u16>>()),
        io_handle: tokio::spawn(::std::future::pending::<()>()),
        watchdog_handle: tokio::spawn(::std::future::pending::<()>()),
        _io_cmd_tx: io_cmd_tx,
        _io_resp_rx: io_resp_rx,
        signal_requests: closed_signal_requests(),
        session: None,
        #[cfg(feature = "profile-time")]
        perf_timings: PerfTimings::new(),
    };
    let controller: StandaloneVmController = handle.controller();
    let wait: JoinHandle<Result<u16>> = tokio::spawn(handle.wait());

    controller.abort();

    let result: Result<u16> = tokio::time::timeout(REPLY_TIMEOUT, wait)
        .await
        .expect("wait must finish once the VM is aborted")
        .expect("wait task");
    assert!(result.is_err(), "an aborted VM must not report an exit status");
}

#[tokio::test]
async fn controller_stop_is_acknowledged_only_while_orchestrator_runs() {
    let (io_cmd_tx, mut io_cmd_rx) = mpsc::channel(1);
    let (_io_resp_tx, io_resp_rx) = mpsc::channel(1);
    let handle: StandaloneVmHandle = StandaloneVmHandle {
        vmm_handle: tokio::spawn(async { Ok(0) }),
        io_handle: tokio::spawn(async {}),
        watchdog_handle: tokio::spawn(async {}),
        _io_cmd_tx: io_cmd_tx,
        _io_resp_rx: io_resp_rx,
        signal_requests: closed_signal_requests(),
        session: None,
        #[cfg(feature = "profile-time")]
        perf_timings: PerfTimings::new(),
    };
    let controller: StandaloneVmController = handle.controller();

    // A running orchestrator takes the request, and acknowledges it.
    let acknowledged: oneshot::Receiver<()> = controller.request_stop().expect("request queued");
    if let Ok(IoControlCommand::Stop(acknowledgment)) = io_cmd_rx.try_recv() {
        let _ = acknowledgment.send(());
    }
    assert!(acknowledged.await.is_ok(), "the orchestrator must get the request");

    // An orchestrator that shut down drops the requests that it did not take, unacknowledged.
    let acknowledged: oneshot::Receiver<()> = controller.request_stop().expect("request queued");
    drop(io_cmd_rx);
    assert!(acknowledged.await.is_err(), "a VM that has shut down cannot be stopped");
    assert!(controller.request_stop().is_none(), "the orchestrator no longer takes requests");
    drop(handle);
}

#[tokio::test]
async fn io_handler_routes_signal_acknowledgments() {
    let mut harness: IoHandlerHarness = IoHandlerHarness::spawn();

    // The guest kernel gets each request, which counts as a frame sent to the guest, and the I/O
    // handler routes its acknowledgment, which carries the outcome of the delivery, to the request.
    for (sent, (error, expected)) in [
        (None, SignalAcknowledgment::Delivered),
        (Some(ErrorCode::NoSuchProcess), SignalAcknowledgment::NoInitialProcess),
        (
            Some(ErrorCode::InvalidArgument),
            SignalAcknowledgment::Failed(ErrorCode::InvalidArgument),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let acknowledged: oneshot::Receiver<SignalAcknowledgment> =
            harness.signal_requests.send(15).expect("request sent");
        assert_eq!(harness.counters.get_io_handler_messages_sent(), sent + 1);
        let request: Option<HostSignalRequest> = match harness.recv().await {
            IkcFrame::Message(message) => HostSignalRequest::from_message(&message),
            _ => None,
        };
        let request: HostSignalRequest = request.expect("the guest must get the request");
        assert_eq!(request.signal, 15);
        let response: HostSignalResponse = HostSignalResponse {
            id: request.id,
            error,
        };
        harness
            .send(IkcFrame::Message(response.into_message()))
            .await;
        let acknowledgment: SignalAcknowledgment =
            tokio::time::timeout(REPLY_TIMEOUT, acknowledged)
                .await
                .expect("acknowledgment must arrive")
                .expect("acknowledgment channel");
        assert_eq!(acknowledgment, expected);
    }
    harness.shutdown().await;
}

#[tokio::test]
async fn aborted_io_handler_fails_pending_signals() {
    let harness: IoHandlerHarness = IoHandlerHarness::spawn();
    let acknowledged: oneshot::Receiver<SignalAcknowledgment> =
        harness.signal_requests.send(15).expect("request sent");

    // The handler has not run yet, so the abort drops it before its first poll: the guest sends no
    // more acknowledgments, so the pending request fails, and so does every later one.
    harness.handler.abort();
    let acknowledgment: Result<SignalAcknowledgment, oneshot::error::RecvError> =
        tokio::time::timeout(REPLY_TIMEOUT, acknowledged)
            .await
            .expect("an aborted I/O handler must fail its pending signals");
    assert!(acknowledgment.is_err(), "an aborted I/O handler cannot acknowledge a signal");
    assert!(harness.signal_requests.send(15).is_none());
}

/// Returns signal requests of a guest that no longer runs.
fn closed_signal_requests() -> Arc<SignalRequests> {
    Arc::new(SignalRequests::new(
        mpsc::channel::<IkcFrame>(1).0.downgrade(),
        MessageCounters::new(),
    ))
}

fn test_pid() -> ProcessIdentifier {
    ProcessIdentifier::from(10)
}

fn pending_request(tid: ThreadIdentifier, request_id: u32) -> PendingBulkRequest {
    pending_request_with_header(tid, request_id, SystemCallMessageKind::WriteRequest)
}

fn pending_request_with_header(
    tid: ThreadIdentifier,
    request_id: u32,
    header: SystemCallMessageKind,
) -> PendingBulkRequest {
    let message: SystemCallMessage =
        SystemCallMessage::new(header, [0u8; SystemCallMessage::PAYLOAD_SIZE]);
    let mut outer: Message = Message::new(
        MessageSender::KERNEL,
        MessageReceiver::KERNEL,
        MessageType::Ikc,
        None,
        message.into_bytes(),
    );
    RequestIdentifier::from_raw(request_id).write_to(&mut outer);
    let message: SystemCallMessage =
        SystemCallMessage::try_from_bytes(outer.payload).expect("message should decode");
    PendingBulkRequest {
        source: MessageSender::new(test_pid(), tid),
        message,
        queued_at: Instant::now(),
    }
}

fn bulk(tid: ThreadIdentifier, request_id: u32) -> DataChunk {
    let header: DataChunkHeader = DataChunkHeader::new_tagged(
        test_pid(),
        tid,
        ProcessIdentifier::KERNEL,
        ThreadIdentifier::KERNEL,
        0,
        0,
        request_id,
    );
    DataChunk::new(header, Vec::new())
}

#[test]
fn bulk_request_matching_handles_cross_thread_interleaving() {
    let first_tid: ThreadIdentifier = ThreadIdentifier::from(20);
    let second_tid: ThreadIdentifier = ThreadIdentifier::from(21);
    let mut pending: Vec<PendingBulkRequest> = vec![
        pending_request(first_tid, 1),
        pending_request(second_tid, 2),
    ];

    let selected: PendingBulkRequest = take_pending_bulk_request(&mut pending, &bulk(first_tid, 1))
        .expect("first thread should have a pending bulk request");
    let selected_id: u32 = selected.message.request_id().raw();
    assert_eq!(selected_id, 1);
    assert_eq!(pending.len(), 1);
    let remaining_id: u32 = pending[0].message.request_id().raw();
    assert_eq!(remaining_id, 2);
}

#[test]
fn bulk_request_matching_uses_lifo_order_for_nested_thread_requests() {
    let tid: ThreadIdentifier = ThreadIdentifier::from(20);
    let mut pending: Vec<PendingBulkRequest> =
        vec![pending_request(tid, 1), pending_request(tid, 2)];

    let selected: PendingBulkRequest = take_pending_bulk_request(&mut pending, &bulk(tid, 2))
        .expect("nested request should have a pending bulk frame");
    let selected_id: u32 = selected.message.request_id().raw();
    assert_eq!(selected_id, 2);
    assert_eq!(pending.len(), 1);
    let remaining_id: u32 = pending[0].message.request_id().raw();
    assert_eq!(remaining_id, 1);
}

#[test]
fn pending_bulk_request_queue_is_bounded() {
    let tid: ThreadIdentifier = ThreadIdentifier::from(20);
    let mut pending: Vec<PendingBulkRequest> = Vec::new();
    for request_id in 0..=MAX_ORDINARY_PENDING_BULK_REQUESTS {
        let request_id: u32 =
            u32::try_from(request_id).expect("pending request bound should fit u32");
        let result: Result<(), PendingBulkRequest> =
            queue_pending_bulk_request(&mut pending, pending_request(tid, request_id));
        if request_id
            < u32::try_from(MAX_ORDINARY_PENDING_BULK_REQUESTS)
                .expect("pending request bound should fit u32")
        {
            assert!(result.is_ok());
        } else {
            assert!(result.is_err());
        }
    }

    assert_eq!(pending.len(), MAX_ORDINARY_PENDING_BULK_REQUESTS);
    let first_id: u32 = pending[0].message.request_id().raw();
    assert_eq!(first_id, 0);
    let last_id: u32 = pending[MAX_ORDINARY_PENDING_BULK_REQUESTS - 1]
        .message
        .request_id()
        .raw();
    let expected_last: u32 = u32::try_from(MAX_ORDINARY_PENDING_BULK_REQUESTS - 1)
        .expect("pending request bound should fit u32");
    assert_eq!(last_id, expected_last);

    for index in 0..::sys::ipc::MAX_ACTIVE_REQUESTS {
        let request_id: u32 = u32::try_from(index).expect("active request bound should fit u32");
        let poll: PendingBulkRequest =
            pending_request_with_header(tid, request_id, SystemCallMessageKind::PollInputRequest);
        assert!(queue_pending_bulk_request(&mut pending, poll).is_ok());
    }
    assert_eq!(pending.len(), MAX_PENDING_BULK_REQUESTS);

    let excess_poll: PendingBulkRequest =
        pending_request_with_header(tid, u32::MAX, SystemCallMessageKind::PollInputRequest);
    assert!(queue_pending_bulk_request(&mut pending, excess_poll).is_err());
}

#[test]
fn pending_bulk_request_expiration_removes_only_expired_requests() {
    let tid: ThreadIdentifier = ThreadIdentifier::from(20);
    let now: Instant = Instant::now();
    let mut expired_request: PendingBulkRequest = pending_request(tid, 1);
    expired_request.queued_at = now - PENDING_BULK_REQUEST_TIMEOUT;
    let mut fresh_request: PendingBulkRequest = pending_request(tid, 2);
    fresh_request.queued_at = now;
    let mut poll_request: PendingBulkRequest =
        pending_request_with_header(tid, 3, SystemCallMessageKind::PollInputRequest);
    poll_request.queued_at = now - PENDING_BULK_REQUEST_TIMEOUT;
    let mut pending: Vec<PendingBulkRequest> = vec![expired_request, fresh_request, poll_request];

    let expired: Vec<PendingBulkRequest> = expire_pending_bulk_requests(&mut pending);

    assert_eq!(expired.len(), 1);
    let expired_id: u32 = expired[0].message.request_id().raw();
    assert_eq!(expired_id, 1);
    assert_eq!(pending.len(), 2);
    let pending_id: u32 = pending[0].message.request_id().raw();
    assert_eq!(pending_id, 2);
    let poll_id: u32 = pending[1].message.request_id().raw();
    assert_eq!(poll_id, 3);
}

/// Maximum time a test waits for the I/O handler to reply to a guest frame.
const REPLY_TIMEOUT: Duration = Duration::from_secs(5);

/// Number of bytes requested by test pulls.
const PULL_LEN: u32 = 16;

/// Guest-side channels of an I/O handler running without HostFS, and without networking unless
/// asked to.
struct IoHandlerHarness {
    guest_tx: mpsc::Sender<IkcFrame>,
    guest_rx: mpsc::Receiver<IkcFrame>,
    output_rx: mpsc::Receiver<Vec<u8>>,
    error_rx: Option<mpsc::Receiver<Vec<u8>>>,
    input_tx: mpsc::Sender<Vec<u8>>,
    counters: MessageCounters,
    signal_requests: Arc<SignalRequests>,
    host_io: HostIo,
    session: StandaloneVmSession,
    handler: JoinHandle<()>,
}

impl IoHandlerHarness {
    fn spawn() -> Self {
        Self::spawn_with_stderr(false)
    }

    /// Spawns an I/O handler that keeps the guest's stderr apart from its stdout, if asked to.
    fn spawn_with_stderr(separate_stderr: bool) -> Self {
        Self::spawn_with(separate_stderr, NetworkingMode::Disabled, true)
    }

    /// Spawns an I/O handler that serves the networking calls of the guest with a network daemon
    /// of its own, which exposes no guest endpoint.
    fn spawn_with_networking() -> Self {
        Self::spawn_with(false, NetworkingMode::Enabled, true)
    }

    /// Spawns an I/O handler that keeps the guest's stderr apart from its stdout, if asked to, with
    /// `networking_mode`, and whose console is a terminal, or a pipe.
    fn spawn_with(separate_stderr: bool, networking_mode: NetworkingMode, terminal: bool) -> Self {
        let (guest_tx, vm_stdout_rx): (mpsc::Sender<IkcFrame>, mpsc::Receiver<IkcFrame>) =
            mpsc::channel(CHANNEL_CAPACITY);
        let (vm_stdin_tx, guest_rx): (mpsc::Sender<IkcFrame>, mpsc::Receiver<IkcFrame>) =
            mpsc::channel(CHANNEL_CAPACITY);
        let (output_tx, output_rx): (mpsc::Sender<Vec<u8>>, mpsc::Receiver<Vec<u8>>) =
            mpsc::channel(CHANNEL_CAPACITY);
        let (error_tx, error_rx): (mpsc::Sender<Vec<u8>>, mpsc::Receiver<Vec<u8>>) =
            mpsc::channel(CHANNEL_CAPACITY);
        let (input_tx, input_rx): (mpsc::Sender<Vec<u8>>, mpsc::Receiver<Vec<u8>>) =
            mpsc::channel(CHANNEL_CAPACITY);
        let counters: MessageCounters = MessageCounters::new();
        let signal_requests: Arc<SignalRequests> =
            Arc::new(SignalRequests::new(vm_stdin_tx.downgrade(), counters.clone()));
        let host_io: HostIo = HostIo::new(counters.clone());
        let (session_relay, session): (SessionRelay, StandaloneVmSession) =
            StandaloneVmSession::channel(
                vm_stdin_tx.downgrade(),
                counters.clone(),
                host_io.clone(),
            );
        let handler: JoinHandle<()> = tokio::spawn(standalone_io_handler(
            vm_stdout_rx,
            vm_stdin_tx,
            output_tx,
            separate_stderr.then_some(error_tx),
            input_rx,
            terminal,
            counters.clone(),
            networking_mode,
            HostFilter::default(),
            HostIngress::default(),
            Vec::new(),
            Vec::new(),
            IoSignalRequests(signal_requests.clone()),
            host_io.clone(),
            session_relay,
        ));
        Self {
            guest_tx,
            guest_rx,
            output_rx,
            error_rx: separate_stderr.then_some(error_rx),
            input_tx,
            counters,
            signal_requests,
            host_io,
            session,
            handler,
        }
    }

    async fn send(&self, frame: IkcFrame) {
        self.guest_tx
            .send(frame)
            .await
            .expect("I/O handler should accept guest frames");
    }

    async fn recv(&mut self) -> IkcFrame {
        tokio::time::timeout(REPLY_TIMEOUT, self.guest_rx.recv())
            .await
            .expect("I/O handler should reply before the timeout")
            .expect("I/O handler should keep its guest channel open")
    }

    /// Receives the next reply of the host, which must be a message, and counts it as received, as
    /// the vCPU does.
    async fn recv_message(&mut self) -> Message {
        let reply: Option<Message> = match self.recv().await {
            IkcFrame::Message(reply) => Some(reply),
            IkcFrame::Bulk(_) => None,
        };
        self.counters.increment_vmm_thread_messages_received();
        reply.expect("the host should reply with a message")
    }

    /// Sends `message` as request `request_id` of the guest thread `tid`, and returns its reply,
    /// which must report success.
    async fn call(
        &mut self,
        message: Message,
        tid: ThreadIdentifier,
        request_id: u32,
    ) -> SystemCallMessage {
        self.send(guest_request(message, tid, request_id)).await;
        let reply: Message = self.recv_message().await;
        let status: i32 = reply.status;
        assert_eq!(status, 0, "request {request_id} must succeed");
        SystemCallMessage::try_from_bytes(reply.payload).expect("the reply must be a system call")
    }

    /// Queues ordinary bulk metadata until the next ordinary request is rejected.
    async fn fill_pending_bulk_requests(&self) {
        let tid: ThreadIdentifier = ThreadIdentifier::from(20);
        for request_id in 0..MAX_ORDINARY_PENDING_BULK_REQUESTS {
            let request_id: u32 =
                u32::try_from(request_id).expect("pending request bound should fit u32");
            let write: Message = WriteRequest::build(
                tid,
                STDOUT_FILENO,
                1,
                [0u8; WriteRequest::BUFFER_SIZE],
                ProcessIdentifier::KERNEL,
                MessageType::Ikc,
            );
            self.send(guest_request(write, tid, request_id)).await;
        }
    }

    async fn shutdown(self) {
        drop(self.guest_tx);
        self.handler.await.expect("I/O handler should exit cleanly");
    }
}

/// Stamps a guest request with its kernel-attested sender and request identifier.
fn guest_request(mut message: Message, tid: ThreadIdentifier, request_id: u32) -> IkcFrame {
    message.source = MessageSender::new(test_pid(), tid);
    RequestIdentifier::from_raw(request_id).write_to(&mut message);
    IkcFrame::Message(message)
}

/// Stamps a request of vfsd, such as the close of the endpoint of a socket whose last descriptor
/// went away, with its kernel-attested sender and request identifier.
fn vfsd_request(mut message: Message, request_id: u32) -> IkcFrame {
    message.source = MessageSender::new(ProcessIdentifier::VFSD, ThreadIdentifier::VFSD);
    RequestIdentifier::from_raw(request_id).write_to(&mut message);
    IkcFrame::Message(message)
}

/// Builds the frame the VMM forwards when a guest thread pulls from the host.
fn pull_header(tid: ThreadIdentifier, request_id: u32, transfer_id: u32) -> IkcFrame {
    let header: DataChunkHeader = DataChunkHeader::new_tagged(
        test_pid(),
        tid,
        ProcessIdentifier::KERNEL,
        ThreadIdentifier::KERNEL,
        transfer_id,
        PULL_LEN,
        request_id,
    );
    IkcFrame::Bulk(DataChunk::new(header, Vec::new()))
}

/// Builds the frame the VMM forwards after copying a guest thread's host push.
fn push_data(tid: ThreadIdentifier, request_id: u32, data: &[u8]) -> IkcFrame {
    let data_len: u32 = u32::try_from(data.len()).expect("test push length should fit u32");
    let header: DataChunkHeader = DataChunkHeader::new_tagged(
        test_pid(),
        tid,
        ProcessIdentifier::KERNEL,
        ThreadIdentifier::KERNEL,
        0,
        data_len,
        request_id,
    );
    IkcFrame::Bulk(DataChunk::new(header, data.to_vec()))
}

/// Asserts that `frame` completes the identified pull with an empty transfer.
fn assert_empty_pull_completion(
    frame: IkcFrame,
    tid: ThreadIdentifier,
    request_id: u32,
    transfer_id: u32,
) {
    let reply: DataChunk = match frame {
        IkcFrame::Bulk(reply) => Some(reply),
        IkcFrame::Message(_) => None,
    }
    .expect("expected an empty pull completion, received a message");
    assert!(reply.data().is_empty(), "the completion should carry no data");
    assert_eq!(reply.header().data_len(), 0, "the completion should report no data");
    assert!(reply.header().source_pid() == test_pid(), "the completion should target the puller");
    assert!(reply.header().source_tid() == tid, "the completion should target the pull thread");
    assert_eq!(reply.header().tag(), request_id, "the completion should keep the pull tag");
    assert_eq!(reply.header().data_addr(), transfer_id, "the completion should keep the pull");
}

/// Asserts that `frame` reports a bulk-request rejection to the identified caller.
fn assert_bulk_rejection(frame: IkcFrame, tid: ThreadIdentifier, request_id: u32) {
    let reply: Message = match frame {
        IkcFrame::Message(reply) => Some(reply),
        IkcFrame::Bulk(_) => None,
    }
    .expect("expected a rejection message, received a bulk frame");
    let status: i32 = reply.status;
    let destination: MessageReceiver = reply.destination;
    assert_eq!(status, ErrorCode::NoBufferSpace.get(), "the rejection should report ENOBUFS");
    assert!(destination.pid == test_pid(), "the rejection should target the caller");
    assert!(destination.tid == tid, "the rejection should target the calling thread");
    assert_eq!(
        RequestIdentifier::read_from(&reply).raw(),
        request_id,
        "the rejection should correlate with the request"
    );
}

/// A counted console poll from an untrusted sender is rejected, yet its pull still completes.
#[tokio::test]
async fn rejected_counted_poll_completes_pull_with_empty_transfer() {
    let tid: ThreadIdentifier = ThreadIdentifier::from(21);
    let mut harness: IoHandlerHarness = IoHandlerHarness::spawn();

    harness
        .send(guest_request(PollInputRequest::build(tid, PULL_LEN), tid, 1))
        .await;
    harness.send(pull_header(tid, 1, 0x100)).await;

    assert_empty_pull_completion(harness.recv().await, tid, 1, 0x100);
    harness.shutdown().await;
}

/// A read rejected at capacity receives its error and then has its pull completed.
#[tokio::test]
async fn rejected_read_reports_error_and_completes_pull() {
    let tid: ThreadIdentifier = ThreadIdentifier::from(21);
    let mut harness: IoHandlerHarness = IoHandlerHarness::spawn();
    harness.fill_pending_bulk_requests().await;

    let read: Message = ReadRequest::build(
        tid,
        STDIN_FILENO,
        PULL_LEN,
        ProcessIdentifier::KERNEL,
        MessageType::Ikc,
    );
    harness.send(guest_request(read, tid, 1)).await;
    assert_bulk_rejection(harness.recv().await, tid, 1);

    harness.send(pull_header(tid, 1, 0x200)).await;
    assert_empty_pull_completion(harness.recv().await, tid, 1, 0x200);
    harness.shutdown().await;
}

/// A write rejected at capacity receives its error, and its late data frame draws no reply.
#[tokio::test]
async fn rejected_write_drops_late_data_without_reply() {
    let tid: ThreadIdentifier = ThreadIdentifier::from(21);
    let mut harness: IoHandlerHarness = IoHandlerHarness::spawn();
    harness.fill_pending_bulk_requests().await;

    let write: Message = WriteRequest::build(
        tid,
        STDOUT_FILENO,
        4,
        [0u8; WriteRequest::BUFFER_SIZE],
        ProcessIdentifier::KERNEL,
        MessageType::Ikc,
    );
    harness.send(guest_request(write, tid, 1)).await;
    assert_bulk_rejection(harness.recv().await, tid, 1);

    // The next reply must complete a later pull, so the dropped data frame drew no reply and
    // the handler kept serving the guest.
    harness.send(push_data(tid, 1, b"late")).await;
    harness.send(pull_header(tid, 2, 0x300)).await;
    assert_empty_pull_completion(harness.recv().await, tid, 2, 0x300);
    harness.shutdown().await;
}

/// The guest's writes to stderr share the channel of stdout, unless they are kept apart on request.
#[tokio::test]
async fn io_handler_keeps_stderr_apart_on_request() {
    let tid: ThreadIdentifier = ThreadIdentifier::from(21);
    for separate_stderr in [false, true] {
        let mut harness: IoHandlerHarness = IoHandlerHarness::spawn_with_stderr(separate_stderr);
        for (request_id, (fd, data)) in [(STDERR_FILENO, b"err"), (STDOUT_FILENO, b"out")]
            .into_iter()
            .enumerate()
        {
            let request_id: u32 = u32::try_from(request_id).expect("request id should fit u32");
            let write: Message = WriteRequest::build(
                tid,
                fd,
                3,
                [0u8; WriteRequest::BUFFER_SIZE],
                ProcessIdentifier::KERNEL,
                MessageType::Ikc,
            );
            harness.send(guest_request(write, tid, request_id)).await;
            harness.send(push_data(tid, request_id, data)).await;
            // The handler replies to the guest once it forwarded the data.
            let _reply: IkcFrame = harness.recv().await;
        }
        let stderr_rx: &mut mpsc::Receiver<Vec<u8>> = match harness.error_rx.as_mut() {
            Some(error_rx) => error_rx,
            None => &mut harness.output_rx,
        };
        assert_eq!(stderr_rx.recv().await.as_deref(), Some(&b"err"[..]), "{separate_stderr}");
        assert_eq!(harness.output_rx.recv().await.as_deref(), Some(&b"out"[..]));
        harness.shutdown().await;
    }
}

/// A VM restored from a snapshot keeps the console-input subscription that vfsd took before it,
/// which vfsd does not take again: the I/O handler notifies vfsd of console input, with no new
/// subscription.
#[tokio::test]
async fn restored_console_subscription_notifies_vfsd_of_input() {
    // The restoring host asks for a pipe, unlike the snapshot tests: vfsd keeps the saved mode.
    let mut harness: IoHandlerHarness =
        IoHandlerHarness::spawn_with(false, NetworkingMode::Disabled, false);
    harness.host_io.restore_console_subscription();
    harness
        .input_tx
        .send(b"input".to_vec())
        .await
        .expect("the console input broker should take input");

    let notification: Message = match harness.recv().await {
        IkcFrame::Message(notification) => Some(notification),
        IkcFrame::Bulk(_) => None,
    }
    .expect("expected a notification, received a bulk frame");
    let destination: MessageReceiver = notification.destination;
    let kind: SystemCallMessageKind = SystemCallMessage::try_from_bytes(notification.payload)
        .expect("the notification should decode")
        .kind();
    assert!(destination.pid == ProcessIdentifier::VFSD, "the notification should target vfsd");
    assert!(kind == SystemCallMessageKind::ConsoleInputAvailable, "unexpected kind: {kind:?}");
    // A vfsd that the snapshot caught before its startup poll gets the reply next, and no mode.
    let mut poll: Message = PollInputRequest::build(ThreadIdentifier::from(21), 0);
    poll.source = MessageSender::new(ProcessIdentifier::VFSD, ThreadIdentifier::from(21));
    harness.send(IkcFrame::Message(poll)).await;
    let reply: SystemCallMessage = system_call_message(harness.recv().await);
    assert_eq!(reply.kind(), SystemCallMessageKind::PollInputResponse, "no mode should follow");
    let status: u8 = PollInputResponse::from_bytes(reply.payload).status();
    assert_eq!(status, PollInputRequest::STATUS_DATA, "vfsd should see the input");
    harness.shutdown().await;
}

/// Returns the error of a snapshot that `live`, the live host I/O, prevents.
fn snapshot_refusal(live: &str) -> String {
    format!("snapshot refused: live host I/O ({live})")
}

/// Checks a snapshot of the guest of `host_io`, which must not be refused, once the I/O handler
/// handled the messages of the guest, and returns why it is busy, if it is.
async fn snapshot_busy(host_io: &HostIo) -> Option<String> {
    tokio::time::timeout(REPLY_TIMEOUT, async {
        loop {
            let check: SnapshotCheck = host_io
                .check_snapshot()
                .await
                .expect("the snapshot must not be refused");
            match check {
                // Unlike the vCPU, the test runs on while the I/O handler handles the messages.
                SnapshotCheck::Busy(reason) if reason.contains("unhandled messages") => {
                    tokio::time::sleep(Duration::from_millis(1)).await
                },
                SnapshotCheck::Busy(reason) => break Some(reason),
                SnapshotCheck::Ready(_) => break None,
            }
        }
    })
    .await
    .expect("the I/O handler should handle the messages of the guest before the timeout")
}

/// The I/O handler records a request that waits for its data, and then its reply, so a snapshot is
/// busy until the guest receives the reply.
#[tokio::test]
async fn snapshot_is_busy_until_the_guest_receives_the_reply() {
    let tid: ThreadIdentifier = ThreadIdentifier::from(21);
    let mut harness: IoHandlerHarness = IoHandlerHarness::spawn();

    // Like the vCPU, count each frame of the guest before forwarding it.
    let write: Message = WriteRequest::build(
        tid,
        STDOUT_FILENO,
        4,
        [0u8; WriteRequest::BUFFER_SIZE],
        ProcessIdentifier::KERNEL,
        MessageType::Ikc,
    );
    harness.host_io.count_guest_message();
    harness.send(guest_request(write, tid, 1)).await;
    let busy: Option<String> = snapshot_busy(&harness.host_io).await;
    assert_eq!(busy.as_deref(), Some("live host I/O (requests waiting for their data: 1)"));

    harness.host_io.count_guest_message();
    harness.send(push_data(tid, 1, b"data")).await;
    let busy: Option<String> = snapshot_busy(&harness.host_io).await;
    assert_eq!(busy.as_deref(), Some("live host I/O (messages in transit to the guest: 1)"));

    // Like the vCPU, count the reply once the guest receives it.
    harness.recv().await;
    harness.counters.increment_vmm_thread_messages_received();
    let busy: Option<String> = snapshot_busy(&harness.host_io).await;
    assert_eq!(busy, None, "a guest that received every reply can take a snapshot");
    harness.shutdown().await;
}

/// Runs `message` as a networking call of the guest, as the I/O handler does, and returns its reply
/// once the guest received it.
async fn network_call(
    network_daemon: &Arc<NetworkDaemon>,
    host_io: &HostIo,
    counters: &MessageCounters,
    vm_stdin_tx: &mpsc::Sender<IkcFrame>,
    guest_rx: &mut mpsc::Receiver<IkcFrame>,
    message: Message,
) -> SystemCallMessage {
    let call: HostRequest = host_io.network_call();
    spawn_networking_task(
        network_daemon.clone(),
        vm_stdin_tx.clone(),
        message,
        counters.clone(),
        call,
    );
    let reply: Message = match tokio::time::timeout(REPLY_TIMEOUT, guest_rx.recv()).await {
        Ok(Some(IkcFrame::Message(reply))) => Some(reply),
        _ => None,
    }
    .expect("networkd must reply to the guest with a message");
    // Like the vCPU, count the reply once the guest receives it.
    counters.increment_vmm_thread_messages_received();
    let status: i32 = reply.status;
    assert_eq!(status, 0, "the call must succeed");
    SystemCallMessage::try_from_bytes(reply.payload).expect("the reply must be a system call")
}

/// A socket that the guest opened prevents a snapshot, but the calls that open and close it do not,
/// once the guest has their replies, even before the tasks that await the calls run.
#[tokio::test]
async fn snapshot_follows_the_network_calls_of_the_guest() {
    let counters: MessageCounters = MessageCounters::new();
    let host_io: HostIo = HostIo::new(counters.clone());
    let network_daemon: Arc<NetworkDaemon> = Arc::new(NetworkDaemon::default());
    host_io.watch_network(&network_daemon);
    let (vm_stdin_tx, mut guest_rx): (mpsc::Sender<IkcFrame>, mpsc::Receiver<IkcFrame>) =
        mpsc::channel(CHANNEL_CAPACITY);
    let tid: ThreadIdentifier = ThreadIdentifier::from(21);

    let open: Message =
        CreateSocketRequest::build(tid, AddressFamily::Inet, SocketType::Datagram, Protocol::Ip);
    let reply: SystemCallMessage =
        network_call(&network_daemon, &host_io, &counters, &vm_stdin_tx, &mut guest_rx, open).await;
    let error: ::anyhow::Error = host_io
        .check_snapshot()
        .await
        .expect_err("an open socket must prevent a snapshot");
    assert_eq!(error.to_string(), snapshot_refusal("open network endpoints: 1"));

    let sockfd: i32 = CreateSocketResponse::from_bytes(reply.payload).sockfd;
    let close: Message = CloseRequest::build(tid, sockfd, ::syscall::NETWORKD, MessageType::Ikc);
    network_call(&network_daemon, &host_io, &counters, &vm_stdin_tx, &mut guest_rx, close).await;
    let busy: Option<String> = snapshot_busy(&host_io).await;
    assert_eq!(
        busy, None,
        "a VM whose sockets are closed and whose calls replied can take a snapshot"
    );
}

/// Returns the IPv4 loopback address with `port`.
fn loopback(port: u16) -> SocketAddress {
    let address: SocketAddr =
        SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new([127, 0, 0, 1]), port));
    SocketAddress::try_from(&address).expect("an IPv4 address should encode")
}

/// Returns the kind of the system call that `reply` carries.
fn reply_kind(reply: &Message) -> SystemCallMessageKind {
    SystemCallMessage::try_from_bytes(reply.payload)
        .expect("the reply must be a system call")
        .kind()
}

/// The close of a socket takes effect before the I/O handler handles the next message of the
/// guest, whichever thread sends it, even while the networking calls that the handler runs on the
/// blocking pool cannot start: vfsd closes the endpoint of a socket without waiting for the reply,
/// so a `bind()` to the address of the socket that follows its `close()` would otherwise find the
/// address in use.
#[test]
fn io_handler_closes_sockets_before_the_next_message() {
    // The blocking pool has a single thread, which the test holds below.
    let runtime: ::tokio::runtime::Runtime = ::tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .expect("the test runtime should build");
    runtime.block_on(async {
        let tid: ThreadIdentifier = ThreadIdentifier::from(21);
        let mut harness: IoHandlerHarness = IoHandlerHarness::spawn_with_networking();

        // The guest binds a stream socket to a port of the loopback address.
        let open: Message =
            CreateSocketRequest::build(tid, AddressFamily::Inet, SocketType::Stream, Protocol::Tcp);
        let reply: SystemCallMessage = harness.call(open, tid, 1).await;
        let sockfd: i32 = CreateSocketResponse::from_bytes(reply.payload).sockfd;
        harness
            .call(BindSocketRequest::build(tid, sockfd, &loopback(0)), tid, 2)
            .await;

        // Hold the thread of the blocking pool, as when its threads are slow to start.
        let (held_tx, held_rx): (oneshot::Sender<()>, oneshot::Receiver<()>) = oneshot::channel();
        let (release_tx, release_rx): (
            ::std::sync::mpsc::Sender<()>,
            ::std::sync::mpsc::Receiver<()>,
        ) = ::std::sync::mpsc::channel();
        let holder: JoinHandle<()> = tokio::task::spawn_blocking(move || {
            let _ = held_tx.send(());
            let _ = release_rx.recv_timeout(REPLY_TIMEOUT);
        });
        held_rx
            .await
            .expect("the thread of the blocking pool should be held");

        // vfsd closes the endpoint of the socket, and the guest thread then sends a message that the
        // handler answers at once: the cancellation of a call that does not exist.
        let close: Message = CloseRequest::build(
            ThreadIdentifier::VFSD,
            sockfd,
            ::syscall::NETWORKD,
            MessageType::Ikc,
        );
        harness.send(vfsd_request(close, 3)).await;
        let cancel: Message =
            SocketCancel::build_request(tid, sockfd, RequestIdentifier::from_raw(9));
        harness.send(guest_request(cancel, tid, 4)).await;
        let first: SystemCallMessageKind = reply_kind(&harness.recv_message().await);
        assert_eq!(
            first,
            SystemCallMessageKind::CloseResponse,
            "the close must be answered before the message that follows it"
        );
        let second: SystemCallMessageKind = reply_kind(&harness.recv_message().await);
        assert_eq!(second, SystemCallMessageKind::SocketCancelResponse);
        let busy: Option<String> = snapshot_busy(&harness.host_io).await;
        assert_eq!(busy, None, "the socket must be closed before the next message is handled");

        release_tx
            .send(())
            .expect("the holder of the blocking pool should wait");
        holder
            .await
            .expect("the holder of the blocking pool should finish");
        harness.shutdown().await;
    });
}

/// Returns the frame of a session event that thread 7 of process `pid` reports.
fn session_event(event: SessionEvent, pid: ProcessIdentifier) -> IkcFrame {
    let mut message: Message = event.into_message();
    message.source = MessageSender::new(pid, ThreadIdentifier::from(7));
    IkcFrame::Message(message)
}

/// Receives the next command of the host, and checks that it goes to `receiver`.
async fn next_session_command(
    harness: &mut IoHandlerHarness,
    receiver: MessageReceiver,
) -> SystemCallMessage {
    let message: Option<Message> = match harness.recv().await {
        IkcFrame::Message(message) => Some(message),
        IkcFrame::Bulk(_) => None,
    };
    let message: Message = message.expect("session commands are messages");
    let destination: MessageReceiver = message.destination;
    assert_eq!(destination, receiver, "commands go to the thread that reported READY");
    SystemCallMessage::try_from_bytes(message.payload).expect("command should decode")
}

#[tokio::test]
async fn io_handler_routes_session_messages() {
    let mut harness: IoHandlerHarness = IoHandlerHarness::spawn();
    let (init, other): (ProcessIdentifier, ProcessIdentifier) =
        (ProcessIdentifier::INIT, ProcessIdentifier::from(9));

    // Commands fail until the exec supervisor reports READY, and only the init process reports.
    assert!(harness.session.shutdown().await.is_err(), "commands need READY");
    for (event, pid) in [
        (SessionEvent::Ready, other),
        (SessionEvent::Ready, init),
        (SessionEvent::Busy { op: 1 }, other),
        (SessionEvent::Exited { op: 2, status: 3 }, init),
    ] {
        harness.send(session_event(event, pid)).await;
    }
    for expected in [
        SessionEvent::Ready,
        SessionEvent::Exited { op: 2, status: 3 },
    ] {
        let event: Option<SessionEvent> =
            tokio::time::timeout(REPLY_TIMEOUT, harness.session.next_event())
                .await
                .expect("the session should get its events");
        assert_eq!(event, Some(expected));
    }
    // The host cannot address a restored supervisor, so a snapshot is refused once it is ready.
    let error: ::anyhow::Error = harness
        .host_io
        .check_snapshot()
        .await
        .expect_err("a supervisor that takes commands must prevent a snapshot");
    assert_eq!(error.to_string(), snapshot_refusal("open exec sessions: 1"));

    // Commands go to the thread that reported READY, the parts of a request in order.
    let receiver: MessageReceiver = MessageReceiver::new(init, ThreadIdentifier::from(7));
    let request: SessionExecRequest =
        SessionExecRequest::new(4, String::from("/a"), vec!["x".repeat(64)], Vec::new())
            .expect("request should be valid");
    harness.session.exec(&request).await.expect("exec");
    harness.session.cancel(4, 9).await.expect("cancel");
    let (mut assembler, mut frames): (SessionExecAssembler, usize) = Default::default();
    let assembled: SessionExecRequest = loop {
        let part: SystemCallMessage = next_session_command(&mut harness, receiver).await;
        frames += 1;
        if let Some(request) = assembler.push(&part).expect("part should be valid") {
            break request;
        }
    };
    assert_eq!(assembled, request);
    let cancel: SystemCallMessage = next_session_command(&mut harness, receiver).await;
    let cancel: Option<SessionCommand> = SessionCommand::decode(&cancel).expect("cancel");
    assert_eq!(cancel, Some(SessionCommand::Cancel { op: 4, signal: 9 }));

    // Each frame that the guest gets counts as such.
    assert_eq!(harness.counters.get_io_handler_messages_sent(), frames + 1);
    harness.shutdown().await;
}

/// Returns the system-call message that a frame of the I/O handler carries.
fn system_call_message(frame: IkcFrame) -> SystemCallMessage {
    let message: Message = match frame {
        IkcFrame::Message(message) => Some(message),
        IkcFrame::Bulk(_) => None,
    }
    .expect("expected a message, received a bulk frame");
    SystemCallMessage::try_from_bytes(message.payload).expect("message should carry a system call")
}

/// A console poll of vfsd that takes the last input of an ended stream gets one more notification,
/// of the end, which vfsd polls only once notified, even if the console input broker saw the end
/// before the restored subscription of vfsd resumed the notifications: a restored vfsd may poll the
/// console before, and take only part of the input then. No notification follows the end.
#[tokio::test]
async fn draining_ended_input_notifies_its_end() {
    let (input_tx, input_rx): (mpsc::Sender<Vec<u8>>, mpsc::Receiver<Vec<u8>>) =
        mpsc::channel(CHANNEL_CAPACITY);
    let (vm_stdin_tx, mut guest_rx): (mpsc::Sender<IkcFrame>, mpsc::Receiver<IkcFrame>) =
        mpsc::channel(CHANNEL_CAPACITY);
    let counters: MessageCounters = MessageCounters::new();
    let host_io: HostIo = HostIo::new(counters.clone());
    let weak: mpsc::WeakSender<IkcFrame> = vm_stdin_tx.downgrade();
    let broker: mpsc::Sender<ConsoleInputRequest> =
        spawn_console_input_broker(input_rx, weak, counters, host_io.clone(), false);
    input_tx
        .send(b"end".to_vec())
        .await
        .expect("the broker should take input");
    drop(input_tx);
    let tid: ThreadIdentifier = ThreadIdentifier::from(21);
    let poll = |max_bytes: usize| ConsoleInputRequest::Poll {
        source_pid: ProcessIdentifier::VFSD,
        pull_header: DataChunkHeader::new_tagged(
            ProcessIdentifier::VFSD,
            tid,
            ProcessIdentifier::KERNEL,
            ThreadIdentifier::KERNEL,
            0,
            PULL_LEN,
            1,
        ),
        max_bytes,
    };
    // Returns the next poll reply that the guest gets, or `None` for an input notification.
    let mut next = async || {
        let frame: IkcFrame = tokio::time::timeout(REPLY_TIMEOUT, guest_rx.recv())
            .await
            .expect("the guest should get a frame before the timeout")
            .expect("the broker should keep the guest channel open");
        if let IkcFrame::Bulk(reply) = frame {
            return Some(reply.data().to_vec());
        }
        let kind: SystemCallMessageKind = system_call_message(frame).kind();
        assert_eq!(kind, SystemCallMessageKind::ConsoleInputAvailable, "unexpected message");
        None
    };
    let (data, eof): (u8, u8) = (PollInputRequest::STATUS_DATA, PollInputRequest::STATUS_EOF);

    broker
        .send(poll(1))
        .await
        .expect("the broker should take the poll");
    assert_eq!(next().await, Some(vec![data, b'e']), "the poll should take one byte");
    host_io.restore_console_subscription();
    assert_eq!(next().await, None, "the rest of the input should be notified");
    broker
        .send(poll(8))
        .await
        .expect("the broker should take the poll");
    assert_eq!(next().await, Some(vec![data, b'n', b'd']), "the poll should take the rest");
    assert_eq!(next().await, None, "the end of the input should be notified");
    for _ in 0..2 {
        broker
            .send(poll(8))
            .await
            .expect("the broker should take the poll");
        assert_eq!(next().await, Some(vec![eof]), "no notification should follow the end");
    }
}

/// The I/O handler tells vfsd the mode of the console once vfsd subscribes to console input, before
/// it notifies vfsd of any input, even of input that its console input broker took before the
/// subscription, of which the broker notifies vfsd at once: the broker sends the mode first.
#[tokio::test]
async fn console_subscription_gets_mode_before_input() {
    let tid: ThreadIdentifier = ThreadIdentifier::from(21);
    for terminal in [false, true] {
        let mut harness: IoHandlerHarness =
            IoHandlerHarness::spawn_with(false, NetworkingMode::Disabled, terminal);
        harness
            .input_tx
            .send(b"input".to_vec())
            .await
            .expect("I/O handler should take input");
        // A poll of the status of the input makes the broker take the input.
        harness
            .send(guest_request(PollInputRequest::build(tid, 0), tid, 1))
            .await;
        let status: SystemCallMessage = system_call_message(harness.recv().await);
        let status: u8 = PollInputResponse::from_bytes(status.payload).status();
        assert_eq!(status, PollInputRequest::STATUS_DATA, "the broker should hold the input");
        harness
            .send(IkcFrame::Message(PollInputRequest::build_subscription(tid)))
            .await;

        let mode: SystemCallMessage = system_call_message(harness.recv().await);
        assert_eq!(mode.kind(), SystemCallMessageKind::ConsoleMode, "terminal={terminal}");
        assert_eq!(ConsoleMode::from_bytes(mode.payload).terminal(), terminal);
        let available: SystemCallMessage = system_call_message(harness.recv().await);
        assert_eq!(available.kind(), SystemCallMessageKind::ConsoleInputAvailable);
        harness.shutdown().await;
    }
}

/// vfsd polls the console right after its subscription and waits for the reply, which the console
/// input broker sends after the mode, at once, even if stdin stays open and idle.
#[tokio::test]
async fn console_mode_comes_before_poll_reply() {
    let tid: ThreadIdentifier = ThreadIdentifier::from(21);
    let mut harness: IoHandlerHarness =
        IoHandlerHarness::spawn_with(false, NetworkingMode::Disabled, false);
    let subscription: IkcFrame = IkcFrame::Message(PollInputRequest::build_subscription(tid));
    harness.send(subscription).await;
    let mut poll: Message = PollInputRequest::build(tid, 0);
    poll.source = MessageSender::new(ProcessIdentifier::VFSD, tid);
    harness.send(IkcFrame::Message(poll)).await;
    let mode: SystemCallMessage = system_call_message(harness.recv().await);
    assert_eq!(mode.kind(), SystemCallMessageKind::ConsoleMode, "the mode should come first");
    assert!(!ConsoleMode::from_bytes(mode.payload).terminal(), "the console should be a pipe");
    let reply: SystemCallMessage = system_call_message(harness.recv().await);
    assert_eq!(reply.kind(), SystemCallMessageKind::PollInputResponse);
    let status: u8 = PollInputResponse::from_bytes(reply.payload).status();
    assert_eq!(status, PollInputRequest::STATUS_EMPTY, "stdin is open and idle");
    harness.shutdown().await;
}

/// The I/O handler counts the mode as in transit once it takes the subscription of vfsd, so that no
/// snapshot misses it, even while the console input broker waits to send an earlier reply: the
/// snapshot is busy until the guest receives the mode.
#[tokio::test]
async fn snapshot_is_busy_until_the_guest_receives_the_mode() {
    let tid: ThreadIdentifier = ThreadIdentifier::from(21);
    let mut harness: IoHandlerHarness = IoHandlerHarness::spawn();
    // The replies to these polls fill the channel to the guest: the broker waits to send the last.
    let polls: usize = CHANNEL_CAPACITY + 1;
    for request_id in (0u32..).take(polls) {
        let poll: IkcFrame = guest_request(PollInputRequest::build(tid, 0), tid, request_id);
        harness.host_io.count_guest_message();
        harness.send(poll).await;
    }
    // The I/O handler counts each reply as it takes the poll.
    tokio::time::timeout(REPLY_TIMEOUT, async {
        while harness.counters.get_io_handler_messages_sent() < polls {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("the I/O handler should count the reply to every poll");
    let subscription: IkcFrame = IkcFrame::Message(PollInputRequest::build_subscription(tid));
    harness.host_io.count_guest_message();
    harness.send(subscription).await;
    let live: String = format!("live host I/O (messages in transit to the guest: {})", polls + 1);
    assert_eq!(snapshot_busy(&harness.host_io).await, Some(live));

    // Like the vCPU, count each reply, the mode last, once the guest receives it.
    for _ in 0..=polls {
        harness.recv().await;
        harness.counters.increment_vmm_thread_messages_received();
    }
    let busy: Option<String> = snapshot_busy(&harness.host_io).await;
    assert_eq!(busy, None, "a guest that received the mode can take a snapshot");
    harness.shutdown().await;
}

/// The status reply to a console poll is in transit once the I/O handler takes the poll, before the
/// console input broker replies, so that a snapshot taken meanwhile waits for it.
#[tokio::test]
async fn console_poll_reply_is_in_transit_once_taken() {
    let counters: MessageCounters = MessageCounters::new();
    let (vm_stdin_tx, _vm_stdin_rx) = mpsc::channel::<IkcFrame>(CHANNEL_CAPACITY);
    let (broker_tx, mut broker_rx) = mpsc::channel::<ConsoleInputRequest>(CHANNEL_CAPACITY);
    let tid: ThreadIdentifier = ThreadIdentifier::from(21);
    let source: MessageSender = MessageSender::new(ProcessIdentifier::VFSD, tid);
    let context: ConsoleResponseContext =
        ConsoleResponseContext::new(source, RequestIdentifier::from_raw(1));
    let poll: PollInputRequest = PollInputRequest::new(0);
    handle_poll_input_request(&vm_stdin_tx, &broker_tx, context, &poll, None, &counters).await;
    assert!(matches!(broker_rx.try_recv(), Ok(ConsoleInputRequest::PollStatus { .. })));
    assert_eq!(counters.get_io_handler_messages_sent(), 1, "the reply should be in transit");
}

/// Hands a console poll of vfsd for input bytes to `broker`, as the I/O handler does once it gets
/// the pull of the poll.
async fn take_data_poll(
    vm_stdin_tx: &mpsc::Sender<IkcFrame>,
    broker: &mpsc::Sender<ConsoleInputRequest>,
    counters: &MessageCounters,
) {
    let tid: ThreadIdentifier = ThreadIdentifier::from(21);
    let source: MessageSender = MessageSender::new(ProcessIdentifier::VFSD, tid);
    let context: ConsoleResponseContext =
        ConsoleResponseContext::new(source, RequestIdentifier::from_raw(1));
    let pull_header: DataChunkHeader = DataChunkHeader::new_tagged(
        ProcessIdentifier::VFSD,
        tid,
        ProcessIdentifier::KERNEL,
        ThreadIdentifier::KERNEL,
        0,
        PULL_LEN,
        1,
    );
    let poll: PollInputRequest = PollInputRequest::new(PULL_LEN);
    handle_poll_input_request(vm_stdin_tx, broker, context, &poll, Some(pull_header), counters)
        .await;
}

/// The reply to a console poll for input bytes is in transit once the I/O handler takes the poll,
/// before the console input broker replies, so that a snapshot requested meanwhile waits for it.
/// The reply counts once, and comes even if no input awaits, so a guest that waits for input can
/// take a snapshot once it received the reply.
#[tokio::test]
async fn console_data_poll_reply_is_in_transit_once_taken() {
    let counters: MessageCounters = MessageCounters::new();
    let host_io: HostIo = HostIo::new(counters.clone());
    let (vm_stdin_tx, mut guest_rx) = mpsc::channel::<IkcFrame>(CHANNEL_CAPACITY);
    // The test holds the poll on its way from the I/O handler to the broker.
    let (held_tx, mut held_rx) = mpsc::channel::<ConsoleInputRequest>(CHANNEL_CAPACITY);
    take_data_poll(&vm_stdin_tx, &held_tx, &counters).await;
    let busy: Option<String> = snapshot_busy(&host_io).await;
    assert_eq!(busy.as_deref(), Some("live host I/O (messages in transit to the guest: 1)"));

    // Standard input is open and idle.
    let (_input_tx, input_rx) = mpsc::channel::<Vec<u8>>(CHANNEL_CAPACITY);
    let weak: mpsc::WeakSender<IkcFrame> = vm_stdin_tx.downgrade();
    let broker: mpsc::Sender<ConsoleInputRequest> =
        spawn_console_input_broker(input_rx, weak, counters.clone(), host_io.clone(), false);
    let poll: ConsoleInputRequest = held_rx
        .try_recv()
        .expect("the I/O handler should hand over the poll");
    broker
        .send(poll)
        .await
        .expect("the broker should take the poll");
    let reply: IkcFrame = tokio::time::timeout(REPLY_TIMEOUT, guest_rx.recv())
        .await
        .expect("the broker should reply before the timeout")
        .expect("the broker should keep the guest channel open");
    let empty: [u8; 1] = [PollInputRequest::STATUS_EMPTY];
    let replied: bool = matches!(&reply, IkcFrame::Bulk(reply) if reply.data() == empty);
    assert!(replied, "the reply should complete the pull, and report that no input awaits");
    // Like the vCPU, count the reply once the guest receives it.
    counters.increment_vmm_thread_messages_received();
    let busy: Option<String> = snapshot_busy(&host_io).await;
    assert_eq!(busy, None, "a guest that received the reply can take a snapshot");
}

/// If the console input broker is gone, the I/O handler completes the pull of a console poll for
/// input bytes itself, with an empty transfer, which counts once too.
#[tokio::test]
async fn console_data_poll_reply_counts_once_without_broker() {
    let counters: MessageCounters = MessageCounters::new();
    let (vm_stdin_tx, mut guest_rx) = mpsc::channel::<IkcFrame>(CHANNEL_CAPACITY);
    let (broker, broker_rx) = mpsc::channel::<ConsoleInputRequest>(CHANNEL_CAPACITY);
    drop(broker_rx);
    take_data_poll(&vm_stdin_tx, &broker, &counters).await;
    let reply: IkcFrame = guest_rx.try_recv().expect("the I/O handler should reply");
    let replied: bool = matches!(&reply, IkcFrame::Bulk(reply) if reply.data().is_empty());
    assert!(replied, "the reply should complete the pull with an empty transfer");
    assert!(guest_rx.try_recv().is_err(), "the poll should get one reply");
    assert_eq!(counters.get_io_handler_messages_sent(), 1, "the reply should count once");
}

/// The end of a program waits until the host served the network calls of the guest, such as the
/// closes of the sockets that the program left open, before the session reports it.
#[tokio::test]
async fn session_holds_back_program_ends_while_network_calls_run() {
    let mut harness: IoHandlerHarness = IoHandlerHarness::spawn();
    harness
        .send(session_event(SessionEvent::Ready, ProcessIdentifier::INIT))
        .await;
    let ready: Option<SessionEvent> =
        tokio::time::timeout(REPLY_TIMEOUT, harness.session.next_event())
            .await
            .expect("READY should be relayed at once");
    assert_eq!(ready, Some(SessionEvent::Ready));

    let exited: SessionEvent = SessionEvent::Exited { op: 1, status: 0 };
    let call: HostRequest = harness.host_io.network_call();
    harness
        .send(session_event(exited, ProcessIdentifier::INIT))
        .await;
    {
        let next = harness.session.next_event();
        tokio::pin!(next);
        let early: Result<Option<SessionEvent>, tokio::time::error::Elapsed> =
            tokio::time::timeout(Duration::from_millis(200), &mut next).await;
        assert!(early.is_err(), "EXITED must wait for the network call ({early:?})");
        drop(call);
        let event: Option<SessionEvent> = tokio::time::timeout(REPLY_TIMEOUT, next)
            .await
            .expect("EXITED should follow the end of the network call");
        assert_eq!(event, Some(exited));
    }
    harness.shutdown().await;
}

/// A network call that the host never completes holds the end of a program back for a bounded time.
#[tokio::test]
async fn session_reports_program_ends_once_the_network_wait_times_out() {
    let mut harness: IoHandlerHarness = IoHandlerHarness::spawn();
    let failed: SessionEvent = SessionEvent::Failed { op: 2, errno: 2 };
    let _call: HostRequest = harness.host_io.network_call();
    harness
        .send(session_event(failed, ProcessIdentifier::INIT))
        .await;
    let start: ::std::time::Instant = ::std::time::Instant::now();
    let event: Option<SessionEvent> =
        tokio::time::timeout(REPLY_TIMEOUT, harness.session.next_event())
            .await
            .expect("FAILED should come once the wait times out");
    assert_eq!(event, Some(failed));
    assert!(start.elapsed() >= session::NETWORK_SETTLE_TIMEOUT, "FAILED must wait first");
    harness.shutdown().await;
}

/// Calls that the caller drops before the time limit of the end of a program do not extend it.
#[tokio::test]
async fn session_keeps_the_network_wait_limit_across_dropped_calls() {
    let mut harness: IoHandlerHarness = IoHandlerHarness::spawn();
    let exited: SessionEvent = SessionEvent::Exited { op: 3, status: 1 };
    let _call: HostRequest = harness.host_io.network_call();
    harness
        .send(session_event(exited, ProcessIdentifier::INIT))
        .await;
    let start: ::std::time::Instant = ::std::time::Instant::now();
    let poll: Duration = session::NETWORK_SETTLE_TIMEOUT / 4;
    let event: Option<SessionEvent> = loop {
        if let Ok(event) = tokio::time::timeout(poll, harness.session.next_event()).await {
            break event;
        }
        assert!(start.elapsed() < REPLY_TIMEOUT, "EXITED should come despite dropped calls");
    };
    assert_eq!(event, Some(exited));
    harness.shutdown().await;
}
