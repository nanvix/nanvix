// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use crate::{
    error::NetError,
    test::{
        listening_socket,
        BLOCK_DELAY,
        RETURN_TIMEOUT,
    },
};
use ::std::{
    sync::{
        atomic::{
            AtomicUsize,
            Ordering,
        },
        mpsc,
        Arc,
    },
    thread,
};

//==================================================================================================
// Helpers
//==================================================================================================

/// Number of bytes of the sends of the cancellation tests.
const SIZE: usize = 4096;

/// Number of bytes that the first attempt of a send that makes progress sends.
const PROGRESS: usize = 1024;

/// Result of a send.
type SendResult = Result<isize, NetError>;

/// Returns the error of an attempt that would block.
fn would_block() -> NetError {
    NetError::Errno(ErrorCode::TryAgain)
}

/// Sends `SIZE` bytes with [`send_all`] on another thread, as a call on the socket `fd` that waits
/// with `cancellation`, and whose attempts `attempt` makes in place of the host, and returns the
/// receiver of the result. A listening socket never polls as writable, so such a call waits until
/// it is cancelled.
fn spawn_send(
    fd: i32,
    cancellation: &Arc<Cancellation>,
    attempt: impl FnMut(usize) -> Result<usize, NetError> + Send + 'static,
) -> mpsc::Receiver<SendResult> {
    let (sender, receiver): (mpsc::Sender<SendResult>, mpsc::Receiver<SendResult>) =
        mpsc::channel();
    let cancellation: Arc<Cancellation> = Arc::clone(cancellation);
    thread::spawn(move || {
        // The receiver is gone only if the test failed already.
        let _ = sender.send(send_all(fd, SIZE, Some(&cancellation), attempt));
    });
    receiver
}

//==================================================================================================
// Unit Tests
//==================================================================================================

/// Tests that `send()` rejects a count that exceeds the buffer length.
#[test]
fn send_count_exceeds_buffer() {
    let backend: NetBackend = NetBackend::new().expect("platform initialization should succeed");
    let buf: [u8; 4] = [0; 4];
    let result: Result<isize, NetError> = backend.send(0, &buf, 8, 0, None);
    assert!(result.is_err(), "send with count > buf.len() should fail");
    match result {
        Err(NetError::Errno(code)) => {
            assert_eq!(code, ErrorCode::InvalidArgument, "error should be InvalidArgument");
        },
        other => panic!("expected Errno(InvalidArgument), got {other:?}"),
    }
}

/// Tests that `recv()` rejects a count that exceeds the buffer length.
#[test]
fn recv_count_exceeds_buffer() {
    let backend: NetBackend = NetBackend::new().expect("platform initialization should succeed");
    let mut buf: [u8; 4] = [0; 4];
    let result: Result<isize, NetError> = backend.recv(0, &mut buf, 8, 0, None);
    assert!(result.is_err(), "recv with count > buf.len() should fail");
    match result {
        Err(NetError::Errno(code)) => {
            assert_eq!(code, ErrorCode::InvalidArgument, "error should be InvalidArgument");
        },
        other => panic!("expected Errno(InvalidArgument), got {other:?}"),
    }
}

/// Tests that a send that a cancellation stops while it waits for room, after its first bytes,
/// returns their count: these bytes committed the send, so the cancellation reports that it came
/// too late, and networkd answers the call with that count.
#[test]
fn send_cancelled_after_progress_returns_its_count() {
    let backend: NetBackend = NetBackend::new().expect("networking should initialize");
    let (fd, _): (i32, SocketAddress) = listening_socket(&backend, 1);
    let cancellation: Arc<Cancellation> = Arc::new(Cancellation::new());
    let (waiting, waits): (mpsc::Sender<()>, mpsc::Receiver<()>) = mpsc::channel();
    let sent: mpsc::Receiver<SendResult> = spawn_send(fd, &cancellation, move |offset| {
        if offset == 0 {
            return Ok(PROGRESS);
        }
        // The receiver is gone only if the test failed already.
        let _ = waiting.send(());
        Err(would_block())
    });

    waits
        .recv_timeout(RETURN_TIMEOUT)
        .expect("the send should wait for room");
    assert!(!cancellation.cancel_before_commit(), "the first bytes should commit the send");
    let result: SendResult = sent
        .recv_timeout(RETURN_TIMEOUT)
        .expect("the cancelled send should return promptly");
    assert_eq!(result.expect("the send should succeed"), PROGRESS as isize);

    backend.close(fd).expect("close the socket");
}

/// Tests that a send that a cancellation stops while it waits for room, before it sent any byte,
/// fails with `ECANCELED` and makes no attempt afterwards: the cancellation reports that it came
/// first, and networkd does not answer the call.
#[test]
fn send_cancelled_before_any_byte_fails_with_ecanceled() {
    let backend: NetBackend = NetBackend::new().expect("networking should initialize");
    let (fd, _): (i32, SocketAddress) = listening_socket(&backend, 1);
    let cancellation: Arc<Cancellation> = Arc::new(Cancellation::new());
    let attempts: Arc<AtomicUsize> = Arc::new(AtomicUsize::new(0));
    let (waiting, waits): (mpsc::Sender<()>, mpsc::Receiver<()>) = mpsc::channel();
    let counter: Arc<AtomicUsize> = Arc::clone(&attempts);
    let sent: mpsc::Receiver<SendResult> = spawn_send(fd, &cancellation, move |_| {
        counter.fetch_add(1, Ordering::SeqCst);
        // The receiver is gone only if the test failed already.
        let _ = waiting.send(());
        Err(would_block())
    });

    waits
        .recv_timeout(RETURN_TIMEOUT)
        .expect("the send should wait for room");
    assert!(cancellation.cancel_before_commit(), "a send that sent nothing should be cancelled");
    // Attempts run with the cancellation locked, so none runs after this point.
    let made: usize = attempts.load(Ordering::SeqCst);
    let result: SendResult = sent
        .recv_timeout(RETURN_TIMEOUT)
        .expect("the cancelled send should return promptly");
    assert!(
        matches!(result, Err(NetError::Errno(ErrorCode::OperationCanceled))),
        "the send should fail with ECANCELED, got {result:?}"
    );
    assert_eq!(attempts.load(Ordering::SeqCst), made, "the send should stop attempting");

    backend.close(fd).expect("close the socket");
}

/// Tests that a send whose timeout expires while it waits for room returns the count of the bytes
/// that it sent before, and that one that sent none fails with `EAGAIN`.
#[test]
fn send_timed_out_returns_its_count() {
    let backend: NetBackend = NetBackend::new().expect("networking should initialize");
    let (fd, _): (i32, SocketAddress) = listening_socket(&backend, 1);
    let cancellation: Cancellation = Cancellation::new();
    cancellation.set_timeout(Some(BLOCK_DELAY));
    let progress = |offset: usize| match offset {
        0 => Ok(PROGRESS),
        _ => Err(would_block()),
    };
    let result: SendResult = send_all(fd, SIZE, Some(&cancellation), progress);
    assert_eq!(result.expect("the send should succeed"), PROGRESS as isize);

    cancellation.set_timeout(Some(BLOCK_DELAY));
    let result: SendResult = send_all(fd, SIZE, Some(&cancellation), |_| Err(would_block()));
    assert!(
        matches!(result, Err(NetError::Errno(ErrorCode::TryAgain))),
        "the send should fail with EAGAIN, got {result:?}"
    );

    backend.close(fd).expect("close the socket");
}

/// Tests that a cancellation that races with the attempt that sends the last bytes of a send waits
/// for that attempt, and reports that it came too late, so that the send returns its full count,
/// and networkd answers the call instead of losing its response.
#[test]
fn cancel_racing_with_the_end_of_a_send_gets_the_full_count() {
    let backend: NetBackend = NetBackend::new().expect("networking should initialize");
    let (fd, _): (i32, SocketAddress) = listening_socket(&backend, 1);
    let cancellation: Arc<Cancellation> = Arc::new(Cancellation::new());
    let (started, starts): (mpsc::Sender<()>, mpsc::Receiver<()>) = mpsc::channel();
    let sent: mpsc::Receiver<SendResult> = spawn_send(fd, &cancellation, move |offset| {
        // The receiver is gone only if the test failed already.
        let _ = started.send(());
        // Let the cancellation come while the attempt sends the last bytes.
        thread::sleep(BLOCK_DELAY);
        Ok(SIZE - offset)
    });

    starts
        .recv_timeout(RETURN_TIMEOUT)
        .expect("the send should start");
    assert!(!cancellation.cancel_before_commit(), "the last bytes should commit the send");
    let result: SendResult = sent
        .recv_timeout(RETURN_TIMEOUT)
        .expect("the send should return promptly");
    assert_eq!(result.expect("the send should succeed"), SIZE as isize);

    backend.close(fd).expect("close the socket");
}
