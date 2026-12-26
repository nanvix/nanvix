// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use crate::NetBackend;
use ::std::{
    net::UdpSocket,
    sync::{
        mpsc,
        Arc,
    },
    thread,
    time::{
        Duration,
        Instant,
    },
};
use ::sysapi::{
    ffi::c_short,
    poll::poll_flags::POLLIN,
};
use ::syscall::{
    netinet::in_::Protocol,
    sys::socket::{
        AddressFamily,
        SocketAddress,
        SocketType,
    },
};

//==================================================================================================
// Helpers
//==================================================================================================

/// Time that a wait gets to block before the test goes on.
const BLOCK_DELAY: Duration = Duration::from_millis(200);

/// Time that a wait that should end promptly gets to end.
const RETURN_TIMEOUT: Duration = Duration::from_secs(10);

/// Number of threads that wait on the same cancellation at once.
const WAITERS: usize = 2;

/// Result of a poll.
type PollResult = Result<c_short, NetError>;

/// Creates a UDP socket bound to a loopback port, and returns it with its port.
fn udp_socket(backend: &NetBackend) -> (i32, u16) {
    let fd: i32 = backend
        .socket(AddressFamily::Inet, SocketType::Datagram, Protocol::Udp)
        .expect("create a socket");
    backend
        .bind(fd, &crate::test::loopback(0))
        .expect("bind the socket");
    let addr: SocketAddress = backend.getsockname(fd).expect("get the address");
    (fd, crate::test::port(&addr))
}

/// Polls the socket `fd` for input on another thread, with a wait that `cancellation` ends, and
/// returns the receiver of the result.
fn spawn_poll(fd: i32, cancellation: &Arc<Cancellation>) -> mpsc::Receiver<PollResult> {
    let (sender, receiver): (mpsc::Sender<PollResult>, mpsc::Receiver<PollResult>) =
        mpsc::channel();
    let cancellation: Arc<Cancellation> = Arc::clone(cancellation);
    thread::spawn(move || {
        let backend: NetBackend = NetBackend::new().expect("networking should initialize");
        // The receiver is gone only if the test failed already.
        let _ = sender.send(backend.poll_socket(fd, POLLIN, Some(&cancellation)));
    });
    receiver
}

//==================================================================================================
// Unit Tests
//==================================================================================================

/// Tests that a poll that waits returns once the socket is ready, and that one that does not wait
/// returns at once.
#[test]
fn poll_waits_until_the_socket_is_ready() {
    let backend: NetBackend = NetBackend::new().expect("networking should initialize");
    let (fd, port): (i32, u16) = udp_socket(&backend);
    let revents: c_short = backend
        .poll_socket(fd, POLLIN, None)
        .expect("poll the socket");
    assert_eq!(revents, 0, "the socket should not be readable yet");

    let polled: mpsc::Receiver<PollResult> = spawn_poll(fd, &Arc::new(Cancellation::new()));
    thread::sleep(BLOCK_DELAY);
    assert!(polled.try_recv().is_err(), "the poll should wait for the socket");
    let sender: UdpSocket = UdpSocket::bind("127.0.0.1:0").expect("bind a sender");
    sender
        .send_to(b"ping", ("127.0.0.1", port))
        .expect("send a datagram");
    let result: PollResult = polled
        .recv_timeout(RETURN_TIMEOUT)
        .expect("the poll should return promptly");
    assert_eq!(result.expect("the poll should succeed"), POLLIN);

    backend.close(fd).expect("close the socket");
}

/// Tests that cancelling sets the latch of the cancellation, which ends every wait on it, which
/// fails with `ECANCELED` promptly, and that the waits that start afterwards end at once.
#[test]
fn cancel_ends_waits_for_good() {
    let backend: NetBackend = NetBackend::new().expect("networking should initialize");
    let (fd, _): (i32, u16) = udp_socket(&backend);
    let cancellation: Arc<Cancellation> = Arc::new(Cancellation::new());
    let mut latch: [RawPollFd; 1] = [poll_fd(
        cancellation.latch().expect("create the latch"),
        PLATFORM_POLLIN,
    )];
    assert_eq!(poll(&mut latch, 0).expect("poll the latch"), 0, "the latch should not be set");

    let polls: Vec<mpsc::Receiver<PollResult>> = (0..WAITERS)
        .map(|_| spawn_poll(fd, &cancellation))
        .collect();
    thread::sleep(BLOCK_DELAY);
    cancellation.cancel().expect("cancel the waits");
    // The waits also end once they check the cancellation again, so only the latch tells that they
    // ended at once.
    let timeout: libc::c_int =
        libc::c_int::try_from(RETURN_TIMEOUT.as_millis()).expect("the timeout should fit");
    assert_eq!(poll(&mut latch, timeout).expect("poll the latch"), 1, "the latch should be set");
    for polled in polls.into_iter().chain([spawn_poll(fd, &cancellation)]) {
        let result: PollResult = polled
            .recv_timeout(RETURN_TIMEOUT)
            .expect("the poll should return promptly");
        assert!(
            matches!(result, Err(NetError::Errno(ErrorCode::OperationCanceled))),
            "the poll should be cancelled, got {result:?}"
        );
    }
    cancellation
        .cancel()
        .expect("cancelling again should do nothing");

    backend.close(fd).expect("close the socket");
}

/// Tests that a poll that waits fails with `ECANCELED` if its cancellation was cancelled, even if
/// the socket is ready.
#[test]
fn cancelled_poll_fails_on_a_ready_socket() {
    let backend: NetBackend = NetBackend::new().expect("networking should initialize");
    let (fd, port): (i32, u16) = udp_socket(&backend);
    let sender: UdpSocket = UdpSocket::bind("127.0.0.1:0").expect("bind a sender");
    sender
        .send_to(b"ping", ("127.0.0.1", port))
        .expect("send a datagram");
    let revents: c_short = backend
        .poll_socket(fd, POLLIN, Some(&Cancellation::new()))
        .expect("poll the socket");
    assert_eq!(revents, POLLIN, "the socket should be readable");

    let cancellation: Cancellation = Cancellation::new();
    cancellation.cancel().expect("cancel the waits");
    let result: PollResult = backend.poll_socket(fd, POLLIN, Some(&cancellation));
    assert!(
        matches!(result, Err(NetError::Errno(ErrorCode::OperationCanceled))),
        "the poll should be cancelled, got {result:?}"
    );

    backend.close(fd).expect("close the socket");
}

/// Tests that a cancellation that comes before a call committed to its result reports it, and that
/// no attempt of the call runs afterwards, so that the call consumes nothing.
#[test]
fn cancel_before_commit_stops_the_call() {
    let cancellation: Cancellation = Cancellation::new();
    let pending: Result<(), NetError> =
        cancellation.attempt(|| Err(NetError::Errno(ErrorCode::TryAgain)));
    assert!(pending.is_err_and(|error| error.is_would_block()), "the attempt should run");
    assert!(
        cancellation.cancel_before_commit(),
        "a would-block attempt should not commit the call"
    );
    let result: Result<(), NetError> =
        cancellation.attempt(|| panic!("the attempt should not run"));
    assert!(
        matches!(result, Err(NetError::Errno(ErrorCode::OperationCanceled))),
        "the call should be cancelled, got {result:?}"
    );
}

/// Tests that a cancellation that comes after a call committed to its result reports it, so that
/// the call is answered with that result, and still ends the waits of the call.
#[test]
fn cancel_after_commit_keeps_the_result() {
    let cancellation: Cancellation = Cancellation::new();
    let accepted: Result<i32, NetError> = cancellation.attempt(|| Ok(42));
    assert_eq!(accepted.expect("the attempt should run"), 42);
    assert!(
        !cancellation.cancel_before_commit(),
        "a cancellation after a successful attempt should report the commit"
    );
    assert!(
        matches!(cancellation.check(), Err(NetError::Errno(ErrorCode::OperationCanceled))),
        "the waits of the call should end"
    );
}

/// Tests that a wait ends with `EAGAIN` once the timeout of its cancellation expires, and not
/// before, while a poll whose socket is ready returns its events even after that.
#[test]
fn timeout_ends_waits_with_eagain() {
    let backend: NetBackend = NetBackend::new().expect("networking should initialize");
    let (fd, port): (i32, u16) = udp_socket(&backend);
    let cancellation: Cancellation = Cancellation::new();
    let start: Instant = Instant::now();
    cancellation.set_timeout(Some(BLOCK_DELAY));
    let result: PollResult = backend.poll_socket(fd, POLLIN, Some(&cancellation));
    assert!(
        matches!(result, Err(NetError::Errno(ErrorCode::TryAgain))),
        "the poll should time out, got {result:?}"
    );
    assert!(start.elapsed() >= BLOCK_DELAY, "the poll should wait until the timeout expires");

    let sender: UdpSocket = UdpSocket::bind("127.0.0.1:0").expect("bind a sender");
    sender
        .send_to(b"ping", ("127.0.0.1", port))
        .expect("send a datagram");
    backend
        .poll_socket(fd, POLLIN, Some(&Cancellation::new()))
        .expect("wait for the datagram");
    let revents: c_short = backend
        .poll_socket(fd, POLLIN, Some(&cancellation))
        .expect("a poll that does not wait should not time out");
    assert_eq!(revents, POLLIN, "the socket should be readable");

    backend.close(fd).expect("close the socket");
}

/// Tests that a wait ends once its cancellation is cancelled even if the latch of the cancellation
/// could not be set, since the wait checks the cancellation again.
#[test]
fn waits_check_the_cancellation_again() {
    let backend: NetBackend = NetBackend::new().expect("networking should initialize");
    let (fd, _): (i32, u16) = udp_socket(&backend);
    let cancellation: Arc<Cancellation> = Arc::new(Cancellation::new());

    let polled: mpsc::Receiver<PollResult> = spawn_poll(fd, &cancellation);
    thread::sleep(BLOCK_DELAY);
    // Cancels without setting the latch, as when setting it fails.
    cancellation.state().cancelled = true;
    let result: PollResult = polled
        .recv_timeout(RETURN_TIMEOUT)
        .expect("the poll should return promptly");
    assert!(
        matches!(result, Err(NetError::Errno(ErrorCode::OperationCanceled))),
        "the poll should be cancelled, got {result:?}"
    );

    backend.close(fd).expect("close the socket");
}

/// Tests that a wait whose latch could not be set ends even if signals interrupt it more often
/// than it checks its cancellation on its own, since it checks it after each interruption.
#[cfg(target_os = "linux")]
#[test]
fn interrupted_waits_check_the_cancellation_again() {
    use ::std::{
        os::unix::thread::JoinHandleExt,
        time::Instant,
    };

    /// Time between two signals, shorter than the time between the checks of a wait.
    const SIGNAL_INTERVAL: Duration = Duration::from_millis(100);

    /// Handles a signal, without restarting the call that it interrupts.
    extern "C" fn ignore(_: libc::c_int) {}

    let backend: NetBackend = NetBackend::new().expect("networking should initialize");
    let (fd, _): (i32, u16) = udp_socket(&backend);
    // SAFETY: the action is valid, and its handler does nothing.
    let installed: libc::c_int = unsafe {
        let mut action: libc::sigaction = ::core::mem::zeroed();
        action.sa_sigaction = ignore as extern "C" fn(libc::c_int) as libc::sighandler_t;
        libc::sigaction(libc::SIGUSR1, &action, ::core::ptr::null_mut())
    };
    assert_eq!(installed, 0, "the signal handler should be installed");

    let cancellation: Arc<Cancellation> = Arc::new(Cancellation::new());
    let wait: Arc<Cancellation> = Arc::clone(&cancellation);
    let waiter: thread::JoinHandle<PollResult> = thread::spawn(move || {
        let backend: NetBackend = NetBackend::new().expect("networking should initialize");
        backend.poll_socket(fd, POLLIN, Some(&wait))
    });
    thread::sleep(BLOCK_DELAY);
    // Cancels without setting the latch, as when setting it fails.
    cancellation.state().cancelled = true;
    let deadline: Instant = Instant::now() + RETURN_TIMEOUT;
    while !waiter.is_finished() && Instant::now() < deadline {
        // SAFETY: the thread is not joined yet, so its handle is valid.
        unsafe { libc::pthread_kill(waiter.as_pthread_t(), libc::SIGUSR1) };
        thread::sleep(SIGNAL_INTERVAL);
    }
    assert!(waiter.is_finished(), "the poll should return despite the signals");
    let result: PollResult = waiter.join().expect("the poll should not panic");
    assert!(
        matches!(result, Err(NetError::Errno(ErrorCode::OperationCanceled))),
        "the poll should be cancelled, got {result:?}"
    );

    backend.close(fd).expect("close the socket");
}
