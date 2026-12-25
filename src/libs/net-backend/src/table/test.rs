// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use crate::test::{
    connected_socket,
    full_listener,
    listening_socket,
    port,
    spawn_call,
    BLOCK_DELAY,
    RETURN_TIMEOUT,
};
use ::std::{
    io::Read,
    net::TcpStream,
    sync::mpsc,
    thread,
    time::Duration,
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

/// Time that a peer waits for the end of the stream.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(10);

/// Number of sockets that a test opens while the host must not reuse a descriptor.
const REUSE_ATTEMPTS: usize = 8;

/// Result of a call that a test runs on another thread.
type CallResult = Result<(), NetError>;

/// Asserts that `peer` sees the end of the stream.
fn assert_closed(peer: &mut TcpStream) {
    peer.set_read_timeout(Some(CLOSE_TIMEOUT))
        .expect("set the read timeout");
    let mut buffer: [u8; 1] = [0; 1];
    let count: usize = peer.read(&mut buffer).expect("read from the peer");
    assert_eq!(count, 0, "the peer should see the end of the stream");
}

/// Returns whether the descriptor `fd` names the socket with the address `addr`. Once that socket
/// is closed, the descriptor names no socket, or another one if the host handed it out again,
/// possibly to a concurrent test.
fn names_socket(backend: &NetBackend, fd: i32, addr: &SocketAddress) -> bool {
    backend.getsockname(fd).is_ok_and(|other| other == *addr)
}

/// Runs `call` on another thread on the socket that `pinned` pinned, with the cancellation of the
/// pin, and returns the receiver of its result.
fn spawn_pinned_call(
    pinned: &PinnedSocket<'_, u8>,
    call: impl FnOnce(&NetBackend, i32, &Cancellation) -> CallResult + Send + 'static,
) -> mpsc::Receiver<CallResult> {
    let fd: i32 = pinned.fd();
    let wait: Arc<Cancellation> = Arc::clone(&pinned.cancellation);
    spawn_call(move |backend| call(backend, fd, &wait))
}

/// Closes the socket `fd` of `table`, which has the address `addr`, while `call` waits on it, and
/// asserts that the call fails with `EBADF` promptly, and that its pin, the last one, closes the
/// descriptor.
fn assert_close_cancels(
    backend: &NetBackend,
    table: &SocketTable<u8>,
    (pinned, call): (PinnedSocket<'_, u8>, mpsc::Receiver<CallResult>),
    addr: &SocketAddress,
) {
    thread::sleep(BLOCK_DELAY);
    assert!(call.try_recv().is_err(), "the call should wait until the socket is closed");
    table
        .close(backend, pinned.fd())
        .expect("close the pinned socket");
    let result: CallResult = call
        .recv_timeout(RETURN_TIMEOUT)
        .expect("the call should return promptly");
    let result: CallResult = pinned.complete(result);
    assert!(
        matches!(result, Err(NetError::Errno(ErrorCode::BadFile))),
        "the call should fail with EBADF, got {result:?}"
    );
    let fd: i32 = pinned.fd();
    drop(pinned);
    assert!(!names_socket(backend, fd, addr), "the last pin should close the descriptor");
}

//==================================================================================================
// Unit Tests
//==================================================================================================

/// Tests that a socket outside the table cannot be pinned or closed, and that closing a socket
/// that no call pinned closes its descriptor at once and forgets it.
#[test]
fn unknown_and_closed_sockets_fail_with_ebadf() {
    let backend: NetBackend = NetBackend::new().expect("networking should initialize");
    let table: SocketTable<u8> = SocketTable::default();
    let (fd, mut peer): (i32, TcpStream) = connected_socket(&backend);
    assert!(matches!(table.pin(&backend, fd), Err(ErrorCode::BadFile)), "unknown socket");
    assert!(matches!(table.close(&backend, fd), Err(NetError::Errno(ErrorCode::BadFile))));

    table.insert(fd, 7);
    assert_eq!(table.pin(&backend, fd).map(|socket| socket.info()), Ok(7));
    table.close(&backend, fd).expect("close the socket");
    assert_closed(&mut peer);
    assert!(matches!(table.pin(&backend, fd), Err(ErrorCode::BadFile)), "closed socket");
    assert!(matches!(table.close(&backend, fd), Err(NetError::Errno(ErrorCode::BadFile))));
}

/// Tests that the host does not reuse the descriptor of a closed socket while a call pinned it, so
/// that the call still reaches its own socket and then fails with `EBADF`, and that the last pin
/// closes the descriptor.
#[test]
fn pinned_descriptor_is_not_reused() {
    let backend: NetBackend = NetBackend::new().expect("networking should initialize");
    let table: SocketTable<u8> = SocketTable::default();
    let (fd, mut peer): (i32, TcpStream) = connected_socket(&backend);
    let local: SocketAddress = backend
        .getsockname(fd)
        .expect("the socket should have an address");
    table.insert(fd, 7);

    let call: PinnedSocket<'_, u8> = table.pin(&backend, fd).expect("pin the socket");
    table.close(&backend, fd).expect("close the pinned socket");
    assert!(table.pin(&backend, fd).is_err(), "a closed socket should not be pinned");

    // A Linux host hands out the lowest free descriptor, so it would reuse one closed too early.
    let others: Vec<i32> = (0..REUSE_ATTEMPTS)
        .map(|_| {
            backend
                .socket(AddressFamily::Inet, SocketType::Datagram, Protocol::Udp)
                .expect("create another socket")
        })
        .collect();
    assert!(!others.contains(&fd), "the host should not reuse a pinned descriptor");
    let reached: SocketAddress = backend
        .getsockname(call.fd())
        .expect("the call should reach a socket");
    assert_eq!(reached, local, "the call should reach its own socket");
    assert!(matches!(call.complete(Ok(())), Err(NetError::Errno(ErrorCode::BadFile))));

    drop(call);
    assert!(!names_socket(&backend, fd, &local), "the last pin should close the descriptor");
    assert_closed(&mut peer);
    for other in others {
        backend.close(other).expect("close another socket");
    }
}

/// Tests that releasing a pin of a closed socket leaves its descriptor open while another call
/// still pins the socket, and that the last pin closes the descriptor.
#[test]
fn last_of_several_pins_closes_the_descriptor() {
    let backend: NetBackend = NetBackend::new().expect("networking should initialize");
    let table: SocketTable<u8> = SocketTable::default();
    let (fd, mut peer): (i32, TcpStream) = connected_socket(&backend);
    let local: SocketAddress = backend
        .getsockname(fd)
        .expect("the socket should have an address");
    table.insert(fd, 7);
    let first: PinnedSocket<'_, u8> = table.pin(&backend, fd).expect("pin the socket");
    let second: PinnedSocket<'_, u8> = table.pin(&backend, fd).expect("pin the socket");
    table.close(&backend, fd).expect("close the pinned socket");

    assert!(matches!(first.complete(Ok(())), Err(NetError::Errno(ErrorCode::BadFile))));
    drop(first);
    assert!(names_socket(&backend, fd, &local), "the other pin should keep the descriptor open");
    assert!(matches!(second.complete(Ok(())), Err(NetError::Errno(ErrorCode::BadFile))));
    drop(second);
    assert!(!names_socket(&backend, fd, &local), "the last pin should close the descriptor");
    assert_closed(&mut peer);
}

/// Tests that an `accept()` that completes after its listening socket was closed fails with
/// `EBADF` and closes the connection that it accepted.
#[test]
fn accept_completed_after_close_closes_connection() {
    let backend: NetBackend = NetBackend::new().expect("networking should initialize");
    let table: SocketTable<u8> = SocketTable::default();
    // Any socket can stand in for the listening socket, since the call is not run.
    let listener: i32 = backend
        .socket(AddressFamily::Inet, SocketType::Datagram, Protocol::Udp)
        .expect("create a socket");
    table.insert(listener, 7);
    let call: PinnedSocket<'_, u8> = table.pin(&backend, listener).expect("pin the socket");

    let (accepted, mut peer): (i32, TcpStream) = connected_socket(&backend);
    let addr: SocketAddress = backend
        .getsockname(accepted)
        .expect("the connection should have an address");
    table
        .close(&backend, listener)
        .expect("close the pinned socket");
    let result: Result<(i32, SocketAddress), NetError> = call.complete_accept(Ok((accepted, addr)));
    assert!(matches!(result, Err(NetError::Errno(ErrorCode::BadFile))), "the call should fail");
    assert_closed(&mut peer);
}

/// Tests that closing a socket cancels the calls that wait on it on other threads, a `recv()` and
/// an `accept()`, which fail with `EBADF` promptly, and that their pins close the descriptors.
#[test]
fn close_cancels_blocked_calls() {
    let backend: NetBackend = NetBackend::new().expect("networking should initialize");
    let table: SocketTable<u8> = SocketTable::default();
    let (stream, mut peer): (i32, TcpStream) = connected_socket(&backend);
    let addr: SocketAddress = backend.getsockname(stream).expect("get the address");
    table.insert(stream, 7);
    let pinned: PinnedSocket<'_, u8> = table.pin(&backend, stream).expect("pin the socket");
    let call: mpsc::Receiver<CallResult> = spawn_pinned_call(&pinned, |backend, fd, wait| {
        let mut buffer: [u8; 1] = [0; 1];
        backend.recv(fd, &mut buffer, 1, 0, Some(wait)).map(|_| ())
    });
    assert_close_cancels(&backend, &table, (pinned, call), &addr);
    assert_closed(&mut peer);

    let (listener, addr): (i32, SocketAddress) = listening_socket(&backend, 1);
    table.insert(listener, 7);
    let pinned: PinnedSocket<'_, u8> = table.pin(&backend, listener).expect("pin the socket");
    let call: mpsc::Receiver<CallResult> =
        spawn_pinned_call(&pinned, |backend, fd, wait| backend.accept(fd, Some(wait)).map(|_| ()));
    assert_close_cancels(&backend, &table, (pinned, call), &addr);
}

/// Tests that cancelling the call of one pin ends that call alone: another call that waits on the
/// same socket goes on, and accepts the next connection.
#[test]
fn cancelling_a_call_leaves_the_others_waiting() {
    let backend: NetBackend = NetBackend::new().expect("networking should initialize");
    let table: SocketTable<u8> = SocketTable::default();
    let (listener, addr): (i32, SocketAddress) = listening_socket(&backend, 1);
    table.insert(listener, 7);
    let cancellation: Arc<Cancellation> = Arc::new(Cancellation::new());
    let cancelled: PinnedSocket<'_, u8> = table
        .pin_with(&backend, listener, Arc::clone(&cancellation))
        .expect("pin the socket");
    let other: PinnedSocket<'_, u8> = table.pin(&backend, listener).expect("pin the socket");
    let cancelled_call: mpsc::Receiver<CallResult> =
        spawn_pinned_call(&cancelled, |backend, fd, wait| {
            backend.accept(fd, Some(wait)).map(|_| ())
        });
    let other_call: mpsc::Receiver<CallResult> = spawn_pinned_call(&other, |backend, fd, wait| {
        let (accepted, _): (i32, SocketAddress) = backend.accept(fd, Some(wait))?;
        backend.close(accepted)
    });

    thread::sleep(BLOCK_DELAY);
    assert!(cancellation.cancel_before_commit(), "the call should not have accepted anything");
    let result: CallResult = cancelled_call
        .recv_timeout(RETURN_TIMEOUT)
        .expect("the cancelled call should return promptly");
    assert!(
        matches!(result, Err(NetError::Errno(ErrorCode::OperationCanceled))),
        "the cancelled call should fail with ECANCELED, got {result:?}"
    );
    assert!(other_call.try_recv().is_err(), "the other call should go on waiting");

    let _client: TcpStream = TcpStream::connect(("127.0.0.1", port(&addr))).expect("connect");
    let result: CallResult = other_call
        .recv_timeout(RETURN_TIMEOUT)
        .expect("the other call should accept the connection");
    assert!(result.is_ok(), "the other call should accept the connection, got {result:?}");
    drop(cancelled);
    drop(other);
    table.close(&backend, listener).expect("close the socket");
}

/// Tests that the calls pinned before the close of their socket, but that reach the host only
/// afterwards, do not wait: an `accept()`, and a `connect()` to a listener that does not answer,
/// fail with `EBADF` promptly.
#[test]
fn calls_that_start_after_close_do_not_wait() {
    let backend: NetBackend = NetBackend::new().expect("networking should initialize");
    let table: SocketTable<u8> = SocketTable::default();
    let (listener, _): (i32, SocketAddress) = listening_socket(&backend, 1);
    let (full, addr, queued): (i32, SocketAddress, Vec<i32>) = full_listener(&backend);
    let client: i32 = backend
        .socket(AddressFamily::Inet, SocketType::Stream, Protocol::Tcp)
        .expect("create a socket");
    table.insert(listener, 7);
    table.insert(client, 7);
    let accept: PinnedSocket<'_, u8> = table.pin(&backend, listener).expect("pin the socket");
    let connect: PinnedSocket<'_, u8> = table.pin(&backend, client).expect("pin the socket");
    table.close(&backend, listener).expect("close the socket");
    table.close(&backend, client).expect("close the socket");

    let accepted: mpsc::Receiver<CallResult> =
        spawn_pinned_call(&accept, |backend, fd, wait| backend.accept(fd, Some(wait)).map(|_| ()));
    let connected: mpsc::Receiver<CallResult> =
        spawn_pinned_call(&connect, move |backend, fd, wait| {
            backend.connect(fd, &addr, Some(wait))
        });
    for (pinned, call) in [(accept, accepted), (connect, connected)] {
        let result: CallResult = call
            .recv_timeout(RETURN_TIMEOUT)
            .expect("the call should return promptly");
        let result: CallResult = pinned.complete(result);
        assert!(matches!(result, Err(NetError::Errno(ErrorCode::BadFile))), "{result:?}");
    }

    for fd in queued.into_iter().chain([full]) {
        backend.close(fd).expect("close the socket");
    }
}

/// Tests that closing a socket cancels a `connect()` that waits on another thread for a listener
/// that never answers, as a Linux listener with a full backlog does, which fails with `EBADF`
/// promptly, and that its pin closes the descriptor.
#[cfg(target_os = "linux")]
#[test]
fn close_cancels_blocked_connect() {
    let backend: NetBackend = NetBackend::new().expect("networking should initialize");
    let table: SocketTable<u8> = SocketTable::default();
    let (full, addr, queued): (i32, SocketAddress, Vec<i32>) = full_listener(&backend);
    let client: i32 = backend
        .socket(AddressFamily::Inet, SocketType::Stream, Protocol::Tcp)
        .expect("create a socket");
    backend
        .bind(client, &crate::test::loopback(0))
        .expect("bind the socket");
    let client_addr: SocketAddress = backend.getsockname(client).expect("get the address");
    table.insert(client, 7);
    let pinned: PinnedSocket<'_, u8> = table.pin(&backend, client).expect("pin the socket");
    let call: mpsc::Receiver<CallResult> =
        spawn_pinned_call(&pinned, move |backend, fd, wait| backend.connect(fd, &addr, Some(wait)));
    assert_close_cancels(&backend, &table, (pinned, call), &client_addr);

    for fd in queued.into_iter().chain([full]) {
        backend.close(fd).expect("close the socket");
    }
}

/// Creates a Unix socket of the type `typ`, bound to the address of `tag`, and returns it with its
/// address.
#[cfg(target_os = "linux")]
fn unix_socket(backend: &NetBackend, typ: SocketType, tag: u8) -> (i32, SocketAddress) {
    let addr: SocketAddress = crate::test::unix_address(tag);
    let fd: i32 = backend
        .socket(AddressFamily::Unix, typ, Protocol::Ip)
        .expect("create a socket");
    backend.bind(fd, &addr).expect("bind the socket");
    (fd, addr)
}

/// Tests that closing a Unix socket cancels the calls that wait on another thread for its peer,
/// for which the host reports no event: a `connect()` to a listener whose backlog is full, and a
/// datagram `sendto()` to a peer whose queue is full. They fail with `EBADF` promptly, and their
/// pins close the descriptors.
#[cfg(target_os = "linux")]
#[test]
fn close_cancels_unix_calls_that_wait_for_their_peer() {
    let backend: NetBackend = NetBackend::new().expect("networking should initialize");
    let table: SocketTable<u8> = SocketTable::default();
    let (listener, listener_addr, queued): (i32, SocketAddress, i32) =
        crate::test::full_unix_listener(&backend, 10);
    let (client, client_addr): (i32, SocketAddress) = unix_socket(&backend, SocketType::Stream, 11);
    table.insert(client, 7);
    let pinned: PinnedSocket<'_, u8> = table.pin(&backend, client).expect("pin the socket");
    let call: mpsc::Receiver<CallResult> = spawn_pinned_call(&pinned, move |backend, fd, wait| {
        backend.connect(fd, &listener_addr, Some(wait))
    });
    assert_close_cancels(&backend, &table, (pinned, call), &client_addr);

    let (receiver, receiver_addr): (i32, SocketAddress) =
        unix_socket(&backend, SocketType::Datagram, 12);
    let (sender, sender_addr): (i32, SocketAddress) =
        unix_socket(&backend, SocketType::Datagram, 13);
    let full: NetError = loop {
        if let Err(error) = backend.sendto(sender, &[0], 1, 0, &receiver_addr, None) {
            break error;
        }
    };
    assert!(full.is_would_block(), "the queue of the receiver should fill up, got {full:?}");
    table.insert(sender, 7);
    let pinned: PinnedSocket<'_, u8> = table.pin(&backend, sender).expect("pin the socket");
    let call: mpsc::Receiver<CallResult> = spawn_pinned_call(&pinned, move |backend, fd, wait| {
        backend
            .sendto(fd, &[0], 1, 0, &receiver_addr, Some(wait))
            .map(|_| ())
    });
    assert_close_cancels(&backend, &table, (pinned, call), &sender_addr);

    for fd in [listener, queued, receiver] {
        backend.close(fd).expect("close the socket");
    }
}

/// Tests that an update changes the information of an open socket for the calls that pin it
/// afterwards, but not for an earlier one, and that a closed socket cannot be updated.
#[test]
fn update_changes_the_information_of_open_sockets() {
    let backend: NetBackend = NetBackend::new().expect("networking should initialize");
    let table: SocketTable<u8> = SocketTable::default();
    let fd: i32 = backend
        .socket(AddressFamily::Inet, SocketType::Datagram, Protocol::Udp)
        .expect("create a socket");
    table.insert(fd, 7);

    let earlier: PinnedSocket<'_, u8> = table.pin(&backend, fd).expect("pin the socket");
    let updated: Result<u8, ErrorCode> = table.update(fd, |info| {
        *info += 1;
        *info
    });
    assert_eq!(updated, Ok(8), "the update should see the information of the socket");
    assert_eq!(earlier.info(), 7, "an earlier pin should keep the information that it got");
    let later: Option<u8> = table.pin(&backend, fd).map(|pinned| pinned.info()).ok();
    assert_eq!(later, Some(8), "a later pin should get the updated information");

    table.close(&backend, fd).expect("close the socket");
    assert_eq!(table.update(fd, |info| *info), Err(ErrorCode::BadFile), "the socket is closed");
    drop(earlier);
}
