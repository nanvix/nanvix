// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use crate::{
    error::NetError,
    test::{
        connected_socket,
        listening_socket,
        loopback,
        silent_listener,
        spawn_call,
        BLOCK_DELAY,
        RETURN_TIMEOUT,
        WAIT,
    },
};
use ::std::{
    io::{
        Read,
        Write,
    },
    net::{
        TcpListener,
        TcpStream,
    },
    sync::{
        mpsc,
        Arc,
    },
    thread,
};
use ::sysapi::{
    netinet_in::{
        in6_addr,
        message_flags::{
            MSG_OOB,
            MSG_PEEK,
            MSG_WAITALL,
        },
    },
    sys_socket::{
        sa_family_t,
        socket_address_family::AF_INET6,
    },
};
use ::syscall::sys::socket::SocketOptionValue;

/// Result of a call that a test runs on another thread.
type CallResult = Result<(), NetError>;

/// Tests non-blocking socket readiness before and after data arrives.
#[cfg(unix)]
#[test]
fn poll_socket_tracks_read_and_write_readiness() {
    let backend: NetBackend = NetBackend::new().expect("platform initialization should succeed");
    let (left, right): (i32, i32) = backend
        .socketpair(AddressFamily::Unix, SocketType::Stream, Protocol::Ip)
        .expect("socketpair should succeed");

    assert_eq!(
        backend
            .poll_socket(left, POLLIN, None)
            .expect("poll read interest"),
        0,
        "an empty stream socket should not be readable"
    );
    assert_eq!(
        backend
            .poll_socket(left, POLLOUT, None)
            .expect("poll write interest"),
        POLLOUT,
        "a connected stream socket should be writable"
    );

    assert_eq!(backend.send(right, &[1], 1, 0, None).expect("send a byte"), 1);
    assert_eq!(
        backend
            .poll_socket(left, POLLIN, None)
            .expect("poll readable socket"),
        POLLIN,
        "queued data should make the socket readable"
    );

    backend.close(left).expect("close left socket");
    backend.close(right).expect("close right socket");
}

/// Tests that a stream hangup suppresses write readiness as required by POSIX.
#[cfg(unix)]
#[test]
fn poll_socket_hangup_is_not_writable() {
    let backend: NetBackend = NetBackend::new().expect("platform initialization should succeed");
    let (left, right): (i32, i32) = backend
        .socketpair(AddressFamily::Unix, SocketType::Stream, Protocol::Ip)
        .expect("socketpair should succeed");
    backend.close(right).expect("close peer socket");

    let revents: c_short = backend
        .poll_socket(left, POLLIN | POLLOUT, None)
        .expect("poll hung-up socket");
    assert_ne!(revents & POLLHUP, 0, "peer closure should report hangup");
    assert_eq!(revents & POLLOUT, 0, "hangup and write readiness are mutually exclusive");

    backend.close(left).expect("close local socket");
}

/// Tests that `connect()` rejects an address that names no socket before it reaches the host.
#[test]
fn connect_unspecified_address_rejected() {
    let backend: NetBackend = NetBackend::new().expect("platform initialization should succeed");
    let result: Result<(), NetError> = backend.connect(0, &SocketAddress::UNSPECIFIED, None);
    match result {
        Err(NetError::Errno(code)) => {
            assert_eq!(code, ErrorCode::AddressFamilyNotSupported, "error should be EAFNOSUPPORT");
        },
        other => panic!("expected Errno(AddressFamilyNotSupported), got {other:?}"),
    }
}

/// Tests that `socketpair()` returns `OperationNotSupported` on Windows.
#[cfg(windows)]
#[test]
fn socketpair_unsupported_on_windows() {
    let backend: NetBackend = NetBackend::new().expect("platform initialization should succeed");
    let result: Result<(i32, i32), NetError> =
        backend.socketpair(AddressFamily::Unix, SocketType::Stream, Protocol::Ip);
    assert!(result.is_err(), "socketpair should fail on Windows");
    match result {
        Err(NetError::Errno(code)) => {
            assert_eq!(
                code,
                ErrorCode::OperationNotSupported,
                "error should be OperationNotSupported"
            );
        },
        other => panic!("expected Errno(OperationNotSupported), got {other:?}"),
    }
}

/// Tests creating and closing a TCP socket.
#[test]
fn tcp_socket_lifecycle() {
    let backend: NetBackend = NetBackend::new().expect("platform initialization should succeed");
    let sockfd: i32 = backend
        .socket(AddressFamily::Inet, SocketType::Stream, Protocol::Tcp)
        .expect("creating a TCP socket should succeed");
    backend
        .close(sockfd)
        .expect("closing the socket should succeed");
}

/// Tests creating and closing a UDP socket.
#[test]
fn udp_socket_lifecycle() {
    let backend: NetBackend = NetBackend::new().expect("platform initialization should succeed");
    let sockfd: i32 = backend
        .socket(AddressFamily::Inet, SocketType::Datagram, Protocol::Udp)
        .expect("creating a UDP socket should succeed");
    backend
        .close(sockfd)
        .expect("closing the socket should succeed");
}

/// Tests that closing an invalid file descriptor returns an error.
#[test]
fn close_invalid_fd() {
    let backend: NetBackend = NetBackend::new().expect("platform initialization should succeed");
    let result: Result<(), NetError> = backend.close(-1);
    assert!(result.is_err(), "closing an invalid fd should fail");
}

/// Tests that a `recvfrom` that does not wait reports would-block on an empty socket, which is
/// non-blocking from its creation.
#[test]
fn nonblocking_recvfrom_would_block() {
    let backend: NetBackend = NetBackend::new().expect("platform initialization should succeed");
    let sockfd: i32 = backend
        .socket(AddressFamily::Inet, SocketType::Datagram, Protocol::Udp)
        .expect("creating a UDP socket should succeed");
    let addr: SocketAddress = loopback(0);
    backend
        .bind(sockfd, &addr)
        .expect("binding UDP socket should succeed");

    let mut buf: [u8; 16] = [0; 16];
    let buf_len: usize = buf.len();
    let result: Result<(isize, SocketAddress), NetError> =
        backend.recvfrom(sockfd, &mut buf, buf_len, 0, None);
    match result {
        Err(ref e) => assert!(e.is_would_block(), "expected would-block, got {e:?}"),
        Ok(_) => panic!("recvfrom on an empty non-blocking socket should not succeed"),
    }

    backend
        .close(sockfd)
        .expect("closing the socket should succeed");
}

/// Tests that `socket()` rejects `AddressFamily::Unspec`.
#[test]
fn socket_unspec_domain_rejected() {
    let backend: NetBackend = NetBackend::new().expect("platform initialization should succeed");
    let result: Result<i32, NetError> =
        backend.socket(AddressFamily::Unspec, SocketType::Stream, Protocol::Tcp);
    assert!(result.is_err(), "Unspec domain should be rejected");
}

/// Tests bind + getsockname roundtrip on a loopback address.
#[test]
fn bind_and_getsockname() {
    let backend: NetBackend = NetBackend::new().expect("platform initialization should succeed");
    let sockfd: i32 = backend
        .socket(AddressFamily::Inet, SocketType::Stream, Protocol::Tcp)
        .expect("creating socket should succeed");

    // Build sockaddr_in for 127.0.0.1:0 (port 0 = OS-assigned).
    let addr: SocketAddress = loopback(0);

    backend
        .bind(sockfd, &addr)
        .expect("bind to loopback should succeed");

    let local: SocketAddress = backend
        .getsockname(sockfd)
        .expect("getsockname should succeed");

    // Verify the address family matches.
    assert_eq!(local.family(), 2, "returned family should be AF_INET");
    // Verify the IP is 127.0.0.1 (bytes 2..6 of the address data, after the port).
    assert_eq!(&local.data()[2..6], &[127, 0, 0, 1], "IP should be 127.0.0.1");

    backend
        .close(sockfd)
        .expect("closing socket should succeed");
}

/// Tests a full TCP listen + connect + accept + send/recv cycle.
#[test]
fn tcp_listen_connect_accept_send_recv() {
    let backend: NetBackend = NetBackend::new().expect("platform initialization should succeed");

    // Create server socket.
    let server_fd: i32 = backend
        .socket(AddressFamily::Inet, SocketType::Stream, Protocol::Tcp)
        .expect("creating server socket should succeed");

    // Bind to loopback port 0.
    let bind_addr: SocketAddress = loopback(0);
    backend
        .bind(server_fd, &bind_addr)
        .expect("server bind should succeed");
    backend.listen(server_fd, 1).expect("listen should succeed");

    // Retrieve the OS-assigned port.
    let server_addr: SocketAddress = backend
        .getsockname(server_fd)
        .expect("getsockname should succeed");

    // Create client socket and connect.
    let client_fd: i32 = backend
        .socket(AddressFamily::Inet, SocketType::Stream, Protocol::Tcp)
        .expect("creating client socket should succeed");

    backend
        .connect(client_fd, &server_addr, Some(&WAIT))
        .expect("connect should succeed");

    // Accept on server side.
    let (accepted_fd, _peer_addr) = backend
        .accept(server_fd, Some(&WAIT))
        .expect("accept should succeed");

    // Send data from client.
    let msg: &[u8] = b"hello";
    let sent: isize = backend
        .send(client_fd, msg, msg.len(), 0, Some(&WAIT))
        .expect("send should succeed");
    assert_eq!(sent as usize, msg.len(), "should send all bytes");

    // Receive data on accepted socket.
    let mut buf: [u8; 16] = [0u8; 16];
    let buf_len: usize = buf.len();
    let received: isize = backend
        .recv(accepted_fd, &mut buf, buf_len, 0, Some(&WAIT))
        .expect("recv should succeed");
    assert_eq!(&buf[..received as usize], msg, "received data should match sent data");

    // Cleanup.
    backend
        .close(accepted_fd)
        .expect("closing accepted fd should succeed");
    backend
        .close(client_fd)
        .expect("closing client fd should succeed");
    backend
        .close(server_fd)
        .expect("closing server fd should succeed");
}

/// Tests that `getpeername()` returns a valid address after a TCP connection.
#[test]
fn getpeername_after_connect() {
    let backend: NetBackend = NetBackend::new().expect("platform initialization should succeed");

    // Server: socket + bind + listen.
    let server_fd: i32 = backend
        .socket(AddressFamily::Inet, SocketType::Stream, Protocol::Tcp)
        .expect("creating server socket should succeed");
    let bind_addr: SocketAddress = loopback(0);
    backend
        .bind(server_fd, &bind_addr)
        .expect("bind should succeed");
    backend.listen(server_fd, 1).expect("listen should succeed");

    let server_addr: SocketAddress = backend
        .getsockname(server_fd)
        .expect("getsockname should succeed");

    // Client: socket + connect.
    let client_fd: i32 = backend
        .socket(AddressFamily::Inet, SocketType::Stream, Protocol::Tcp)
        .expect("creating client socket should succeed");
    backend
        .connect(client_fd, &server_addr, Some(&WAIT))
        .expect("connect should succeed");

    // Accept then query peer.
    let (accepted_fd, _) = backend
        .accept(server_fd, Some(&WAIT))
        .expect("accept should succeed");

    let peer: SocketAddress = backend
        .getpeername(client_fd)
        .expect("getpeername should succeed");
    assert_eq!(peer.family(), 2, "peer family should be AF_INET");
    assert_eq!(&peer.data()[2..6], &[127, 0, 0, 1], "peer IP should be 127.0.0.1");

    backend
        .close(accepted_fd)
        .expect("closing accepted fd should succeed");
    backend
        .close(client_fd)
        .expect("closing client fd should succeed");
    backend
        .close(server_fd)
        .expect("closing server fd should succeed");
}

/// Tests that `shutdown(Write)` on the sender causes `recv()` to return 0 on the reader.
#[test]
fn shutdown_write_then_recv_eof() {
    let backend: NetBackend = NetBackend::new().expect("platform initialization should succeed");

    // Set up connected pair via listen/connect/accept.
    let server_fd: i32 = backend
        .socket(AddressFamily::Inet, SocketType::Stream, Protocol::Tcp)
        .expect("creating server socket should succeed");
    let bind_addr: SocketAddress = loopback(0);
    backend
        .bind(server_fd, &bind_addr)
        .expect("bind should succeed");
    backend.listen(server_fd, 1).expect("listen should succeed");

    let server_addr: SocketAddress = backend
        .getsockname(server_fd)
        .expect("getsockname should succeed");
    let client_fd: i32 = backend
        .socket(AddressFamily::Inet, SocketType::Stream, Protocol::Tcp)
        .expect("creating client socket should succeed");
    backend
        .connect(client_fd, &server_addr, Some(&WAIT))
        .expect("connect should succeed");
    let (accepted_fd, _) = backend
        .accept(server_fd, Some(&WAIT))
        .expect("accept should succeed");

    // Shutdown write on the client side.
    backend
        .shutdown(client_fd, Shutdown::Write)
        .expect("shutdown(Write) should succeed");

    // Recv on the accepted socket should return 0 (EOF).
    let mut buf: [u8; 16] = [0u8; 16];
    let buf_len: usize = buf.len();
    let received: isize = backend
        .recv(accepted_fd, &mut buf, buf_len, 0, Some(&WAIT))
        .expect("recv should succeed");
    assert_eq!(received, 0, "recv after shutdown(Write) should return 0 (EOF)");

    backend
        .close(accepted_fd)
        .expect("closing accepted fd should succeed");
    backend
        .close(client_fd)
        .expect("closing client fd should succeed");
    backend
        .close(server_fd)
        .expect("closing server fd should succeed");
}

/// Returns whether `result` is the failure of a cancelled call.
fn is_cancelled(result: &CallResult) -> bool {
    matches!(result, Err(NetError::Errno(ErrorCode::OperationCanceled)))
}

/// Creates a TCP socket.
fn tcp_socket(backend: &NetBackend) -> i32 {
    backend
        .socket(AddressFamily::Inet, SocketType::Stream, Protocol::Tcp)
        .expect("create a socket")
}

/// Tests that the calls that do not wait return at once on sockets that are not ready, since the
/// host sockets are non-blocking: `accept()` and `recv()` with a would-block error, and `connect()`
/// with an in-progress error, after which a `connect()` that waits fails at once with `EALREADY`.
#[test]
fn calls_that_do_not_wait_return_at_once() {
    let backend: NetBackend = NetBackend::new().expect("networking should initialize");
    let (listener, _): (i32, SocketAddress) = listening_socket(&backend, 1);
    let accepted: Result<(i32, SocketAddress), NetError> = backend.accept(listener, None);
    assert!(matches!(&accepted, Err(error) if error.is_would_block()), "accept(): {accepted:?}");
    let (stream, _peer): (i32, TcpStream) = connected_socket(&backend);
    let mut buffer: [u8; 1] = [0; 1];
    let received: Result<isize, NetError> = backend.recv(stream, &mut buffer, 1, 0, None);
    assert!(matches!(&received, Err(error) if error.is_would_block()), "recv(): {received:?}");
    let (silent, addr, queued): (i32, SocketAddress, Vec<i32>) = silent_listener(&backend);
    let client: i32 = tcp_socket(&backend);
    let connected: CallResult = backend.connect(client, &addr, None);
    assert!(matches!(&connected, Err(error) if error.is_in_progress()), "connect(): {connected:?}");
    let again: CallResult = spawn_call(move |backend| backend.connect(client, &addr, Some(&WAIT)))
        .recv_timeout(RETURN_TIMEOUT)
        .expect("connect() should return at once");
    let already: bool =
        matches!(again, Err(NetError::Errno(ErrorCode::OperationAlreadyInProgress)));
    assert!(already, "connect() should fail with EALREADY, got {again:?}");

    for fd in [listener, stream, silent, client].into_iter().chain(queued) {
        backend.close(fd).expect("close the socket");
    }
}

/// Tests that a `connect()` whose timeout expires fails with an in-progress error, as on Linux,
/// while the connection goes on in the background, so that another `connect()` fails with
/// `EALREADY`.
#[test]
fn connect_timed_out_goes_on_in_the_background() {
    let backend: NetBackend = NetBackend::new().expect("networking should initialize");
    let (silent, addr, queued): (i32, SocketAddress, Vec<i32>) = silent_listener(&backend);
    let client: i32 = tcp_socket(&backend);
    let cancellation: Cancellation = Cancellation::new();
    cancellation.set_timeout(Some(BLOCK_DELAY));
    let connected: CallResult = backend.connect(client, &addr, Some(&cancellation));
    let in_progress: bool =
        matches!(connected, Err(NetError::Errno(ErrorCode::OperationInProgress)));
    assert!(in_progress, "connect() should time out with EINPROGRESS, got {connected:?}");
    let again: CallResult = backend.connect(client, &addr, None);
    let already: bool =
        matches!(again, Err(NetError::Errno(ErrorCode::OperationAlreadyInProgress)));
    assert!(already, "connect() should fail with EALREADY, got {again:?}");

    for fd in [silent, client].into_iter().chain(queued) {
        backend.close(fd).expect("close the socket");
    }
}

/// Tests that a connection that completed in the background succeeds only if its socket has a
/// peer: a socket whose connection error another call consumed is not connected, so its
/// connection fails with `ECONNABORTED`, as on Linux.
#[test]
fn connection_without_error_needs_a_peer() {
    let backend: NetBackend = NetBackend::new().expect("networking should initialize");
    let (stream, _peer): (i32, TcpStream) = connected_socket(&backend);
    let connected: CallResult = backend.connection_result(stream);
    assert!(connected.is_ok(), "a connected socket should succeed, got {connected:?}");
    let client: i32 = tcp_socket(&backend);
    let aborted: CallResult = backend.connection_result(client);
    let failed: bool = matches!(aborted, Err(NetError::Errno(ErrorCode::ConnectionAborted)));
    assert!(failed, "a socket without a peer should fail with ECONNABORTED, got {aborted:?}");

    for fd in [stream, client] {
        backend.close(fd).expect("close the socket");
    }
}

/// Tests that cancelling ends the waits of the calls that block on other threads, which fail with
/// `ECANCELED` promptly, and that a call that starts afterwards fails at once.
#[test]
fn cancel_ends_blocked_calls() {
    let backend: NetBackend = NetBackend::new().expect("networking should initialize");
    let cancellation: Arc<Cancellation> = Arc::new(Cancellation::new());
    let (listener, _): (i32, SocketAddress) = listening_socket(&backend, 1);
    let (stream, _peer): (i32, TcpStream) = connected_socket(&backend);
    let (silent, addr, queued): (i32, SocketAddress, Vec<i32>) = silent_listener(&backend);
    let client: i32 = tcp_socket(&backend);

    let mut calls: Vec<mpsc::Receiver<CallResult>> = Vec::new();
    let wait: Arc<Cancellation> = Arc::clone(&cancellation);
    calls.push(spawn_call(move |backend| backend.accept(listener, Some(&wait)).map(|_| ())));
    let wait: Arc<Cancellation> = Arc::clone(&cancellation);
    calls.push(spawn_call(move |backend| {
        let mut buffer: [u8; 1] = [0; 1];
        backend
            .recv(stream, &mut buffer, 1, 0, Some(&wait))
            .map(|_| ())
    }));
    let wait: Arc<Cancellation> = Arc::clone(&cancellation);
    calls.push(spawn_call(move |backend| backend.connect(client, &addr, Some(&wait))));
    thread::sleep(BLOCK_DELAY);
    cancellation.cancel().expect("cancel the calls");
    for call in calls {
        let result: CallResult = call
            .recv_timeout(RETURN_TIMEOUT)
            .expect("the call should return promptly");
        assert!(is_cancelled(&result), "the call should be cancelled, got {result:?}");
    }

    // The cancellation is for good, so a call that starts afterwards does not wait, and one that
    // would not wait anyway, such as a receive of urgent data, does not even run.
    let wait: Arc<Cancellation> = Arc::clone(&cancellation);
    let connected: CallResult =
        spawn_call(move |backend| backend.connect(client, &addr, Some(&wait)))
            .recv_timeout(RETURN_TIMEOUT)
            .expect("connect() should return promptly");
    assert!(is_cancelled(&connected), "connect() should be cancelled, got {connected:?}");
    let urgent: CallResult = backend
        .recv(stream, &mut [0; 1], 1, MSG_OOB, Some(&cancellation))
        .map(|_| ());
    assert!(is_cancelled(&urgent), "recv() with MSG_OOB should be cancelled, got {urgent:?}");

    for fd in [listener, stream, silent, client].into_iter().chain(queued) {
        backend.close(fd).expect("close the socket");
    }
}

/// Tests that a `recv()` with `MSG_WAITALL` waits until the buffer is full, as a blocking one does,
/// and that one with `MSG_PEEK` too fails with `EOPNOTSUPP`, as on Windows.
#[test]
fn recv_with_waitall_fills_the_buffer() {
    let backend: NetBackend = NetBackend::new().expect("networking should initialize");
    let (stream, mut peer): (i32, TcpStream) = connected_socket(&backend);
    peer.write_all(b"ab").expect("write to the socket");
    let peeked: Result<isize, NetError> =
        backend.recv(stream, &mut [0; 4], 4, MSG_PEEK | MSG_WAITALL, Some(&WAIT));
    assert!(matches!(peeked, Err(NetError::Errno(ErrorCode::OperationNotSupportedOnSocket))));

    let received: mpsc::Receiver<Result<(isize, [u8; 4]), NetError>> = spawn_call(move |backend| {
        let mut buffer: [u8; 4] = [0; 4];
        backend
            .recv(stream, &mut buffer, 4, MSG_WAITALL, Some(&WAIT))
            .map(|count| (count, buffer))
    });
    thread::sleep(BLOCK_DELAY);
    peer.write_all(b"cd").expect("write to the socket");
    let result: Result<(isize, [u8; 4]), NetError> = received
        .recv_timeout(RETURN_TIMEOUT)
        .expect("recv() should return promptly");
    assert_eq!(result.expect("recv() should succeed"), (4, *b"abcd"));

    backend.close(stream).expect("close the socket");
}

/// Tests that a `recv()` with `MSG_WAITALL` stops at the urgent mark once it received data, as on
/// Linux, whether the urgent byte is queued already or arrives while it waits, and that the next
/// `recv()` goes on past the mark. Receives cross the mark on Windows.
#[cfg(target_os = "linux")]
#[test]
fn recv_with_waitall_stops_at_the_urgent_mark() {
    use ::std::os::fd::AsRawFd;

    /// Sends an urgent byte to the socket of `peer`.
    fn send_urgent(peer: &TcpStream) {
        // SAFETY: the buffer holds the byte sent.
        let sent: isize =
            unsafe { libc::send(peer.as_raw_fd(), b"!".as_ptr().cast(), 1, libc::MSG_OOB) };
        assert_eq!(sent, 1, "the urgent byte should be sent");
    }

    let backend: NetBackend = NetBackend::new().expect("networking should initialize");
    let (stream, mut peer): (i32, TcpStream) = connected_socket(&backend);
    peer.write_all(b"ab").expect("write to the socket");
    send_urgent(&peer);
    peer.write_all(b"cd").expect("write to the socket");
    backend
        .poll_socket(stream, POLLPRI, Some(&WAIT))
        .expect("wait for the urgent byte");
    let mut buffer: [u8; 4] = [0; 4];
    let count: isize = backend
        .recv(stream, &mut buffer, 4, MSG_WAITALL, Some(&WAIT))
        .expect("recv() should succeed");
    assert_eq!(&buffer[..count as usize], b"ab", "recv() should stop at the urgent mark");
    let count: isize = backend
        .recv(stream, &mut buffer, 2, MSG_WAITALL, Some(&WAIT))
        .expect("recv() should succeed");
    assert_eq!(&buffer[..count as usize], b"cd", "recv() should go on past the urgent mark");

    peer.write_all(b"ef").expect("write to the socket");
    let call: mpsc::Receiver<Result<(isize, [u8; 4]), NetError>> = spawn_call(move |backend| {
        let mut buffer: [u8; 4] = [0; 4];
        backend
            .recv(stream, &mut buffer, 4, MSG_WAITALL, Some(&WAIT))
            .map(|count| (count, buffer))
    });
    thread::sleep(BLOCK_DELAY);
    send_urgent(&peer);
    let result: Result<(isize, [u8; 4]), NetError> = call
        .recv_timeout(RETURN_TIMEOUT)
        .expect("recv() should return at the urgent mark");
    assert_eq!(result.expect("recv() should succeed"), (2, *b"ef\0\0"));

    backend.close(stream).expect("close the socket");
}

/// Tests that a `recv()` with `MSG_WAITALL` and `MSG_DONTWAIT` that stopped at the urgent mark
/// tells the guest to receive no more, that one that continues another one stops there before
/// receiving, as one that waits does, and that the next one goes on past the mark. Receives cross
/// the mark on Windows.
#[cfg(target_os = "linux")]
#[test]
fn recv_parts_with_waitall_stop_at_the_urgent_mark() {
    use ::std::os::fd::AsRawFd;
    use ::sysapi::netinet_in::message_flags::MSG_DONTWAIT;

    let backend: NetBackend = NetBackend::new().expect("networking should initialize");
    let (stream, mut peer): (i32, TcpStream) = connected_socket(&backend);
    peer.write_all(b"ab").expect("write to the socket");
    // SAFETY: the buffer holds the byte sent.
    let sent: isize =
        unsafe { libc::send(peer.as_raw_fd(), b"!".as_ptr().cast(), 1, libc::MSG_OOB) };
    assert_eq!(sent, 1, "the urgent byte should be sent");
    backend
        .poll_socket(stream, POLLPRI, Some(&WAIT))
        .expect("wait for the urgent byte");
    let flags: i32 = MSG_WAITALL | MSG_DONTWAIT;
    let mut buffer: [u8; 4] = [0; 4];
    let received: Result<(isize, bool), NetError> =
        backend.recv_part(stream, &mut buffer, 4, flags, false, None);
    assert_eq!(received.ok(), Some((2, false)), "recv() should stop at the urgent mark");
    let received: Result<(isize, bool), NetError> =
        backend.recv_part(stream, &mut buffer[2..], 2, flags, true, None);
    assert_eq!(received.ok(), Some((0, false)), "a continuation should stop at the urgent mark");

    peer.write_all(b"cd").expect("write to the socket");
    backend
        .poll_socket(stream, POLLIN, Some(&WAIT))
        .expect("wait for the data");
    let received: Result<(isize, bool), NetError> =
        backend.recv_part(stream, &mut buffer, 2, flags, false, None);
    assert_eq!(received.ok(), Some((2, true)), "recv() should go on past the urgent mark");
    assert_eq!(&buffer[..2], b"cd");

    backend.close(stream).expect("close the socket");
}

/// Tests that a `recv()` with `MSG_WAITALL` on a Unix stream socket stops after data that came with
/// ancillary data, as on Linux, whether more data is queued after it or not, and that the next
/// `recv()` goes on. Only Linux stream sockets carry ancillary data.
#[cfg(target_os = "linux")]
#[test]
fn recv_with_waitall_stops_after_ancillary_data() {
    /// Sends `data` on the socket `fd`, with the descriptor of the socket attached.
    fn send_with_descriptor(fd: i32, data: &[u8]) {
        let mut iov: libc::iovec = libc::iovec {
            iov_base: data.as_ptr().cast_mut().cast(),
            iov_len: data.len(),
        };
        // SAFETY: the size of a control message takes no pointer.
        let space: usize = unsafe { libc::CMSG_SPACE(size_of::<libc::c_int>() as u32) } as usize;
        let mut control: Vec<u8> = vec![0; space];
        // SAFETY: a message header of zeros is valid.
        let mut msg: libc::msghdr = unsafe { ::core::mem::zeroed() };
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = control.as_mut_ptr().cast();
        msg.msg_controllen = space as _;
        // SAFETY: the control buffer has room for one control message with one descriptor.
        let sent: isize = unsafe {
            let header: *mut libc::cmsghdr = libc::CMSG_FIRSTHDR(&msg);
            (*header).cmsg_level = libc::SOL_SOCKET;
            (*header).cmsg_type = libc::SCM_RIGHTS;
            (*header).cmsg_len = libc::CMSG_LEN(size_of::<libc::c_int>() as u32) as _;
            libc::CMSG_DATA(header)
                .cast::<libc::c_int>()
                .write_unaligned(fd);
            libc::sendmsg(fd, &msg, 0)
        };
        assert_eq!(sent, data.len() as isize, "the data should be sent");
    }

    let backend: NetBackend = NetBackend::new().expect("networking should initialize");
    let (left, right): (i32, i32) = backend
        .socketpair(AddressFamily::Unix, SocketType::Stream, Protocol::Ip)
        .expect("create a socket pair");
    send_with_descriptor(right, b"ab");
    let sent: isize = backend
        .send(right, b"cd", 2, 0, Some(&WAIT))
        .expect("send() should succeed");
    assert_eq!(sent, 2, "send() should send everything");
    let mut buffer: [u8; 4] = [0; 4];
    let count: isize = backend
        .recv(left, &mut buffer, 4, MSG_WAITALL, Some(&WAIT))
        .expect("recv() should succeed");
    assert_eq!(&buffer[..count as usize], b"ab", "recv() should stop after ancillary data");
    let count: isize = backend
        .recv(left, &mut buffer, 2, MSG_WAITALL, Some(&WAIT))
        .expect("recv() should succeed");
    assert_eq!(&buffer[..count as usize], b"cd", "recv() should go on after ancillary data");

    send_with_descriptor(right, b"ef");
    let call: mpsc::Receiver<Result<(isize, [u8; 4]), NetError>> = spawn_call(move |backend| {
        let mut buffer: [u8; 4] = [0; 4];
        backend
            .recv(left, &mut buffer, 4, MSG_WAITALL, Some(&WAIT))
            .map(|count| (count, buffer))
    });
    let result: Result<(isize, [u8; 4]), NetError> = call
        .recv_timeout(RETURN_TIMEOUT)
        .expect("recv() should return after ancillary data");
    assert_eq!(result.expect("recv() should succeed"), (2, *b"ef\0\0"));

    for fd in [left, right] {
        backend.close(fd).expect("close the socket");
    }
}

/// Tests that a `send()` that waits sends all of its data, as a blocking one does, even if the
/// buffer of the socket cannot hold it.
#[test]
fn send_waits_until_everything_is_sent() {
    const SIZE: usize = 16 << 20;
    let backend: NetBackend = NetBackend::new().expect("networking should initialize");
    let (stream, mut peer): (i32, TcpStream) = connected_socket(&backend);

    let reader: thread::JoinHandle<usize> = thread::spawn(move || {
        let mut data: Vec<u8> = Vec::new();
        peer.read_to_end(&mut data).expect("read from the socket");
        data.len()
    });
    let data: Vec<u8> = vec![7; SIZE];
    let sent: isize = backend
        .send(stream, &data, SIZE, 0, Some(&WAIT))
        .expect("send() should succeed");
    assert_eq!(sent, SIZE as isize, "send() should send all of its data");
    backend.close(stream).expect("close the socket");
    assert_eq!(reader.join().expect("the reader should not panic"), SIZE);
}

/// Tests that a `connect()` to a Unix listener whose backlog is full, for which the host reports no
/// event, waits until the listener accepts a connection, and then completes.
#[cfg(target_os = "linux")]
#[test]
fn unix_connect_waits_for_room_in_the_backlog() {
    let backend: NetBackend = NetBackend::new().expect("networking should initialize");
    let (listener, addr, queued): (i32, SocketAddress, i32) =
        crate::test::full_unix_listener(&backend, 1);
    let client: i32 = backend
        .socket(AddressFamily::Unix, SocketType::Stream, Protocol::Ip)
        .expect("create a socket");

    let connected: mpsc::Receiver<CallResult> =
        spawn_call(move |backend| backend.connect(client, &addr, Some(&WAIT)));
    thread::sleep(BLOCK_DELAY);
    assert!(connected.try_recv().is_err(), "connect() should wait while the backlog is full");
    let (accepted, _): (i32, SocketAddress) = backend
        .accept(listener, Some(&WAIT))
        .expect("accept the queued connection");
    let result: CallResult = connected
        .recv_timeout(RETURN_TIMEOUT)
        .expect("connect() should return promptly");
    assert!(result.is_ok(), "connect() should complete, got {result:?}");

    for fd in [listener, queued, client, accepted] {
        backend.close(fd).expect("close the socket");
    }
}

/// Returns the IPv6 address `octets` with `port`.
fn ipv6_address(octets: [u8; 16], port: u16) -> SocketAddress {
    SocketAddress::from(&sockaddr_in6 {
        sin6_len: size_of::<sockaddr_in6>() as u8,
        sin6_family: AF_INET6 as sa_family_t,
        sin6_port: port.to_be(),
        sin6_flowinfo: 0,
        sin6_addr: in6_addr { s6_addr: octets },
        sin6_scope_id: 0,
    })
}

/// Returns the IPv4-mapped IPv6 address of the IPv4 loopback address (`::ffff:127.0.0.1`), with
/// `port`.
fn mapped_loopback(port: u16) -> SocketAddress {
    let mut octets: [u8; 16] = [0; 16];
    octets[..IPV4_MAPPED_PREFIX.len()].copy_from_slice(&IPV4_MAPPED_PREFIX);
    octets[IPV4_MAPPED_PREFIX.len()..].copy_from_slice(&[127, 0, 0, 1]);
    ipv6_address(octets, port)
}

/// Creates an IPv6 socket of `typ`, or returns `None` if the host does not support IPv6.
fn ipv6_socket(backend: &NetBackend, typ: SocketType) -> Option<i32> {
    match backend.socket(AddressFamily::Inet6, typ, Protocol::Ip) {
        Ok(fd) => Some(fd),
        Err(NetError::Errno(ErrorCode::AddressFamilyNotSupported)) => {
            eprintln!("skipping the test: the host does not support IPv6");
            None
        },
        Err(error) => panic!("an IPv6 socket should be created, not fail with {error:?}"),
    }
}

/// Tests that IPv6 TCP and UDP sockets are dual-stack, whatever the default of the host, and that
/// a dual-stack socket connects to an IPv4 listener through its IPv4-mapped address, which is then
/// its peer.
#[test]
fn ipv6_sockets_are_dual_stack() {
    let backend: NetBackend = NetBackend::new().expect("networking should initialize");
    for typ in [SocketType::Stream, SocketType::Datagram] {
        let Some(fd) = ipv6_socket(&backend, typ) else {
            return;
        };
        let v6only: Option<SocketOptionValue> = backend.get_option(fd, SocketOption::V6Only).ok();
        assert_eq!(v6only, Some([0, 0]), "an IPv6 {typ:?} socket should be dual-stack");
        backend.close(fd).expect("close the socket");
    }

    let listener: TcpListener = TcpListener::bind("127.0.0.1:0").expect("bind a listener");
    let port: u16 = listener.local_addr().expect("listener address").port();
    let Some(fd) = ipv6_socket(&backend, SocketType::Stream) else {
        return;
    };
    backend
        .connect(fd, &mapped_loopback(port), Some(&WAIT))
        .expect("a dual-stack socket should connect to an IPv4 listener");
    let (_peer, _): (TcpStream, _) = listener.accept().expect("accept the connection");
    let peer: sockaddr_in6 = backend
        .getpeername(fd)
        .ok()
        .and_then(|addr| sockaddr_in6::try_from(&addr).ok())
        .expect("the peer should be an IPv6 address");
    let expected: sockaddr_in6 =
        sockaddr_in6::try_from(&mapped_loopback(port)).expect("the address is IPv6");
    assert_eq!(peer.sin6_addr.s6_addr, expected.sin6_addr.s6_addr, "the peer should be mapped");
    assert_eq!(peer.sin6_port, expected.sin6_port, "the peer should be the listener");
    backend.close(fd).expect("close the socket");
}

/// Tests that an IPv6-only socket fails on an IPv4-mapped address as on Linux, whatever the host:
/// `bind()` with `EINVAL`, and `connect()` and `sendto()` with `ENETUNREACH`.
#[test]
fn ipv6_only_sockets_reject_ipv4_mapped_addresses() {
    let backend: NetBackend = NetBackend::new().expect("networking should initialize");
    let listener: TcpListener = TcpListener::bind("127.0.0.1:0").expect("bind a listener");
    let destination: SocketAddress =
        mapped_loopback(listener.local_addr().expect("listener address").port());
    let fails_with = |result: Result<(), NetError>, expected: ErrorCode, call: &str| {
        assert!(
            matches!(result, Err(NetError::Errno(code)) if code == expected),
            "{call} should fail with {expected:?}, not {result:?}"
        );
    };

    for typ in [SocketType::Stream, SocketType::Datagram] {
        let Some(fd) = ipv6_socket(&backend, typ) else {
            return;
        };
        backend
            .set_option(fd, SocketOption::V6Only, [1, 0])
            .expect("make the socket IPv6-only");
        // A failed connect() may bind a datagram socket to a port, as Linux does, so that any
        // later bind() fails, so bind() goes first.
        let bound: Result<(), NetError> = backend.bind(fd, &mapped_loopback(0));
        fails_with(bound, ErrorCode::InvalidArgument, "bind()");
        let connected: Result<(), NetError> = backend.connect(fd, &destination, Some(&WAIT));
        fails_with(connected, ErrorCode::NetworkUnreachable, "connect()");
        if typ == SocketType::Datagram {
            let sent: Result<(), NetError> = backend
                .sendto(fd, b"x", 1, 0, &destination, Some(&WAIT))
                .map(|_| ());
            fails_with(sent, ErrorCode::NetworkUnreachable, "sendto()");
        }
        backend.close(fd).expect("close the socket");
    }
}

/// Tests that a connected IPv6-only stream socket sends to its peer, whatever the destination of a
/// send, which it ignores, as on Linux and Windows, even an IPv4-mapped one that it cannot reach.
#[test]
fn ipv6_only_stream_sockets_ignore_the_destination_of_a_send() {
    let backend: NetBackend = NetBackend::new().expect("networking should initialize");
    let Ok(listener) = TcpListener::bind("[::1]:0") else {
        eprintln!("skipping the test: the host has no IPv6 loopback address");
        return;
    };
    let port: u16 = listener.local_addr().expect("listener address").port();
    let Some(fd) = ipv6_socket(&backend, SocketType::Stream) else {
        return;
    };
    backend
        .set_option(fd, SocketOption::V6Only, [1, 0])
        .expect("make the socket IPv6-only");
    let loopback: SocketAddress = ipv6_address(::std::net::Ipv6Addr::LOCALHOST.octets(), port);
    backend
        .connect(fd, &loopback, Some(&WAIT))
        .expect("connect to the listener");
    let (mut peer, _): (TcpStream, _) = listener.accept().expect("accept the connection");
    let sent: isize = backend
        .sendto(fd, b"x", 1, 0, &mapped_loopback(port), Some(&WAIT))
        .expect("a connected stream socket should send to its peer");
    assert_eq!(sent, 1, "the socket should send the byte");
    let mut byte: [u8; 1] = [0; 1];
    peer.read_exact(&mut byte)
        .expect("the peer should receive the byte");
    assert_eq!(&byte, b"x", "the peer should receive the byte");
    backend.close(fd).expect("close the socket");
}

/// Tests that a connected IPv6-only stream socket reports its connection on a later `connect()`,
/// as the host does, whatever the address, which it does not use, instead of the error of an
/// IPv4-mapped address that it cannot reach.
#[test]
fn ipv6_only_stream_sockets_report_their_connection_on_a_later_connect() {
    let backend: NetBackend = NetBackend::new().expect("networking should initialize");
    let Ok(listener) = TcpListener::bind("[::1]:0") else {
        eprintln!("skipping the test: the host has no IPv6 loopback address");
        return;
    };
    let port: u16 = listener.local_addr().expect("listener address").port();
    let Some(fd) = ipv6_socket(&backend, SocketType::Stream) else {
        return;
    };
    backend
        .set_option(fd, SocketOption::V6Only, [1, 0])
        .expect("make the socket IPv6-only");
    let loopback: SocketAddress = ipv6_address(::std::net::Ipv6Addr::LOCALHOST.octets(), port);
    backend
        .connect(fd, &loopback, Some(&WAIT))
        .expect("connect to the listener");
    let (_peer, _): (TcpStream, _) = listener.accept().expect("accept the connection");
    // Linux reports success on the first connect() after it completed a connection in the
    // background, and the connection on the later ones, while Windows reports the connection on
    // each one: the address does not matter.
    let mapped: SocketAddress = mapped_loopback(port);
    let first: Result<(), NetError> = backend.connect(fd, &mapped, Some(&WAIT));
    assert!(
        matches!(first, Ok(()) | Err(NetError::Errno(ErrorCode::TransportEndpointConnected))),
        "a later connect() should succeed or fail with EISCONN, not {first:?}"
    );
    let second: Result<(), NetError> = backend.connect(fd, &mapped, Some(&WAIT));
    assert!(
        matches!(second, Err(NetError::Errno(ErrorCode::TransportEndpointConnected))),
        "a later connect() should fail with EISCONN, not {second:?}"
    );
    backend.close(fd).expect("close the socket");
}

/// Tests that a dual-stack IPv6 listener bound to `::` accepts IPv4 connections, as IPv6 ones whose
/// peer is the IPv4-mapped address of the client, on sockets that are dual-stack as well.
#[test]
fn ipv6_listeners_accept_ipv4_connections() {
    let backend: NetBackend = NetBackend::new().expect("networking should initialize");
    let Some(listener) = ipv6_socket(&backend, SocketType::Stream) else {
        return;
    };
    backend
        .bind(listener, &ipv6_address([0; 16], 0))
        .expect("bind to the wildcard address");
    backend.listen(listener, 1).expect("listen");
    let port: u16 = backend
        .getsockname(listener)
        .ok()
        .and_then(|addr| sockaddr_in6::try_from(&addr).ok())
        .map(|addr| u16::from_be(addr.sin6_port))
        .expect("the listener should have an IPv6 address");
    let client: TcpStream =
        TcpStream::connect(("127.0.0.1", port)).expect("an IPv4 client should connect");
    let (fd, peer): (i32, SocketAddress) = backend
        .accept(listener, Some(&WAIT))
        .expect("accept the IPv4 connection");
    let peer: sockaddr_in6 = sockaddr_in6::try_from(&peer).expect("the peer should be IPv6");
    let client_port: u16 = client.local_addr().expect("client address").port();
    let expected: sockaddr_in6 =
        sockaddr_in6::try_from(&mapped_loopback(client_port)).expect("the address is IPv6");
    assert_eq!(peer.sin6_addr.s6_addr, expected.sin6_addr.s6_addr, "the peer should be mapped");
    assert_eq!(peer.sin6_port, expected.sin6_port, "the peer should be the client");
    let v6only: Option<SocketOptionValue> = backend.get_option(fd, SocketOption::V6Only).ok();
    assert_eq!(v6only, Some([0, 0]), "the accepted socket should be dual-stack");
    backend.close(fd).expect("close the accepted socket");
    backend.close(listener).expect("close the listener");
}
