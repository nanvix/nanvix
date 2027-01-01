// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use crate::tests::VFS_SERIAL;
use ::sys::ipc::{
    MessageType,
    RequestIdentifier,
};
use ::sysapi::fcntl::{
    file_access_mode::O_RDWR,
    file_control_request::F_DUPFD_CLOEXEC,
    file_creation_flags::O_CREAT,
};
use ::syscall::{
    SystemCallMessage,
    unistd::message::CloseRequest,
};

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

/// Answer that vfsd sent to a process of the tests that never waits.
static ANSWERED: ::spin::Mutex<Option<Message>> = ::spin::Mutex::new(None);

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
    if PROCESSES.contains(&tid) {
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

/// Processes of the requests of the tests.
const PROCESSES: [i32; 2] = [0x3779, 0x377a];

/// Mount of the file that a description seeks in.
const MOUNT: &str = "/record-lock-tests";

/// File that a description seeks in, which the null device cannot do.
const SEEKABLE_FILE: &str = "/record-lock-tests/file";

/// Identifier of the cancellations of the tests.
const CANCELLATION: u32 = 99;

/// Returns the lock of type `l_type` on `len` bytes at offset `start` from the start of the file.
fn lock(l_type: c_short, start: off_t, len: off_t) -> flock {
    flock {
        l_type,
        l_start: start,
        l_len: len,
        ..flock::default()
    }
}

/// Sends request `request` of thread `tid` of process `pid`, of kind `kind`, with `command` on
/// descriptor `fd` for `lock`, or on request `target` of the thread for a cancellation, and returns
/// the response to send at once, if any.
fn send_request(
    (pid, tid, request, target): (i32, i32, u32, u32),
    kind: SystemCallMessageKind,
    (fd, command): (c_int, c_int),
    lock: &flock,
) -> Option<Message> {
    ::vfs::fd::set_current_process(ProcessIdentifier::from(pid));
    let target: RequestIdentifier = RequestIdentifier::from_raw(target);
    let thread: ThreadIdentifier = ThreadIdentifier::from(tid);
    let message: Message = RecordLockRequest::build(thread, kind, fd, command, lock, target);
    let message: SystemCallMessage =
        SystemCallMessage::try_from_bytes(message.payload).expect("request should decode");
    let sender: MessageSender = MessageSender::new(ProcessIdentifier::from(pid), thread);
    let context: ResponseContext =
        ResponseContext::new(sender, RequestIdentifier::from_raw(request));
    handle_request(context, kind, RecordLockRequest::from_bytes(message.payload))
}

/// Sends a request of process `pid` with `command` on descriptor `fd` for `lock`, which vfsd
/// answers at once, and returns the lock that the response reports.
fn request(pid: i32, command: c_int, fd: c_int, lock: &flock) -> Result<flock, ErrorCode> {
    let kind: SystemCallMessageKind = SystemCallMessageKind::RecordLockRequest;
    let response: Message = send_request((pid, pid, 1, 1), kind, (fd, command), lock)
        .or_else(|| ANSWERED.lock().take())
        .expect("request should be answered at once");
    if response.status != 0 {
        return Err(ErrorCode::try_from(response.status).expect("response should carry an error"));
    }
    let message: SystemCallMessage =
        SystemCallMessage::try_from_bytes(response.payload).expect("response should decode");
    assert_eq!(message.kind(), SystemCallMessageKind::RecordLockResponse);
    Ok(RecordLockResponse::from_bytes(message.payload).lock())
}

/// Sets `lock` with `F_SETLK` on descriptor `fd` of process `pid`.
fn set_lock(pid: i32, fd: c_int, lock: flock) -> Result<(), ErrorCode> {
    request(pid, F_SETLK, fd, &lock).map(drop)
}

/// Sends request `request` of thread `tid` of process `pid` with `F_SETLKW` on descriptor `fd` for
/// `lock`, and asserts that vfsd answers it later, if at all.
fn wait((pid, tid, request): (i32, i32, u32), fd: c_int, lock: flock) {
    let kind: SystemCallMessageKind = SystemCallMessageKind::RecordLockRequest;
    let response: Option<Message> =
        send_request((pid, tid, request, request), kind, (fd, F_SETLKW), &lock);
    assert!(response.is_none(), "a request that may wait should be answered later");
}

/// Withdraws request `request` of thread `tid` of process `pid`, and returns whether vfsd still had
/// it.
fn cancel_request(pid: i32, tid: i32, request: u32) -> bool {
    let kind: SystemCallMessageKind = SystemCallMessageKind::RecordLockCancelRequest;
    let response: Message =
        send_request((pid, tid, CANCELLATION, request), kind, (-1, 0), &flock::default())
            .expect("a cancellation should be answered at once");
    let message: SystemCallMessage =
        SystemCallMessage::try_from_bytes(response.payload).expect("response should decode");
    RecordLockResponse::from_bytes(message.payload).waited()
}

/// Returns the deliveries that the doubles recorded since the last call.
fn deliveries() -> Vec<Delivery> {
    ::core::mem::take(&mut *DELIVERIES.lock())
}

/// Closes descriptor `fd` of process `pid` as vfsd serves a close request with `flags`, and then
/// serves the closed descriptors.
fn close(pid: i32, fd: c_int, flags: u32) {
    ::vfs::fd::set_current_process(ProcessIdentifier::from(pid));
    let thread: ThreadIdentifier = ThreadIdentifier::from(pid);
    let message: Message = CloseRequest::build_with_flags(
        thread,
        fd,
        flags,
        ProcessIdentifier::VFSD,
        MessageType::Ipc,
    );
    let message: SystemCallMessage =
        SystemCallMessage::try_from_bytes(message.payload).expect("request should decode");
    let response: Message = crate::handler::short::handle_close(thread, message);
    let status: i32 = response.status;
    assert_eq!(status, 0, "the close should succeed");
    serve_closed();
}

/// Opens a description of the null device in each process of the tests, after forgetting the
/// deliveries, the threads, and the closed descriptors that earlier tests left.
fn set_up() -> [c_int; 2] {
    deliveries();
    ANSWERED.lock().take();
    GONE.lock().clear();
    VANISHING.lock().clear();
    ::vfs::record_lock::take_closed();
    PROCESSES.map(|pid| {
        ::vfs::fd::set_current_process(ProcessIdentifier::from(pid));
        ::vfs::fd::vfs_open("/dev/null", O_RDWR).expect("open null device")
    })
}

/// Gives up the locks of the processes of the tests, and forgets them.
fn tear_down() {
    for pid in PROCESSES.map(ProcessIdentifier::from) {
        let _reclaim: ::vfs::fd::ProcessExitReclaim = ::vfs::fd::vfs_process_exit(pid);
        release_process(pid);
    }
    ::vfs::record_lock::take_closed();
}

//==================================================================================================
// Tests
//==================================================================================================

/// Tests that the requests that never wait are answered at once, that `F_GETLK` reports the lock
/// that conflicts, and that invalid requests fail.
#[test]
fn requests_that_never_wait_are_answered_at_once() {
    let _serial = VFS_SERIAL.lock();
    let [first, second]: [c_int; 2] = set_up();
    let [one, two]: [i32; 2] = PROCESSES;
    assert_eq!(set_lock(one, first, lock(F_WRLCK, 0, 10)), Ok(()));
    assert_eq!(set_lock(two, second, lock(F_RDLCK, 5, 1)), Err(ErrorCode::TryAgain));
    let reported: Result<flock, ErrorCode> = request(two, F_GETLK, second, &lock(F_RDLCK, 0, 0));
    let fields = |lock: flock| (lock.l_type, lock.l_start, lock.l_len, lock.l_pid);
    assert_eq!(reported.map(fields), Ok((F_WRLCK, 0, 10, one)), "the conflicting lock");
    let own: Result<flock, ErrorCode> = request(one, F_GETLK, first, &lock(F_WRLCK, 0, 0));
    assert_eq!(own.map(|own| own.l_type), Ok(F_UNLCK), "its own lock should not conflict");
    let current: flock = flock {
        l_whence: c_short::try_from(SEEK_CUR).expect("SEEK_CUR fits"),
        ..lock(F_RDLCK, 10, 0)
    };
    assert_eq!(set_lock(two, second, current), Ok(()), "the bytes after the write lock");

    let invalid: [(c_int, flock, ErrorCode); 5] = [
        (F_SETLK, lock(42, 0, 0), ErrorCode::InvalidArgument),
        (F_GETLK, lock(F_UNLCK, 0, 0), ErrorCode::InvalidArgument),
        (
            F_SETLK,
            flock {
                l_whence: 42,
                ..lock(F_RDLCK, 0, 0)
            },
            ErrorCode::InvalidArgument,
        ),
        (F_SETLK, lock(F_RDLCK, 3, -4), ErrorCode::InvalidArgument),
        (F_DUPFD_CLOEXEC, lock(F_RDLCK, 0, 0), ErrorCode::InvalidArgument),
    ];
    for (command, lock, error) in invalid {
        assert_eq!(request(two, command, second, &lock).map(drop), Err(error));
    }
    assert_eq!(set_lock(two, -1, lock(F_UNLCK, 0, 0)), Err(ErrorCode::BadFile));
    assert_eq!(set_lock(one, first, lock(F_UNLCK, 0, 0)), Ok(()));
    assert_eq!(set_lock(two, second, lock(F_WRLCK, 0, 0)), Ok(()), "the lock should be gone");
    assert_eq!(deliveries(), [], "no request waited");
    tear_down();
}

/// Tests that a range from the offset of a descriptor starts at the offset of its open file
/// description, which the null device of the other tests leaves at zero.
#[test]
fn ranges_from_the_offset_start_at_the_offset_of_the_description() {
    let _serial = VFS_SERIAL.lock();
    set_up();
    assert!(::vfs::init().is_ok() || ::vfs::is_initialized(), "the VFS should be initialized");
    ::vfs::state::create_mount(MOUNT, ::vfs::state::MIN_FAT_SIZE).expect("create mount");
    let [one, two]: [i32; 2] = PROCESSES;
    let fds: [c_int; 2] = PROCESSES.map(|pid| {
        ::vfs::fd::set_current_process(ProcessIdentifier::from(pid));
        ::vfs::fd::vfs_open(SEEKABLE_FILE, O_RDWR | O_CREAT).expect("open file")
    });
    ::vfs::fd::set_current_process(ProcessIdentifier::from(one));
    assert_eq!(::vfs::fd::vfs_lseek(fds[0], 12, SEEK_SET), Ok(12));
    let current: flock = flock {
        l_whence: c_short::try_from(SEEK_CUR).expect("SEEK_CUR fits"),
        ..lock(F_WRLCK, -2, 4)
    };
    assert_eq!(set_lock(one, fds[0], current), Ok(()));
    let reported: Result<flock, ErrorCode> = request(two, F_GETLK, fds[1], &lock(F_RDLCK, 0, 0));
    let fields = |lock: flock| (lock.l_type, lock.l_start, lock.l_len, lock.l_pid);
    assert_eq!(reported.map(fields), Ok((F_WRLCK, 10, 4, one)), "the bytes 10 to 13");

    for (pid, fd) in PROCESSES.into_iter().zip(fds) {
        ::vfs::fd::set_current_process(ProcessIdentifier::from(pid));
        ::vfs::fd::vfs_close(fd).expect("close file");
    }
    tear_down();
    ::vfs::state::unmount(MOUNT).expect("unmount");
}

/// Tests that a request that waits is answered once the lock that held it up is given up, with a
/// deferred empty push before the response, that it then holds the lock, and that a request that
/// would deadlock fails at once.
#[test]
fn waiting_requests_get_their_locks_unless_they_deadlock() {
    let _serial = VFS_SERIAL.lock();
    let [first, second]: [c_int; 2] = set_up();
    let [one, two]: [i32; 2] = PROCESSES;
    assert_eq!(set_lock(one, first, lock(F_WRLCK, 0, 1)), Ok(()));
    assert_eq!(set_lock(two, second, lock(F_WRLCK, 1, 1)), Ok(()));
    wait((one, 3, 7), first, lock(F_WRLCK, 1, 1));
    assert_eq!(deliveries(), [], "the request should wait");
    wait((two, 4, 8), second, lock(F_RDLCK, 0, 1));
    let deadlock: [Delivery; 2] = [
        Delivery::Push(4, 8),
        Delivery::Response(4, Err(ErrorCode::Deadlock)),
    ];
    assert_eq!(deliveries(), deadlock, "the request would wait for itself");

    assert_eq!(set_lock(two, second, lock(F_UNLCK, 0, 0)), Ok(()));
    let granted: [Delivery; 2] = [Delivery::Push(3, 7), Delivery::Response(3, Ok(()))];
    assert_eq!(deliveries(), granted, "the push should come before the response");
    assert_eq!(set_lock(two, second, lock(F_RDLCK, 1, 1)), Err(ErrorCode::TryAgain));
    tear_down();
}

/// Tests that a cancellation withdraws its own request only, and that a request whose thread is
/// gone, or terminates before the response reaches it, changes no lock, whether it waited or not.
#[test]
fn withdrawn_requests_get_no_lock() {
    let _serial = VFS_SERIAL.lock();
    let [first, second]: [c_int; 2] = set_up();
    let [one, two]: [i32; 2] = PROCESSES;
    assert_eq!(set_lock(one, first, lock(F_WRLCK, 0, 0)), Ok(()));
    wait((two, 3, 7), second, lock(F_WRLCK, 0, 1));
    wait((two, 4, 8), second, lock(F_WRLCK, 1, 1));
    wait((two, 5, 9), second, lock(F_WRLCK, 2, 1));
    wait((two, 6, 10), second, lock(F_WRLCK, 3, 1));
    assert!(cancel_request(two, 3, 7), "the request should still wait");
    assert!(!cancel_request(two, 3, 7), "the request should be withdrawn");
    GONE.lock().push(4);
    VANISHING.lock().push(6);

    assert_eq!(set_lock(one, first, lock(F_UNLCK, 0, 0)), Ok(()));
    let granted: [Delivery; 3] = [
        Delivery::Push(5, 9),
        Delivery::Response(5, Ok(())),
        Delivery::Push(6, 10),
    ];
    assert_eq!(deliveries(), granted, "only the third request should get its lock");
    let kind: SystemCallMessageKind = SystemCallMessageKind::RecordLockRequest;
    let unanswered: Option<Message> =
        send_request((two, 6, 11, 11), kind, (second, F_SETLK), &lock(F_WRLCK, 4, 1));
    assert!(unanswered.is_none(), "vfsd should send the answer itself");
    assert_eq!(set_lock(one, first, lock(F_WRLCK, 0, 2)), Ok(()), "no other lock should be held");
    assert_eq!(set_lock(one, first, lock(F_WRLCK, 3, 2)), Ok(()), "nor any later one");
    tear_down();
}

/// Tests that closing any descriptor of a file gives the locks of its process on the file up once
/// vfsd serves the closed descriptors, and fails the requests that wait through that descriptor
/// before it grants any request.
#[test]
fn closed_descriptors_release_the_locks_of_their_process() {
    let _serial = VFS_SERIAL.lock();
    let [first, second]: [c_int; 2] = set_up();
    let [one, two]: [i32; 2] = PROCESSES;
    ::vfs::fd::set_current_process(ProcessIdentifier::from(one));
    let other: c_int = ::vfs::fd::vfs_open("/dev/null", O_RDWR).expect("open null device");
    assert_eq!(set_lock(one, first, lock(F_WRLCK, 0, 0)), Ok(()));
    ::vfs::fd::set_current_process(ProcessIdentifier::from(two));
    let closed: c_int = ::vfs::fd::vfs_open("/dev/null", O_RDWR).expect("open null device");
    wait((two, 3, 7), closed, lock(F_WRLCK, 0, 1));
    wait((two, 4, 8), second, lock(F_WRLCK, 0, 1));

    ::vfs::fd::set_current_process(ProcessIdentifier::from(one));
    ::vfs::fd::vfs_close(other).expect("close another descriptor");
    let early: Result<(), ErrorCode> = set_lock(two, second, lock(F_RDLCK, 5, 1));
    assert_eq!(early, Err(ErrorCode::TryAgain), "the lock should last until vfsd serves it");
    ::vfs::fd::set_current_process(ProcessIdentifier::from(two));
    ::vfs::fd::vfs_close(closed).expect("close the descriptor of a request");
    serve_closed();
    let expected: [Delivery; 4] = [
        Delivery::Push(3, 7),
        Delivery::Response(3, Err(ErrorCode::BadFile)),
        Delivery::Push(4, 8),
        Delivery::Response(4, Ok(())),
    ];
    assert_eq!(deliveries(), expected, "the request through the closed descriptor should fail");
    tear_down();
}

/// Tests that the locks of a process that exits are given up, and that the requests that they held
/// up are granted.
#[test]
fn exit_releases_the_locks_of_the_process() {
    let _serial = VFS_SERIAL.lock();
    let [first, second]: [c_int; 2] = set_up();
    let [one, two]: [i32; 2] = PROCESSES;
    assert_eq!(set_lock(one, first, lock(F_RDLCK, 0, 0)), Ok(()));
    wait((two, 3, 7), second, lock(F_WRLCK, 0, 0));
    release_process(ProcessIdentifier::from(one));
    let granted: [Delivery; 2] = [Delivery::Push(3, 7), Delivery::Response(3, Ok(()))];
    assert_eq!(deliveries(), granted);
    tear_down();
}

/// Tests that the close of a descriptor that the C library holds for its own use, such as the
/// duplicate of the descriptor of an asynchronous I/O request, gives up no lock of its process, as
/// the close of a descriptor of the program does.
#[test]
fn internal_closes_keep_the_locks_of_their_process() {
    let _serial = VFS_SERIAL.lock();
    let [first, second]: [c_int; 2] = set_up();
    let [one, two]: [i32; 2] = PROCESSES;
    assert_eq!(set_lock(one, first, lock(F_WRLCK, 0, 0)), Ok(()));
    ::vfs::fd::set_current_process(ProcessIdentifier::from(one));
    let held: c_int = ::vfs::fd::vfs_dup(first).expect("duplicate descriptor");

    close(one, held, CloseRequest::KEEP_RECORD_LOCKS);
    let kept: Result<(), ErrorCode> = set_lock(two, second, lock(F_WRLCK, 0, 0));
    assert_eq!(kept, Err(ErrorCode::TryAgain), "the lock should outlive the internal close");
    close(one, first, 0);
    assert_eq!(set_lock(two, second, lock(F_WRLCK, 0, 0)), Ok(()), "a close of the program");
    tear_down();
}
