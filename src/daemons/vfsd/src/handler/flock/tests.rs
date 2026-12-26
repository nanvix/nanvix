// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use ::sys::ipc::RequestIdentifier;
use ::sysapi::fcntl::file_access_mode::O_RDWR;
use ::syscall::SystemCallMessage;

//==================================================================================================
// Doubles
//==================================================================================================

/// What vfsd delivers to the thread of a request that may wait.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Delivery {
    /// A deferred empty push, which releases the tagged pull of request `request` of thread `tid`.
    Push(i32, u32),
    /// A response to thread `tid`: success, or an error.
    Response(i32, Result<(), ErrorCode>),
}

/// Deliveries that the doubles recorded, in order.
static DELIVERIES: ::spin::Mutex<Vec<Delivery>> = ::spin::Mutex::new(Vec::new());

/// Threads that are gone, whose deferred empty pushes fail.
static GONE: ::spin::Mutex<Vec<i32>> = ::spin::Mutex::new(Vec::new());

/// Threads that terminate once their deferred empty pushes are registered, whose responses fail.
static VANISHING: ::spin::Mutex<Vec<i32>> = ::spin::Mutex::new(Vec::new());

/// Answer that vfsd sent to the caller, which never waits.
static ANSWERED: ::spin::Mutex<Option<Message>> = ::spin::Mutex::new(None);

/// Serializes the tests, which share the locks of the daemon, the deliveries of the doubles, and
/// the process that the VFS library serves.
static SERIAL: ::spin::Mutex<()> = ::spin::Mutex::new(());

/// Stands in for the kernel call that registers a deferred empty push, which fails for the threads
/// that are gone.
pub(super) fn register_deferred_empty(context: ResponseContext) -> Result<(), ::sys::error::Error> {
    let tid: i32 = i32::from(context.source_tid());
    if GONE.lock().contains(&tid) {
        return Err(::sys::error::Error::new(ErrorCode::NoSuchProcess, "thread is gone"));
    }
    DELIVERIES
        .lock()
        .push(Delivery::Push(tid, context.request_id().raw()));
    Ok(())
}

/// Stands in for the kernel call that sends a response, which fails for the threads that vanish.
pub(super) fn send(context: ResponseContext, response: &Message) -> bool {
    let tid: i32 = i32::from(context.source_tid());
    if VANISHING.lock().contains(&tid) {
        return false;
    }
    if tid == CALLER {
        *ANSWERED.lock() = Some(response.clone());
        return true;
    }
    let result: Result<(), ErrorCode> = match response.status {
        0 => Ok(()),
        status => Err(ErrorCode::try_from(status).expect("response should carry an error")),
    };
    DELIVERIES.lock().push(Delivery::Response(tid, result));
    true
}

//==================================================================================================
// Helpers
//==================================================================================================

/// Answer of the daemon to a request: the kind and the value of the response, or an error.
type Answer = Result<(SystemCallMessageKind, u32), ErrorCode>;

/// Process of the requests of the tests.
const CALLER: i32 = 0x4567;

/// Identifier of the cancellations of the tests.
const CANCELLATION: u32 = 99;

/// Returns the routing metadata of request `request` of thread `tid` of the caller.
fn context(tid: i32, request: u32) -> ResponseContext {
    let sender: MessageSender =
        MessageSender::new(ProcessIdentifier::from(CALLER), ThreadIdentifier::from(tid));
    ResponseContext::new(sender, RequestIdentifier::from_raw(request))
}

/// Sends request `request` of thread `tid`, of kind `kind`, on descriptor `fd`, or on request
/// `target` of the thread for a cancellation, and returns the response to send at once, if any.
fn send_request(
    (tid, request, target): (i32, u32, u32),
    kind: SystemCallMessageKind,
    fd: c_int,
    operation: c_int,
) -> Option<Message> {
    let target: RequestIdentifier = RequestIdentifier::from_raw(target);
    let message: Message =
        FileLockRequest::build(ThreadIdentifier::from(tid), kind, fd, operation, target);
    let message: SystemCallMessage =
        SystemCallMessage::try_from_bytes(message.payload).expect("request should decode");
    let decoded: FileLockRequest = FileLockRequest::from_bytes(message.payload);
    handle_request(context(tid, request), kind, decoded)
}

/// Sends a request of kind `kind` on descriptor `fd`, which the daemon answers at once.
fn request(kind: SystemCallMessageKind, fd: c_int, operation: c_int) -> Answer {
    let response: Message = send_request((CALLER, 1, 1), kind, fd, operation)
        .or_else(|| ANSWERED.lock().take())
        .expect("request should be answered at once");
    if response.status != 0 {
        return Err(ErrorCode::try_from(response.status).expect("response should carry an error"));
    }
    let message: SystemCallMessage =
        SystemCallMessage::try_from_bytes(response.payload).expect("response should decode");
    Ok((message.kind(), FileLockResponse::from_bytes(message.payload).value()))
}

/// Sends request `request` of thread `tid` for a lock of `operation` on `fd`, which may wait, and
/// asserts that the daemon answers it later, if at all.
fn wait(tid: i32, request: u32, fd: c_int, operation: c_int) {
    let kind: SystemCallMessageKind = SystemCallMessageKind::FileLockRequest;
    let response: Option<Message> = send_request((tid, request, request), kind, fd, operation);
    assert!(response.is_none(), "a request that may wait should be answered later");
}

/// Withdraws request `request` of thread `tid`, and returns whether the daemon still had it.
fn cancel_request(tid: i32, request: u32) -> bool {
    let kind: SystemCallMessageKind = SystemCallMessageKind::FileLockCancelRequest;
    let response: Message = send_request((tid, CANCELLATION, request), kind, -1, 0)
        .expect("a cancellation should be answered at once");
    let message: SystemCallMessage =
        SystemCallMessage::try_from_bytes(response.payload).expect("response should decode");
    FileLockResponse::from_bytes(message.payload).value() != 0
}

/// Returns the deliveries that the doubles recorded since the last call.
fn deliveries() -> Vec<Delivery> {
    ::core::mem::take(&mut *DELIVERIES.lock())
}

/// Opens `count` descriptions of the null device, which are descriptions of one file, as the
/// caller, after forgetting the deliveries and the threads that earlier tests left.
fn set_up<const N: usize>() -> [c_int; N] {
    ::vfs::fd::set_current_process(ProcessIdentifier::from(CALLER));
    deliveries();
    ANSWERED.lock().take();
    GONE.lock().clear();
    VANISHING.lock().clear();
    ::core::array::from_fn(|_| ::vfs::fd::vfs_open("/dev/null", O_RDWR).expect("open null device"))
}

/// Closes `fds`, serves their release, and forgets the caller.
fn tear_down(fds: &[c_int]) {
    for &fd in fds {
        ::vfs::fd::vfs_close(fd).expect("close description");
    }
    serve_released();
    let _reclaim: ::vfs::fd::ProcessExitReclaim =
        ::vfs::fd::vfs_process_exit(ProcessIdentifier::from(CALLER));
}

//==================================================================================================
// Tests
//==================================================================================================

/// Tests that the requests that never wait are answered at once, and that a description that
/// loses its last descriptor gives its lock up once vfsd serves the released descriptions.
#[test]
fn requests_that_never_wait_are_answered_at_once() {
    use SystemCallMessageKind::*;
    let _serial = SERIAL.lock();
    let [first, second]: [c_int; 2] = set_up();
    let lock = |fd: c_int, operation: c_int| request(FileLockRequest, fd, operation);
    assert_eq!(lock(first, LOCK_EX | LOCK_NB), Ok((FileLockResponse, 0)));
    assert_eq!(lock(second, LOCK_SH | LOCK_NB), Err(ErrorCode::TryAgain), "it conflicts");
    assert_eq!(lock(first, LOCK_UN), Ok((FileLockResponse, 0)));
    assert_eq!(lock(second, LOCK_SH | LOCK_NB), Ok((FileLockResponse, 0)));
    assert_eq!(lock(first, LOCK_SH | LOCK_NB), Ok((FileLockResponse, 0)), "shared locks");
    assert_eq!(lock(-1, LOCK_UN), Err(ErrorCode::BadFile));
    let invalid: Answer = lock(first, LOCK_SH | LOCK_EX | LOCK_NB);
    assert_eq!(invalid, Err(ErrorCode::InvalidArgument));
    let cancelled: Answer = request(FileLockCancelRequest, first, 0);
    assert_eq!(cancelled, Ok((FileLockCancelResponse, 0)), "no wait to cancel");
    assert_eq!(request(FileLockResponse, first, LOCK_UN), Err(ErrorCode::InvalidMessage));

    ::vfs::fd::vfs_close(second).expect("close second description");
    let early: Answer = lock(first, LOCK_EX | LOCK_NB);
    assert_eq!(early, Err(ErrorCode::TryAgain), "the lock should last until vfsd serves it");
    serve_released();
    assert_eq!(lock(first, LOCK_EX | LOCK_NB), Ok((FileLockResponse, 0)), "released lock");
    assert_eq!(deliveries(), [], "no request waited");
    tear_down(&[first]);
}

/// Tests that a request that waits is answered once the lock that held it up is given up, with a
/// deferred empty push before the response, and that it then holds the lock.
#[test]
fn waiting_requests_get_a_push_before_their_response() {
    use SystemCallMessageKind::*;
    let _serial = SERIAL.lock();
    let [holder, waiter]: [c_int; 2] = set_up();
    assert_eq!(request(FileLockRequest, holder, LOCK_EX | LOCK_NB), Ok((FileLockResponse, 0)));
    wait(2, 7, waiter, LOCK_EX);
    assert_eq!(deliveries(), [], "the request should wait");

    assert_eq!(request(FileLockRequest, holder, LOCK_UN), Ok((FileLockResponse, 0)));
    let expected: [Delivery; 2] = [Delivery::Push(2, 7), Delivery::Response(2, Ok(()))];
    assert_eq!(deliveries(), expected, "the push should come before the response");
    let held: Answer = request(FileLockRequest, holder, LOCK_SH | LOCK_NB);
    assert_eq!(held, Err(ErrorCode::TryAgain), "the waiter should hold the lock");
    tear_down(&[holder, waiter]);
}

/// Tests that a lock granted to a thread that is gone, or that terminates once its push is
/// registered and so gets no response, is taken back, so that the next request that waits gets it,
/// and that so is a lock that a request which never waits gets without a response.
#[test]
fn grants_to_threads_that_are_gone_are_taken_back() {
    use SystemCallMessageKind::*;
    let _serial = SERIAL.lock();
    let [holder, gone, vanished, waiter]: [c_int; 4] = set_up();
    assert_eq!(request(FileLockRequest, holder, LOCK_EX | LOCK_NB), Ok((FileLockResponse, 0)));
    wait(2, 7, gone, LOCK_EX);
    wait(3, 8, vanished, LOCK_EX);
    wait(4, 9, waiter, LOCK_EX);
    GONE.lock().push(2);
    VANISHING.lock().extend([3, 5]);

    assert_eq!(request(FileLockRequest, holder, LOCK_UN), Ok((FileLockResponse, 0)));
    let expected: [Delivery; 3] = [
        Delivery::Push(3, 8),
        Delivery::Push(4, 9),
        Delivery::Response(4, Ok(())),
    ];
    assert_eq!(deliveries(), expected, "the last request should get the lock");
    for description in [gone, vanished] {
        let held: Answer = request(FileLockRequest, description, LOCK_EX | LOCK_NB);
        assert_eq!(
            held,
            Err(ErrorCode::TryAgain),
            "a thread without an answer should hold no lock"
        );
    }
    // So is the shared lock that a request which never waits gets for the last description.
    let operation: c_int = LOCK_SH | LOCK_NB;
    let converted: Option<Message> = send_request((5, 10, 10), FileLockRequest, waiter, operation);
    assert!(converted.is_none(), "vfsd should send the answer itself");
    let shared: Answer = request(FileLockRequest, holder, LOCK_SH | LOCK_NB);
    assert_eq!(shared, Err(ErrorCode::TryAgain), "the exclusive lock should be back");
    tear_down(&[holder, gone, vanished, waiter]);
}

/// Tests that a cancellation withdraws its own request only, and tells whether the daemon still
/// had it.
#[test]
fn cancellations_withdraw_their_own_request() {
    use SystemCallMessageKind::*;
    let _serial = SERIAL.lock();
    let [holder, cancelled, waiter]: [c_int; 3] = set_up();
    assert_eq!(request(FileLockRequest, holder, LOCK_EX | LOCK_NB), Ok((FileLockResponse, 0)));
    wait(2, 7, cancelled, LOCK_EX);
    wait(2, 8, waiter, LOCK_SH);
    assert!(cancel_request(2, 7), "the request should still wait");
    assert!(!cancel_request(2, 7), "the request should be withdrawn");

    assert_eq!(request(FileLockRequest, holder, LOCK_UN), Ok((FileLockResponse, 0)));
    let expected: [Delivery; 2] = [Delivery::Push(2, 8), Delivery::Response(2, Ok(()))];
    assert_eq!(deliveries(), expected, "only the other request should be answered");
    tear_down(&[holder, cancelled, waiter]);
}

/// Tests that the descriptions that an event drops give their locks and requests up before any
/// request is granted, so that a request of such a description fails rather than gets a lock.
#[test]
fn released_descriptions_give_up_before_grants() {
    use SystemCallMessageKind::*;
    let _serial = SERIAL.lock();
    let [holder, released, waiter]: [c_int; 3] = set_up();
    assert_eq!(request(FileLockRequest, holder, LOCK_EX | LOCK_NB), Ok((FileLockResponse, 0)));
    wait(2, 7, released, LOCK_EX);
    wait(3, 8, waiter, LOCK_SH);
    ::vfs::fd::vfs_close(holder).expect("close holder");
    ::vfs::fd::vfs_close(released).expect("close released description");

    serve_released();
    let expected: [Delivery; 4] = [
        Delivery::Push(2, 7),
        Delivery::Response(2, Err(ErrorCode::BadFile)),
        Delivery::Push(3, 8),
        Delivery::Response(3, Ok(())),
    ];
    assert_eq!(deliveries(), expected, "the released request should fail first");
    tear_down(&[waiter]);
}
