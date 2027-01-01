// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use crate::endpoint::EndpointInfo;
use ::std::{
    io::{
        Read,
        Write,
    },
    net::{
        TcpListener,
        TcpStream,
        UdpSocket,
    },
    sync::{
        Arc,
        mpsc,
    },
    thread,
    time::Duration,
};
use ::sys::{
    error::ErrorCode,
    ipc::MessageType,
    pm::ThreadIdentifier,
};
use ::sysapi::{
    netinet_in::{
        in6_addr,
        message_flags,
        sockaddr_in6,
    },
    poll::{
        poll_errors::POLLNVAL,
        poll_flags::POLLIN,
    },
    sys_socket::{
        SOL_SOCKET,
        sa_family_t,
        socket_address_family::AF_INET6,
        sockopt_option_names::SO_RCVTIMEO,
    },
};
use ::syscall::{
    SOCKET_FD_BASE,
    netinet::in_::{
        Ipv4Addr,
        Protocol,
        SocketAddrV4,
    },
    poll::socket_message::{
        PollSocketRequest,
        PollSocketResponse,
        WaitBudget,
    },
    sys::{
        socket::{
            AddressFamily,
            Shutdown,
            SocketAddr,
            SocketAddress,
            SocketOptionValue,
            SocketType,
            message::{
                AcceptSocketRequest,
                AcceptSocketResponse,
                BindSocketRequest,
                ConnectSocketRequest,
                CreateSocketRequest,
                CreateSocketResponse,
                GetSockNameRequest,
                GetSockNameResponse,
                ListenSocketRequest,
                ReceiveFromSocketRequest,
                ReceiveFromSocketResponse,
                ReceiveSocketRequest,
                ReceiveSocketResponse,
                SendSocketRequest,
                SendSocketResponse,
                SendToSocketRequest,
                ShutdownSocketRequest,
                SocketCancel,
                SocketOptionRequest,
            },
        },
        un::SocketAddrUnix,
    },
    unistd::message::CloseRequest,
};

//==================================================================================================
// Helpers
//==================================================================================================

/// Thread that issues the requests of the tests.
const TID: i32 = 7;

/// Time that a call gets to block before its socket is closed.
const BLOCK_DELAY: Duration = Duration::from_millis(200);

/// Time that a cancelled call gets to return.
const RETURN_TIMEOUT: Duration = Duration::from_secs(10);

/// Returns the thread that issues the requests of the tests.
fn tid() -> ThreadIdentifier {
    ThreadIdentifier::from(TID)
}

/// Returns a network daemon that permits every egress and exposes every guest endpoint.
fn unrestricted() -> NetworkDaemon {
    NetworkDaemon::new(HostFilter::allow_all(), HostIngress::Any).expect("networkd")
}

/// Returns the IPv4 address `octets` with `port`.
fn ipv4(octets: [u8; 4], port: u16) -> SocketAddress {
    let addr: SocketAddr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(octets), port));
    SocketAddress::try_from(&addr).expect("an IPv4 address should encode")
}

/// Returns the IPv4 loopback address with `port`.
fn loopback(port: u16) -> SocketAddress {
    ipv4([127, 0, 0, 1], port)
}

/// Returns the IPv6 address `octets` with `port`, flow information, and a scope.
fn ipv6(octets: [u8; 16], port: u16) -> SocketAddress {
    SocketAddress::from(&sockaddr_in6 {
        sin6_len: size_of::<sockaddr_in6>() as u8,
        sin6_family: AF_INET6 as sa_family_t,
        sin6_port: port.to_be(),
        sin6_flowinfo: 0,
        sin6_addr: in6_addr { s6_addr: octets },
        sin6_scope_id: 0,
    })
}

/// Returns the IPv4 address that `address` holds.
fn as_ipv4(address: &SocketAddress) -> SocketAddrV4 {
    match SocketAddr::try_from(address) {
        Ok(SocketAddr::V4(addr)) => addr,
        other => panic!("{address:?} should be an IPv4 address, not {other:?}"),
    }
}

/// Sends `request` to `daemon`, and returns the system call message of a successful response.
fn call(daemon: &NetworkDaemon, request: Message) -> Result<SystemCallMessage, ErrorCode> {
    let response: Message = daemon
        .handle_message(request)
        .expect("networkd should answer the request");
    match response.status {
        0 => Ok(SystemCallMessage::try_from_bytes(response.payload)
            .expect("the response should carry a system call message")),
        status => Err(ErrorCode::try_from(status).expect("the status should be an error code")),
    }
}

/// Creates a socket through `daemon`, and returns its guest descriptor.
fn socket(
    daemon: &NetworkDaemon,
    domain: AddressFamily,
    typ: SocketType,
    protocol: Protocol,
) -> Result<i32, ErrorCode> {
    let response: SystemCallMessage =
        call(daemon, CreateSocketRequest::build(tid(), domain, typ, protocol))?;
    Ok(CreateSocketResponse::from_bytes(response.payload).sockfd)
}

/// Closes the socket `sockfd` through `daemon`.
fn close(daemon: &NetworkDaemon, sockfd: i32) -> Result<(), ErrorCode> {
    call(daemon, CloseRequest::build(tid(), sockfd, ::syscall::NETWORKD, MessageType::Ikc))
        .map(|_| ())
}

/// Connects the socket `sockfd` to `addr` through `daemon`.
fn connect(daemon: &NetworkDaemon, sockfd: i32, addr: &SocketAddress) -> Result<(), ErrorCode> {
    call(daemon, ConnectSocketRequest::build(tid(), sockfd, addr)).map(|_| ())
}

/// Returns the effective properties that `daemon` recorded for the socket `sockfd`.
fn info(daemon: &NetworkDaemon, sockfd: i32) -> Result<EndpointInfo, ErrorCode> {
    let fd: i32 = sockfd - SOCKET_FD_BASE;
    daemon
        .endpoints
        .pin(&daemon.backend, fd)
        .map(|endpoint| endpoint.info())
}

/// Receives from the socket `sockfd` through `daemon`, and returns how many bytes arrived.
fn recv(daemon: &NetworkDaemon, sockfd: i32) -> Result<u32, ErrorCode> {
    let request: Message = ReceiveSocketRequest::build(tid(), sockfd, 16, 0, false);
    let syscall_msg: SystemCallMessage = SystemCallMessage::try_from_bytes(request.payload)
        .expect("the request should carry a system call message");
    let (response, _): (Message, Vec<u8>) = daemon.handle_recv(request.source, syscall_msg);
    match response.status {
        0 => {
            let response: SystemCallMessage = SystemCallMessage::try_from_bytes(response.payload)
                .expect("the response should carry a system call message");
            Ok(ReceiveSocketResponse::from_bytes(response.payload).count)
        },
        status => Err(ErrorCode::try_from(status).expect("the status should be an error code")),
    }
}

/// Runs `call` on `daemon` in another thread, and returns the receiver of its result.
fn spawn_call<T: Send + 'static>(
    daemon: &Arc<NetworkDaemon>,
    call: impl FnOnce(&NetworkDaemon) -> T + Send + 'static,
) -> mpsc::Receiver<T> {
    let (sender, receiver): (mpsc::Sender<T>, mpsc::Receiver<T>) = mpsc::channel();
    let daemon: Arc<NetworkDaemon> = Arc::clone(daemon);
    thread::spawn(move || {
        // The receiver is gone only if the test failed already.
        let _ = sender.send(call(&daemon));
    });
    receiver
}

/// Returns the guest descriptor that names the host socket of `listener`.
#[cfg(unix)]
fn foreign_sockfd(listener: &TcpListener) -> i32 {
    use ::std::os::fd::AsRawFd;
    listener.as_raw_fd() + SOCKET_FD_BASE
}

/// Returns the guest descriptor that names the host socket of `listener`.
#[cfg(windows)]
fn foreign_sockfd(listener: &TcpListener) -> i32 {
    use ::std::os::windows::io::AsRawSocket;
    i32::try_from(listener.as_raw_socket()).expect("the socket handle should fit a descriptor")
        + SOCKET_FD_BASE
}

//==================================================================================================
// Unit Tests
//==================================================================================================

/// Tests that the guest cannot operate on a host socket that networkd did not create.
#[test]
fn foreign_descriptor_fails_with_ebadf() {
    let daemon: NetworkDaemon = unrestricted();
    let listener: TcpListener = TcpListener::bind("127.0.0.1:0").expect("bind a host listener");
    let sockfd: i32 = foreign_sockfd(&listener);

    let requests: [(&str, Message); 5] = [
        ("accept", AcceptSocketRequest::build(tid(), sockfd)),
        ("listen", ListenSocketRequest::build(tid(), sockfd, 1)),
        ("getsockname", GetSockNameRequest::build(tid(), sockfd)),
        ("shutdown", ShutdownSocketRequest::build(tid(), sockfd, Shutdown::ReadWrite)),
        ("close", CloseRequest::build(tid(), sockfd, ::syscall::NETWORKD, MessageType::Ikc)),
    ];
    for (name, request) in requests {
        assert_eq!(call(&daemon, request).err(), Some(ErrorCode::BadFile), "{name}() should fail");
    }
    assert_eq!(connect(&daemon, sockfd, &loopback(1)), Err(ErrorCode::BadFile));
    let response: SystemCallMessage =
        call(&daemon, PollSocketRequest::build(tid(), sockfd, POLLIN)).expect("poll");
    assert_eq!(PollSocketResponse::from_bytes(response.payload).revents(), POLLNVAL);

    // The host listener is still open and listening.
    let addr: ::std::net::SocketAddr = listener.local_addr().expect("listener address");
    let _client: TcpStream = TcpStream::connect(addr).expect("connect to the host listener");
    listener.accept().expect("the host listener should accept");
}

/// Tests that an accepted socket gets the properties of its listening socket.
#[test]
fn accepted_socket_inherits_listener_properties() {
    let daemon: NetworkDaemon = unrestricted();
    let listener: i32 = socket(&daemon, AddressFamily::Inet, SocketType::Stream, Protocol::Ip)
        .expect("create the listening socket");
    call(&daemon, BindSocketRequest::build(tid(), listener, &loopback(0))).expect("bind");
    call(&daemon, ListenSocketRequest::build(tid(), listener, 1)).expect("listen");
    let response: SystemCallMessage =
        call(&daemon, GetSockNameRequest::build(tid(), listener)).expect("getsockname");
    let addr: SocketAddress = GetSockNameResponse::from_bytes(response.payload)
        .address()
        .expect("the response should carry a valid address");
    let port: u16 = as_ipv4(&addr).port();

    let _client: TcpStream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    let response: SystemCallMessage =
        call(&daemon, AcceptSocketRequest::build(tid(), listener)).expect("accept");
    let accepted: i32 = AcceptSocketResponse::from_bytes(response.payload).sockfd;

    let expected: EndpointInfo =
        EndpointInfo::new(AddressFamily::Inet, SocketType::Stream, Protocol::Tcp);
    assert_eq!(info(&daemon, listener), Ok(expected));
    assert_eq!(info(&daemon, accepted), Ok(expected));

    // The accepted socket outlives its listening socket.
    close(&daemon, listener).expect("close the listening socket");
    assert_eq!(info(&daemon, accepted), Ok(expected));
    close(&daemon, accepted).expect("close the accepted socket");
}

/// Tests that a closed descriptor is forgotten, so that it fails with `EBADF` until the host reuses
/// it for a new socket, which then gets properties of its own.
#[test]
fn closed_descriptor_is_forgotten_until_reused() {
    let daemon: NetworkDaemon = unrestricted();
    let stream: i32 = socket(&daemon, AddressFamily::Inet, SocketType::Stream, Protocol::Tcp)
        .expect("create a stream socket");
    close(&daemon, stream).expect("close the stream socket");

    assert_eq!(close(&daemon, stream), Err(ErrorCode::BadFile), "a second close should fail");
    assert_eq!(connect(&daemon, stream, &loopback(1)), Err(ErrorCode::BadFile));
    assert_eq!(info(&daemon, stream), Err(ErrorCode::BadFile));

    // The host may hand the closed descriptor out again: the new socket must not inherit anything.
    let datagram: i32 = socket(&daemon, AddressFamily::Inet, SocketType::Datagram, Protocol::Ip)
        .expect("create a datagram socket");
    assert_eq!(
        info(&daemon, datagram),
        Ok(EndpointInfo::new(AddressFamily::Inet, SocketType::Datagram, Protocol::Udp))
    );
    close(&daemon, datagram).expect("close the datagram socket");
}

/// Tests that closing a socket cancels the calls that other threads are blocked in on it, which
/// fail with `EBADF` promptly, and closes the host socket, so that its port is free again and its
/// peer sees the end of the stream.
#[test]
fn close_cancels_blocked_calls() {
    let daemon: Arc<NetworkDaemon> = Arc::new(unrestricted());
    let listener: i32 = socket(&daemon, AddressFamily::Inet, SocketType::Stream, Protocol::Tcp)
        .expect("create the listening socket");
    call(&daemon, BindSocketRequest::build(tid(), listener, &loopback(0))).expect("bind");
    call(&daemon, ListenSocketRequest::build(tid(), listener, 1)).expect("listen");
    let response: SystemCallMessage =
        call(&daemon, GetSockNameRequest::build(tid(), listener)).expect("getsockname");
    let addr: SocketAddress = GetSockNameResponse::from_bytes(response.payload)
        .address()
        .expect("the response should carry a valid address");
    let port: u16 = as_ipv4(&addr).port();

    let host: TcpListener = TcpListener::bind("127.0.0.1:0").expect("bind a host listener");
    let host_port: u16 = host.local_addr().expect("host listener address").port();
    let stream: i32 = socket(&daemon, AddressFamily::Inet, SocketType::Stream, Protocol::Tcp)
        .expect("create the stream socket");
    connect(&daemon, stream, &loopback(host_port)).expect("connect to the host listener");
    let (mut peer, _): (TcpStream, _) = host.accept().expect("accept the stream socket");

    let accepted: mpsc::Receiver<Option<ErrorCode>> = spawn_call(&daemon, move |daemon| {
        call(daemon, AcceptSocketRequest::build(tid(), listener)).err()
    });
    let received: mpsc::Receiver<Result<u32, ErrorCode>> =
        spawn_call(&daemon, move |daemon| recv(daemon, stream));
    thread::sleep(BLOCK_DELAY);
    close(&daemon, listener).expect("close the listening socket");
    close(&daemon, stream).expect("close the stream socket");

    let accepted: Option<ErrorCode> = accepted
        .recv_timeout(RETURN_TIMEOUT)
        .expect("accept() should return promptly");
    assert_eq!(accepted, Some(ErrorCode::BadFile), "accept() should fail with EBADF");
    let received: Result<u32, ErrorCode> = received
        .recv_timeout(RETURN_TIMEOUT)
        .expect("recv() should return promptly");
    assert_eq!(received, Err(ErrorCode::BadFile), "recv() should fail with EBADF");

    TcpListener::bind(("127.0.0.1", port)).expect("the port of the closed listener should be free");
    peer.set_read_timeout(Some(RETURN_TIMEOUT))
        .expect("set the read timeout");
    let mut buffer: [u8; 1] = [0; 1];
    let count: usize = peer
        .read(&mut buffer)
        .expect("the peer should see the end of the stream");
    assert_eq!(count, 0, "the peer should see the end of the stream");
}

//==================================================================================================
// Cancellation
//==================================================================================================

/// Number of connections that fill the backlog of a TCP listener whose backlog is 1, as Linux
/// queues one more connection than the backlog.
#[cfg(target_os = "linux")]
const QUEUED_CONNECTIONS: usize = 2;

/// Gives `request` the request identifier `request_id`.
fn with_id(mut request: Message, request_id: u32) -> Message {
    RequestIdentifier::from_raw(request_id).write_to(&mut request);
    request
}

/// Creates a TCP socket bound to a loopback port through `daemon`, and returns its guest descriptor
/// and port.
fn bound_socket(daemon: &NetworkDaemon) -> (i32, u16) {
    let fd: i32 = socket(daemon, AddressFamily::Inet, SocketType::Stream, Protocol::Tcp)
        .expect("create the socket");
    call(daemon, BindSocketRequest::build(tid(), fd, &loopback(0))).expect("bind");
    let response: SystemCallMessage =
        call(daemon, GetSockNameRequest::build(tid(), fd)).expect("getsockname");
    let addr: SocketAddress = GetSockNameResponse::from_bytes(response.payload)
        .address()
        .expect("the response should carry a valid address");
    (fd, as_ipv4(&addr).port())
}

/// Creates a TCP socket that listens on a loopback port with a backlog of 1 through `daemon`, and
/// returns its guest descriptor and port.
fn listening_socket(daemon: &NetworkDaemon) -> (i32, u16) {
    let (listener, port): (i32, u16) = bound_socket(daemon);
    call(daemon, ListenSocketRequest::build(tid(), listener, 1)).expect("listen");
    (listener, port)
}

/// Cancels the call `request_id` on `sockfd` through `daemon`, as the thread of the tests does when
/// a signal interrupts it, and returns whether the cancellation came before the call completed.
fn cancel(daemon: &NetworkDaemon, sockfd: i32, request_id: u32) -> bool {
    let request: Message =
        SocketCancel::build_request(tid(), sockfd, RequestIdentifier::from_raw(request_id));
    let response: SystemCallMessage =
        call(daemon, with_id(request, u32::MAX)).expect("networkd should answer a cancellation");
    SocketCancel::cancelled(&response.payload)
}

/// Tests that cancelling an `accept()` that waits ends it promptly, without an answer, and that
/// another `accept()` on the same listener goes on and gets the next connection, after which it
/// can no longer be cancelled.
#[test]
fn cancel_ends_only_the_cancelled_accept() {
    let daemon: Arc<NetworkDaemon> = Arc::new(unrestricted());
    let (listener, port): (i32, u16) = listening_socket(&daemon);
    let cancelled: mpsc::Receiver<Option<Message>> = spawn_call(&daemon, move |daemon| {
        let request: Message = with_id(AcceptSocketRequest::build(tid(), listener), 1);
        daemon.admit(&request);
        daemon.handle_message(request)
    });
    let other: mpsc::Receiver<Result<i32, ErrorCode>> = spawn_call(&daemon, move |daemon| {
        let request: Message = with_id(AcceptSocketRequest::build(tid(), listener), 2);
        call(daemon, request)
            .map(|response| AcceptSocketResponse::from_bytes(response.payload).sockfd)
    });

    thread::sleep(BLOCK_DELAY);
    assert!(cancel(&daemon, listener, 1), "the accept() should be cancelled before it completed");
    let answer: Option<Message> = cancelled
        .recv_timeout(RETURN_TIMEOUT)
        .expect("the cancelled accept() should return promptly");
    assert!(answer.is_none(), "a cancelled accept() should not be answered");
    assert!(other.try_recv().is_err(), "the other accept() should go on waiting");

    let _client: TcpStream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    let accepted: i32 = other
        .recv_timeout(RETURN_TIMEOUT)
        .expect("the other accept() should return")
        .expect("the other accept() should get the connection");
    assert!(!cancel(&daemon, listener, 2), "a completed accept() should not be cancelled");
    close(&daemon, accepted).expect("close the accepted socket");
    close(&daemon, listener).expect("close the listening socket");
}

/// Cancels the call `request_id` on `sockfd` through `daemon` only if a timeout of the socket bounds
/// the call, as the thread of the tests does when a handler installed with `SA_RESTART` interrupts
/// it, and returns whether the cancellation came before the call completed.
fn cancel_if_timed(daemon: &NetworkDaemon, sockfd: i32, request_id: u32) -> bool {
    let target: RequestIdentifier = RequestIdentifier::from_raw(request_id);
    let request: Message = SocketCancel::build_request_with(tid(), sockfd, target, true);
    let response: SystemCallMessage =
        call(daemon, with_id(request, u32::MAX)).expect("networkd should answer a cancellation");
    SocketCancel::cancelled(&response.payload)
}

/// Tests that a call keeps the timeout that it captured when it was admitted, whatever the guest
/// sets afterwards, for its wait, and for a cancellation that applies only to the calls that a
/// timeout bounds: the receive timeout of the listener of an `accept()`, and what a receive may
/// still wait for a poll with which the receive waits again. The calls that such a cancellation
/// does not cancel go on.
#[test]
fn calls_keep_the_captured_timeout() {
    let daemon: Arc<NetworkDaemon> = Arc::new(unrestricted());
    let (listener, _): (i32, u16) = listening_socket(&daemon);
    let set = |sockfd: i32, value: SocketOptionValue| {
        let request: Message =
            SocketOptionRequest::build(tid(), sockfd, (SOL_SOCKET, SO_RCVTIMEO), Some(value));
        call(&daemon, request).expect("set the receive timeout");
    };
    let admit = |request_id: u32, captured: SocketOptionValue, later: SocketOptionValue| {
        set(listener, captured);
        let request: Message = with_id(AcceptSocketRequest::build(tid(), listener), request_id);
        daemon.admit(&request);
        set(listener, later);
        spawn_call(&daemon, move |daemon| daemon.handle_message(request))
    };

    let timed_out: mpsc::Receiver<Option<Message>> = admit(1, [0, 200_000], [0, 0]);
    let answer: Message = timed_out
        .recv_timeout(RETURN_TIMEOUT)
        .expect("the accept() should wait with the timeout that it captured")
        .expect("an accept() that timed out should be answered");
    assert_eq!(ErrorCode::try_from(answer.status).ok(), Some(ErrorCode::TryAgain), "timed out");

    for (request_id, timed) in [(2, false), (3, true)] {
        let accepted: mpsc::Receiver<Option<Message>> = if timed {
            admit(request_id, [60, 0], [0, 0])
        } else {
            admit(request_id, [0, 0], [60, 0])
        };
        thread::sleep(BLOCK_DELAY);
        let cancelled: bool = cancel_if_timed(&daemon, listener, request_id);
        assert_eq!(cancelled, timed, "the accept() should keep its timeout (timed={timed})");
        if !timed {
            assert!(accepted.try_recv().is_err(), "an untimed accept() should go on");
            assert!(cancel(&daemon, listener, request_id), "the accept() should be cancelled");
        }
        let answer: Option<Message> = accepted
            .recv_timeout(RETURN_TIMEOUT)
            .expect("the cancelled accept() should return promptly");
        assert!(answer.is_none(), "a cancelled accept() should not be answered");
    }
    close(&daemon, listener).expect("close the listening socket");

    let (sockfd, _peer): (i32, TcpStream) = connected_stream(&daemon);
    set(sockfd, [60, 0]);
    let left: Option<Duration> = Some(Duration::from_secs(60));
    for (request_id, budget) in [(4, WaitBudget::Left(None)), (5, WaitBudget::Left(left))] {
        let polled: mpsc::Receiver<Option<Message>> = spawn_call(&daemon, move |daemon| {
            let request: Message = PollSocketRequest::build_waiting(tid(), sockfd, POLLIN, budget);
            let request: Message = with_id(request, request_id);
            daemon.admit(&request);
            daemon.handle_message(request)
        });
        thread::sleep(BLOCK_DELAY);
        let timed: bool = budget != WaitBudget::Left(None);
        let cancelled: bool = cancel_if_timed(&daemon, sockfd, request_id);
        assert_eq!(cancelled, timed, "the poll should keep the budget of its receive ({budget:?})");
        if !timed {
            assert!(polled.try_recv().is_err(), "an untimed poll should go on");
            assert!(cancel(&daemon, sockfd, request_id), "the poll should be cancelled");
        }
        let answer: Option<Message> = polled
            .recv_timeout(RETURN_TIMEOUT)
            .expect("the cancelled poll should return promptly");
        assert!(answer.is_none(), "a cancelled poll should not be answered");
    }
    close(&daemon, sockfd).expect("close the stream socket");
}

/// Tests that cancelling a `connect()` that waits for a listener that does not answer ends it
/// promptly, without an answer.
#[test]
fn cancel_ends_a_waiting_connect() {
    let daemon: Arc<NetworkDaemon> = Arc::new(unrestricted());
    // The destination does not answer a connection for a while. On Linux, it listens with a full
    // backlog, which drops a connection until the backlog has room. A Windows listener with a full
    // backlog refuses a connection only after about two seconds, but completes some at once under
    // load, so on Windows the destination does not listen, which Windows also refuses only after
    // about two seconds, as it tries again meanwhile.
    #[cfg(target_os = "linux")]
    let (destination, port): (i32, u16) = listening_socket(&daemon);
    #[cfg(target_os = "linux")]
    let _queued: Vec<TcpStream> = (0..QUEUED_CONNECTIONS)
        .map(|_| TcpStream::connect(("127.0.0.1", port)).expect("connect"))
        .collect();
    #[cfg(windows)]
    let (destination, port): (i32, u16) = bound_socket(&daemon);
    let client: i32 = socket(&daemon, AddressFamily::Inet, SocketType::Stream, Protocol::Tcp)
        .expect("create the client socket");
    let connected: mpsc::Receiver<Option<Message>> = spawn_call(&daemon, move |daemon| {
        let request: Message = ConnectSocketRequest::build(tid(), client, &loopback(port));
        daemon.handle_message(with_id(request, 1))
    });

    thread::sleep(BLOCK_DELAY);
    assert!(cancel(&daemon, client, 1), "the connect() should be cancelled before it completed");
    let answer: Option<Message> = connected
        .recv_timeout(RETURN_TIMEOUT)
        .expect("the cancelled connect() should return promptly");
    assert!(answer.is_none(), "a cancelled connect() should not be answered");
    close(&daemon, client).expect("close the client socket");
    close(&daemon, destination).expect("close the destination socket");
}

/// Tests that a `connect()` that a cancellation reaches before it starts does not reach its socket,
/// which could be another socket by then, if the guest closed the first one and the host reused its
/// descriptor: the socket stays unconnected.
#[test]
fn cancel_before_start_leaves_the_socket_alone() {
    let daemon: NetworkDaemon = unrestricted();
    let (listener, port): (i32, u16) = listening_socket(&daemon);
    let client: i32 = socket(&daemon, AddressFamily::Inet, SocketType::Stream, Protocol::Tcp)
        .expect("create the client socket");
    let request: Message = with_id(ConnectSocketRequest::build(tid(), client, &loopback(port)), 1);
    daemon.admit(&request);
    assert!(cancel(&daemon, client, 1), "the connect() should be cancelled before it starts");
    assert!(
        daemon.handle_message(request).is_none(),
        "a cancelled connect() should not be answered"
    );
    // A connection in progress would make this one fail with `EALREADY` or `EISCONN`.
    connect(&daemon, client, &loopback(port)).expect("the socket should still be unconnected");
    close(&daemon, client).expect("close the client socket");
    close(&daemon, listener).expect("close the listening socket");
}

/// Tests that a `send()` or a `sendto()` that a cancellation reaches before it starts sends
/// nothing, and is not answered, while one that completes is answered, and can no longer be
/// cancelled.
#[test]
fn cancel_before_start_sends_nothing() {
    let daemon: NetworkDaemon = unrestricted();
    let host: TcpListener = TcpListener::bind("127.0.0.1:0").expect("bind a host listener");
    let port: u16 = host.local_addr().expect("host listener address").port();
    let stream: i32 = socket(&daemon, AddressFamily::Inet, SocketType::Stream, Protocol::Tcp)
        .expect("create the stream socket");
    connect(&daemon, stream, &loopback(port)).expect("connect to the host listener");
    let (mut peer, _): (TcpStream, _) = host.accept().expect("accept the stream socket");

    // The host ignores the destination of a `sendto()` on a connected TCP socket.
    let sends: [(u32, Message, bool); 3] = [
        (1, SendSocketRequest::build(tid(), stream, 1, 1, 0), true),
        (2, SendToSocketRequest::build(tid(), stream, 0, &loopback(port)), true),
        (3, SendSocketRequest::build(tid(), stream, 1, 1, 0), false),
    ];
    for (request_id, request, cancelled) in sends {
        let request: Message = with_id(request, request_id);
        let source: MessageSender = request.source;
        let syscall_msg: SystemCallMessage = SystemCallMessage::try_from_bytes(request.payload)
            .expect("the request should carry a system call message");
        daemon.admit_request(source, &syscall_msg);
        if cancelled {
            assert!(cancel(&daemon, stream, request_id), "the send should be cancelled");
        }
        let data: [u8; 1] = [request_id as u8];
        let answer: Option<Message> = match syscall_msg.kind() {
            SystemCallMessageKind::SendToSocketRequest => {
                daemon.handle_sendto(source, syscall_msg, &data)
            },
            _ => daemon.handle_send(source, syscall_msg, &data),
        };
        assert_eq!(answer.map(|answer| answer.status), (!cancelled).then_some(0));
    }
    assert!(!cancel(&daemon, stream, 3), "a completed send should not be cancelled");

    close(&daemon, stream).expect("close the stream socket");
    let mut received: Vec<u8> = Vec::new();
    peer.read_to_end(&mut received)
        .expect("the peer should see the end of the stream");
    assert_eq!(received, [3], "the peer should receive only the byte of the completed send");
}

/// Sends the payload `data` of a message of `length` bytes on the socket `sockfd` through `daemon`,
/// and returns how many bytes it sent.
fn send_payload(
    daemon: &NetworkDaemon,
    sockfd: i32,
    data: &[u8],
    length: u32,
) -> Result<usize, ErrorCode> {
    let count: u32 = u32::try_from(data.len()).expect("the data should fit a request");
    let request: Message = SendSocketRequest::build(tid(), sockfd, count, length, 0);
    let source: MessageSender = request.source;
    let syscall_msg: SystemCallMessage = SystemCallMessage::try_from_bytes(request.payload)
        .expect("the request should carry a system call message");
    let response: Message = daemon
        .handle_send(source, syscall_msg, data)
        .expect("networkd should answer the send");
    match response.status {
        0 => {
            let response: SystemCallMessage = SystemCallMessage::try_from_bytes(response.payload)
                .expect("the response should carry a system call message");
            let count: i32 = SendSocketResponse::from_bytes(response.payload).count;
            Ok(usize::try_from(count).expect("a count"))
        },
        status => Err(ErrorCode::try_from(status).expect("the status should be an error code")),
    }
}

/// Tests that a datagram socket refuses a payload that is not the whole message with `EMSGSIZE`,
/// before it sends any byte, and sends a whole message as one datagram, while a stream socket sends
/// the payload of a longer message.
#[test]
fn datagrams_are_sent_whole() {
    let daemon: NetworkDaemon = unrestricted();
    let host: UdpSocket = UdpSocket::bind("127.0.0.1:0").expect("bind a host socket");
    host.set_read_timeout(Some(RETURN_TIMEOUT))
        .expect("set the read timeout of the host socket");
    let port: u16 = host.local_addr().expect("host socket address").port();
    let datagram: i32 = socket(&daemon, AddressFamily::Inet, SocketType::Datagram, Protocol::Udp)
        .expect("create the datagram socket");
    connect(&daemon, datagram, &loopback(port)).expect("connect to the host socket");
    let message: [u8; 3] = [1, 2, 3];
    let part: Result<usize, ErrorCode> = send_payload(&daemon, datagram, &message[..2], 3);
    assert_eq!(part, Err(ErrorCode::MessageTooLong), "a partial datagram should be refused");
    assert_eq!(send_payload(&daemon, datagram, &message, 3), Ok(3), "a whole datagram");
    let mut received: [u8; 8] = [0; 8];
    let count: usize = host
        .recv(&mut received)
        .expect("the host should receive a datagram");
    assert_eq!(received.get(..count), Some(&message[..]), "only the whole datagram should arrive");
    close(&daemon, datagram).expect("close the datagram socket");

    let listener: TcpListener = TcpListener::bind("127.0.0.1:0").expect("bind a host listener");
    let port: u16 = listener.local_addr().expect("host listener address").port();
    let stream: i32 = socket(&daemon, AddressFamily::Inet, SocketType::Stream, Protocol::Tcp)
        .expect("create the stream socket");
    connect(&daemon, stream, &loopback(port)).expect("connect to the host listener");
    let (mut peer, _): (TcpStream, _) = listener.accept().expect("accept the stream socket");
    assert_eq!(send_payload(&daemon, stream, &message[..2], 3), Ok(2), "a stream sends a part");
    close(&daemon, stream).expect("close the stream socket");
    let mut bytes: Vec<u8> = Vec::new();
    peer.read_to_end(&mut bytes)
        .expect("the peer should see the end of the stream");
    assert_eq!(bytes, message[..2], "the peer should receive the part");
}

//==================================================================================================
// Egress Policy
//==================================================================================================

/// Port of the DNS service.
const DNS_PORT: u16 = 53;

/// Returns a network daemon whose egress policy permits only what the host rule `allow` names.
fn daemon_allowing(allow: &str) -> NetworkDaemon {
    let filter: HostFilter =
        HostFilter::from_lists(&[allow.to_string()], &[], false).expect("the rule should be valid");
    NetworkDaemon::new(filter, HostIngress::Any).expect("networkd")
}

/// Sends `data` to `addr` from the socket `sockfd` through `daemon`.
fn sendto(
    daemon: &NetworkDaemon,
    sockfd: i32,
    data: &[u8],
    addr: &SocketAddress,
) -> Result<(), ErrorCode> {
    let request: Message = SendToSocketRequest::build(tid(), sockfd, 0, addr);
    let source: MessageSender = request.source;
    let syscall_msg: SystemCallMessage = SystemCallMessage::try_from_bytes(request.payload)
        .expect("the request should carry a system call message");
    let response: Message = daemon
        .handle_sendto(source, syscall_msg, data)
        .expect("networkd should answer the request");
    match response.status {
        0 => Ok(()),
        status => Err(ErrorCode::try_from(status).expect("the status should be an error code")),
    }
}

/// Creates a host TCP socket that `daemon` records with the properties `info`, and returns its
/// guest descriptor.
///
/// The host may not let the tests create raw or Unix sockets, but the egress policy denies requests
/// on them before they reach the host, so a TCP socket can stand in for them.
fn socket_recorded_as(daemon: &NetworkDaemon, info: EndpointInfo) -> i32 {
    let fd: i32 = daemon
        .backend
        .socket(AddressFamily::Inet, SocketType::Stream, Protocol::Tcp)
        .expect("the host should create the socket");
    daemon.endpoints.insert(fd, info);
    fd + SOCKET_FD_BASE
}

/// Tests that an allowed TCP endpoint is reachable, but that the same address on another port,
/// another address on the same port, and DNS are denied with `EACCES`.
#[test]
fn allowed_tcp_endpoint_is_the_only_reachable_one() {
    let listener: TcpListener = TcpListener::bind("127.0.0.1:0").expect("bind a listener");
    let other: TcpListener = TcpListener::bind("127.0.0.1:0").expect("bind another listener");
    let port: u16 = listener.local_addr().expect("listener address").port();
    let other_port: u16 = other.local_addr().expect("listener address").port();
    let daemon: NetworkDaemon = daemon_allowing(&format!("tcp:127.0.0.1:{port}"));

    let destinations: [(SocketAddress, Result<(), ErrorCode>); 4] = [
        (loopback(port), Ok(())),
        (loopback(other_port), Err(ErrorCode::PermissionDenied)),
        (ipv4([127, 0, 0, 2], port), Err(ErrorCode::PermissionDenied)),
        (loopback(DNS_PORT), Err(ErrorCode::PermissionDenied)),
    ];
    for (addr, expected) in destinations {
        // The default protocol of a stream socket is TCP.
        let stream: i32 = socket(&daemon, AddressFamily::Inet, SocketType::Stream, Protocol::Ip)
            .expect("create a stream socket");
        let destination: SocketAddrV4 = as_ipv4(&addr);
        assert_eq!(connect(&daemon, stream, &addr), expected, "connect() to {destination:?}");
        close(&daemon, stream).expect("close the stream socket");
    }
}

/// Tests that an allowed UDP endpoint is reachable by UDP sockets only, and that DNS stays denied.
#[test]
fn allowed_udp_endpoint_is_reachable_over_udp_only() {
    let receiver: UdpSocket = UdpSocket::bind("127.0.0.1:0").expect("bind a receiver");
    receiver
        .set_read_timeout(Some(::std::time::Duration::from_secs(10)))
        .expect("set the read timeout");
    let port: u16 = receiver.local_addr().expect("receiver address").port();
    let daemon: NetworkDaemon = daemon_allowing(&format!("udp:127.0.0.1:{port}"));

    let datagram: i32 = socket(&daemon, AddressFamily::Inet, SocketType::Datagram, Protocol::Ip)
        .expect("create a datagram socket");
    sendto(&daemon, datagram, b"ping", &loopback(port)).expect("send to the allowed endpoint");
    let mut buffer: [u8; 8] = [0; 8];
    let count: usize = receiver.recv(&mut buffer).expect("receive the datagram");
    assert_eq!(&buffer[..count], b"ping");
    assert_eq!(
        sendto(&daemon, datagram, b"ping", &loopback(DNS_PORT)),
        Err(ErrorCode::PermissionDenied)
    );
    assert_eq!(connect(&daemon, datagram, &loopback(DNS_PORT)), Err(ErrorCode::PermissionDenied));
    close(&daemon, datagram).expect("close the datagram socket");

    let stream: i32 = socket(&daemon, AddressFamily::Inet, SocketType::Stream, Protocol::Tcp)
        .expect("create a stream socket");
    assert_eq!(connect(&daemon, stream, &loopback(port)), Err(ErrorCode::PermissionDenied));
    close(&daemon, stream).expect("close the stream socket");
}

/// Tests that raw sockets reach a destination only through an address-only rule, and that Unix
/// sockets, and `AF_UNIX` destinations, are denied with `EACCES` under any restriction.
#[test]
fn sockets_without_ports_or_ip_are_restricted() {
    let listener: TcpListener = TcpListener::bind("127.0.0.1:0").expect("bind a listener");
    let port: u16 = listener.local_addr().expect("listener address").port();
    let raw: EndpointInfo = EndpointInfo::new(AddressFamily::Inet, SocketType::Raw, Protocol::Ip);

    // A rule with a port names TCP and UDP only.
    let daemon: NetworkDaemon = daemon_allowing(&format!("127.0.0.1:{port}"));
    let sockets: [i32; 2] = [
        socket_recorded_as(&daemon, raw),
        socket_recorded_as(
            &daemon,
            EndpointInfo::new(AddressFamily::Unix, SocketType::Stream, Protocol::Ip),
        ),
    ];
    for sockfd in sockets {
        let socket: EndpointInfo = info(&daemon, sockfd).expect("the socket should be recorded");
        let denied: Result<(), ErrorCode> = Err(ErrorCode::PermissionDenied);
        assert_eq!(connect(&daemon, sockfd, &loopback(port)), denied, "connect() of {socket:?}");
        assert_eq!(sendto(&daemon, sockfd, b"ping", &loopback(port)), denied, "{socket:?}");
    }
    let stream: i32 = socket(&daemon, AddressFamily::Inet, SocketType::Stream, Protocol::Tcp)
        .expect("create a stream socket");
    // An AF_UNIX destination would lead to host-local sockets.
    let path: SocketAddress = SocketAddress::try_from(&SocketAddr::Unix(SocketAddrUnix::new("s")))
        .expect("a Unix address should encode");
    for sockfd in [sockets[1], stream] {
        assert_eq!(connect(&daemon, sockfd, &path), Err(ErrorCode::PermissionDenied));
    }
    for sockfd in sockets.into_iter().chain([stream]) {
        close(&daemon, sockfd).expect("close the socket");
    }

    // An address-only rule names every port over every transport.
    let daemon: NetworkDaemon = daemon_allowing("127.0.0.1");
    let sockfd: i32 = socket_recorded_as(&daemon, raw);
    connect(&daemon, sockfd, &loopback(port)).expect("an address-only rule permits raw sockets");
    close(&daemon, sockfd).expect("close the socket");
}

/// Tests that a request is checked with the transport of the socket that networkd recorded for its
/// descriptor, so that a UDP socket that reuses the descriptor of an allowed TCP socket cannot
/// reach the TCP endpoint.
///
/// Whether the host hands the descriptor of a closed socket out again is up to the host, so the
/// test records the descriptor of a connected TCP socket as a UDP socket instead, as networkd does
/// when the host reuses it. The TCP socket can stand in for the UDP one, because the policy denies
/// the requests before they reach the host.
#[test]
fn descriptor_reuse_cannot_bypass_policy() {
    let listener: TcpListener = TcpListener::bind("127.0.0.1:0").expect("bind a listener");
    let port: u16 = listener.local_addr().expect("listener address").port();
    let daemon: NetworkDaemon = daemon_allowing(&format!("tcp:127.0.0.1:{port}"));
    let stream: i32 = socket(&daemon, AddressFamily::Inet, SocketType::Stream, Protocol::Tcp)
        .expect("create a stream socket");
    connect(&daemon, stream, &loopback(port)).expect("connect to the allowed endpoint");

    let udp: EndpointInfo =
        EndpointInfo::new(AddressFamily::Inet, SocketType::Datagram, Protocol::Udp);
    daemon.endpoints.insert(stream - SOCKET_FD_BASE, udp);
    assert_eq!(info(&daemon, stream), Ok(udp), "the descriptor should name a UDP socket");
    let denied: Result<(), ErrorCode> = Err(ErrorCode::PermissionDenied);
    assert_eq!(sendto(&daemon, stream, b"ping", &loopback(port)), denied, "sendto()");
    assert_eq!(connect(&daemon, stream, &loopback(port)), denied, "connect()");
    close(&daemon, stream).expect("close the socket");
}

/// Returns a network daemon whose egress policy denies only what the host rule `block` names.
fn daemon_blocking(block: &str) -> NetworkDaemon {
    let filter: HostFilter =
        HostFilter::from_lists(&[], &[block.to_string()], false).expect("the rule should be valid");
    NetworkDaemon::new(filter, HostIngress::Any).expect("networkd")
}

/// Tests that a TCP connection to the unspecified address `0.0.0.0`, which Linux makes to the local
/// host, cannot reach an endpoint that a rule blocks: under any restriction, it fails with
/// `EACCES`, even if the policy permits that endpoint.
#[test]
fn unspecified_tcp_destination_is_denied_under_restrictions() {
    let listener: TcpListener = TcpListener::bind("127.0.0.1:0").expect("bind a listener");
    let port: u16 = listener.local_addr().expect("listener address").port();
    let rule: String = format!("tcp:127.0.0.1:{port}");
    for daemon in [daemon_blocking(&rule), daemon_allowing(&rule)] {
        let stream: i32 = socket(&daemon, AddressFamily::Inet, SocketType::Stream, Protocol::Tcp)
            .expect("create a stream socket");
        let connected: Result<(), ErrorCode> = connect(&daemon, stream, &ipv4([0; 4], port));
        assert_eq!(connected, Err(ErrorCode::PermissionDenied), "connect() to 0.0.0.0");
        close(&daemon, stream).expect("close the stream socket");
    }
}

/// Tests that a UDP datagram or connection to the unspecified address `0.0.0.0`, which Linux sends
/// to the local host, cannot reach an endpoint that a rule blocks: under any restriction, both fail
/// with `EACCES`, even if the policy permits that endpoint.
#[test]
fn unspecified_udp_destination_is_denied_under_restrictions() {
    let receiver: UdpSocket = UdpSocket::bind("127.0.0.1:0").expect("bind a receiver");
    let port: u16 = receiver.local_addr().expect("receiver address").port();
    let rule: String = format!("udp:127.0.0.1:{port}");
    let denied: Result<(), ErrorCode> = Err(ErrorCode::PermissionDenied);
    for daemon in [daemon_blocking(&rule), daemon_allowing(&rule)] {
        let datagram: i32 =
            socket(&daemon, AddressFamily::Inet, SocketType::Datagram, Protocol::Udp)
                .expect("create a datagram socket");
        assert_eq!(sendto(&daemon, datagram, b"ping", &ipv4([0; 4], port)), denied, "sendto()");
        assert_eq!(connect(&daemon, datagram, &ipv4([0; 4], port)), denied, "connect()");
        close(&daemon, datagram).expect("close the datagram socket");
    }
}

/// IPv6 loopback address.
const LOOPBACK6: [u8; 16] = ::std::net::Ipv6Addr::LOCALHOST.octets();

/// Returns the IPv4-mapped IPv6 address of the IPv4 address `octets`.
fn mapped(octets: [u8; 4]) -> [u8; 16] {
    ::std::net::Ipv4Addr::from(octets).to_ipv6_mapped().octets()
}

/// Tests that IPv6 rules govern IPv6 destinations: an allow rule for a TCP port of `::1` permits a
/// connection to it, but not to another port of `::1`, nor to the same port of `127.0.0.1`, and a
/// block rule for a UDP port of `::1` denies datagrams and connections to it with `EACCES`, but not
/// datagrams to another port. The test does nothing on a host without IPv6.
#[test]
fn ipv6_destinations_follow_ipv6_rules() {
    let Ok(listener) = TcpListener::bind("[::1]:0") else {
        eprintln!("skipping the test: the host has no IPv6 loopback address");
        return;
    };
    let port: u16 = listener.local_addr().expect("listener address").port();
    let other_port: u16 = port.checked_add(1).unwrap_or(port - 1);
    let denied: Result<(), ErrorCode> = Err(ErrorCode::PermissionDenied);
    let daemon: NetworkDaemon = daemon_allowing(&format!("tcp:[::1]:{port}"));
    let stream: i32 = socket(&daemon, AddressFamily::Inet6, SocketType::Stream, Protocol::Tcp)
        .expect("create an IPv6 stream socket");
    assert_eq!(connect(&daemon, stream, &ipv6(LOOPBACK6, other_port)), denied, "another port");
    connect(&daemon, stream, &ipv6(LOOPBACK6, port)).expect("connect to the allowed endpoint");
    close(&daemon, stream).expect("close the stream socket");
    let stream: i32 = socket(&daemon, AddressFamily::Inet, SocketType::Stream, Protocol::Tcp)
        .expect("create an IPv4 stream socket");
    assert_eq!(connect(&daemon, stream, &loopback(port)), denied, "127.0.0.1 is another address");
    close(&daemon, stream).expect("close the stream socket");

    let blocked: UdpSocket = UdpSocket::bind("[::1]:0").expect("bind a receiver");
    let open: UdpSocket = UdpSocket::bind("[::1]:0").expect("bind another receiver");
    open.set_read_timeout(Some(RETURN_TIMEOUT))
        .expect("set the read timeout");
    let blocked_port: u16 = blocked.local_addr().expect("receiver address").port();
    let open_port: u16 = open.local_addr().expect("receiver address").port();
    let daemon: NetworkDaemon = daemon_blocking(&format!("udp:[::1]:{blocked_port}"));
    let datagram: i32 = socket(&daemon, AddressFamily::Inet6, SocketType::Datagram, Protocol::Udp)
        .expect("create an IPv6 datagram socket");
    let destination: SocketAddress = ipv6(LOOPBACK6, blocked_port);
    assert_eq!(sendto(&daemon, datagram, b"ping", &destination), denied, "sendto()");
    assert_eq!(connect(&daemon, datagram, &destination), denied, "connect()");
    sendto(&daemon, datagram, b"ping", &ipv6(LOOPBACK6, open_port)).expect("send to another port");
    let mut buffer: [u8; 8] = [0; 8];
    let count: usize = open.recv(&mut buffer).expect("receive the datagram");
    assert_eq!(&buffer[..count], b"ping", "the other receiver should get the datagram");
    close(&daemon, datagram).expect("close the datagram socket");
}

/// Tests that an IPv6 socket cannot bypass the rules for an IPv4 destination: a block rule for a
/// TCP port of `127.0.0.1` denies a connection of an IPv6 socket to it with `EACCES`, through its
/// IPv4-mapped address `::ffff:127.0.0.1` as through its IPv4 address, while an allow rule for it
/// lets the connection reach the host.
#[test]
fn ipv6_sockets_match_the_ipv4_rules_of_ipv4_destinations() {
    let listener: TcpListener = TcpListener::bind("127.0.0.1:0").expect("bind a listener");
    let port: u16 = listener.local_addr().expect("listener address").port();
    let rule: String = format!("tcp:127.0.0.1:{port}");
    let destinations: [SocketAddress; 2] = [ipv6(mapped([127, 0, 0, 1]), port), loopback(port)];
    let denied: Result<(), ErrorCode> = Err(ErrorCode::PermissionDenied);
    let daemon: NetworkDaemon = daemon_blocking(&rule);
    for destination in &destinations {
        let Ok(stream) = socket(&daemon, AddressFamily::Inet6, SocketType::Stream, Protocol::Tcp)
        else {
            eprintln!("skipping the test: the host has no IPv6 sockets");
            return;
        };
        assert_eq!(connect(&daemon, stream, destination), denied, "connect() to {destination:?}");
        close(&daemon, stream).expect("close the stream socket");
    }
    // Whether the IPv6 socket then reaches the IPv4 destination is up to the host.
    let daemon: NetworkDaemon = daemon_allowing(&rule);
    let stream: i32 = socket(&daemon, AddressFamily::Inet6, SocketType::Stream, Protocol::Tcp)
        .expect("create an IPv6 stream socket");
    let connected: Result<(), ErrorCode> = connect(&daemon, stream, &destinations[0]);
    assert_ne!(connected, denied, "connect() to the allowed endpoint through its mapped address");
    close(&daemon, stream).expect("close the stream socket");
}

/// Tests that the unspecified IPv6 address `::`, which Linux sends to `::1`, its IPv4-mapped form
/// `::ffff:0.0.0.0`, which it sends to `127.0.0.1`, and an `AF_UNIX` destination are denied to IPv6
/// sockets with `EACCES` under any restriction, even one that permits the endpoint, as `0.0.0.0` is.
#[test]
fn unspecified_and_unix_destinations_of_ipv6_sockets_are_denied_under_restrictions() {
    let path: SocketAddress = SocketAddress::try_from(&SocketAddr::Unix(SocketAddrUnix::new("s")))
        .expect("a Unix address should encode");
    let destinations: [SocketAddress; 3] = [ipv6([0; 16], 8080), ipv6(mapped([0; 4]), 8080), path];
    let denied: Result<(), ErrorCode> = Err(ErrorCode::PermissionDenied);
    for rule in ["tcp:[::1]:8080", "tcp:127.0.0.1:8080", "[::/0]"] {
        for daemon in [daemon_allowing(rule), daemon_blocking(rule)] {
            for typ in [SocketType::Stream, SocketType::Datagram] {
                let info: EndpointInfo = EndpointInfo::new(AddressFamily::Inet6, typ, Protocol::Ip);
                let sockfd: i32 = socket_recorded_as(&daemon, info);
                for destination in &destinations {
                    let connected: Result<(), ErrorCode> = connect(&daemon, sockfd, destination);
                    assert_eq!(connected, denied, "connect() to {destination:?} under {rule}");
                    let sent: Result<(), ErrorCode> = sendto(&daemon, sockfd, b"ping", destination);
                    assert_eq!(sent, denied, "sendto() to {destination:?} under {rule}");
                }
                close(&daemon, sockfd).expect("close the socket");
            }
        }
    }
}

/// Returns IPv4 addresses of the local host: aliases in the loopback block, the address from which
/// the host sends to a remote destination, if any, which routing finds, and those of its interfaces.
fn local_host_addresses() -> Vec<[u8; 4]> {
    let mut addresses: Vec<[u8; 4]> = vec![[127, 0, 0, 1], [127, 0, 0, 2], [127, 1, 2, 3]];
    // Connecting a UDP socket sends nothing: it only picks the route and the source address.
    let socket: UdpSocket = UdpSocket::bind("0.0.0.0:0").expect("bind a socket");
    if let (Ok(()), Ok(::std::net::SocketAddr::V4(source))) =
        (socket.connect("192.0.2.1:9"), socket.local_addr())
    {
        addresses.push(source.ip().octets());
    }
    let interfaces: Vec<::std::net::IpAddr> = ::net_backend::filter::interface_addresses()
        .expect("the host should list the addresses of its interfaces");
    addresses.extend(interfaces.into_iter().filter_map(|addr| match addr {
        ::std::net::IpAddr::V4(addr) if !addr.is_loopback() => Some(addr.octets()),
        _ => None,
    }));
    addresses
}

/// Tests that a block rule for the local host denies a service of the host through every address
/// of the local host with `EACCES`, but no other service.
#[test]
fn local_host_block_rule_covers_every_local_address() {
    // A socket bound to a port of every address, without listening, keeps other services off it.
    let reserver: NetworkDaemon = unrestricted();
    let reserved: i32 = tcp_socket(&reserver);
    bind(&reserver, reserved, &ipv4([0; 4], 0)).expect("reserve a port");
    let port: u16 = local_port(&reserver, reserved);
    let other: TcpListener = TcpListener::bind("127.0.0.1:0").expect("bind another listener");
    let other_port: u16 = other.local_addr().expect("listener address").port();
    let daemon: NetworkDaemon = daemon_blocking(&format!("tcp:host:{port}"));

    for octets in local_host_addresses() {
        let stream: i32 = socket(&daemon, AddressFamily::Inet, SocketType::Stream, Protocol::Tcp)
            .expect("create a stream socket");
        let connected: Result<(), ErrorCode> = connect(&daemon, stream, &ipv4(octets, port));
        assert_eq!(connected, Err(ErrorCode::PermissionDenied), "connect() to {octets:?}");
        close(&daemon, stream).expect("close the stream socket");
    }
    let stream: i32 = socket(&daemon, AddressFamily::Inet, SocketType::Stream, Protocol::Tcp)
        .expect("create a stream socket");
    connect(&daemon, stream, &loopback(other_port)).expect("connect to another service");
    close(&daemon, stream).expect("close the stream socket");
    close(&reserver, reserved).expect("close the reserved socket");
}

/// Tests that an allow rule for the local host permits a service of the host through every address
/// of the local host, but no other service.
#[test]
fn local_host_allow_rule_covers_every_local_address() {
    let receiver: UdpSocket = UdpSocket::bind("127.0.0.1:0").expect("bind a receiver");
    let port: u16 = receiver.local_addr().expect("receiver address").port();
    let daemon: NetworkDaemon = daemon_allowing(&format!("udp:host:{port}"));

    let datagram: i32 = socket(&daemon, AddressFamily::Inet, SocketType::Datagram, Protocol::Udp)
        .expect("create a datagram socket");
    // A datagram to the loopback address reaches the receiver.
    sendto(&daemon, datagram, b"ping", &loopback(port)).expect("sendto() to the receiver");
    receiver
        .set_read_timeout(Some(RETURN_TIMEOUT))
        .expect("set the read timeout");
    let mut buffer: [u8; 8] = [0; 8];
    let (count, _): (usize, ::std::net::SocketAddr) = receiver
        .recv_from(&mut buffer)
        .expect("receive the datagram");
    assert_eq!(&buffer[..count], b"ping", "the receiver should get the datagram");
    let other: UdpSocket = UdpSocket::bind("127.0.0.1:0").expect("bind another receiver");
    let other_port: u16 = other.local_addr().expect("receiver address").port();
    let sent: Result<(), ErrorCode> = sendto(&daemon, datagram, b"ping", &loopback(other_port));
    assert_eq!(sent, Err(ErrorCode::PermissionDenied), "sendto() to another port");
    connect(&daemon, datagram, &loopback(port)).expect("connect() to the receiver");
    // A connected socket that sends to an explicit destination is checked as well.
    let sent: Result<(), ErrorCode> = sendto(&daemon, datagram, b"ping", &loopback(other_port));
    assert_eq!(sent, Err(ErrorCode::PermissionDenied), "sendto() to another port, connected");
    // The policy permits the other addresses too. Another process may own the port at them, so the
    // socket connects to them, which sends nothing; the host may still fail such a connection.
    for octets in local_host_addresses() {
        let connected: Result<(), ErrorCode> = connect(&daemon, datagram, &ipv4(octets, port));
        assert_ne!(connected, Err(ErrorCode::PermissionDenied), "connect() to {octets:?}");
    }
    close(&daemon, datagram).expect("close the datagram socket");
}

/// Tests that a block rule for the local host denies a service of the host to IPv6 sockets with
/// `EACCES` through every IPv6 address of the local host: `::1`, the IPv6 addresses of its
/// interfaces, and the IPv4-mapped addresses of its IPv4 ones.
#[test]
fn local_host_block_rule_covers_every_ipv6_local_address() {
    let daemon: NetworkDaemon = daemon_blocking("tcp:host:8080");
    let mut destinations: Vec<[u8; 16]> = vec![LOOPBACK6];
    destinations.extend(local_host_addresses().into_iter().map(mapped));
    let interfaces: Vec<::std::net::IpAddr> = ::net_backend::filter::interface_addresses()
        .expect("the host should list the addresses of its interfaces");
    destinations.extend(interfaces.into_iter().filter_map(|addr| match addr {
        ::std::net::IpAddr::V6(addr) => Some(addr.octets()),
        ::std::net::IpAddr::V4(_) => None,
    }));
    let info: EndpointInfo =
        EndpointInfo::new(AddressFamily::Inet6, SocketType::Stream, Protocol::Tcp);
    for octets in destinations {
        let stream: i32 = socket_recorded_as(&daemon, info);
        let connected: Result<(), ErrorCode> = connect(&daemon, stream, &ipv6(octets, 8080));
        assert_eq!(connected, Err(ErrorCode::PermissionDenied), "connect() to {octets:?}");
        close(&daemon, stream).expect("close the stream socket");
    }
}

/// Tests the startup warning of a block rule for one loopback address, with its rule for `host`.
#[test]
fn startup_warns_of_block_rules_for_one_local_address() {
    let block: [String; 2] = ["tcp:127.0.0.1:8080".to_string(), "127.0.0.0/8".to_string()];
    let filter: HostFilter = HostFilter::from_lists(&[], &block, false).expect("valid rules");
    let warnings: Vec<String> = NetworkDaemon::startup_warnings(&filter);
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("block rule tcp:127.0.0.1:8080 "), "{warnings:?}");
    assert!(warnings[0].contains("block tcp:host:8080, which covers "), "{warnings:?}");
}
//==================================================================================================
// Socket Addresses
//==================================================================================================

/// Returns `message` with the byte at `index` of the encoding of `address`, which it carries, set
/// to `value`.
fn corrupt(mut message: Message, address: &SocketAddress, index: usize, value: u8) -> Message {
    let mut syscall_msg: SystemCallMessage = SystemCallMessage::try_from_bytes(message.payload)
        .expect("the request should carry a system call message");
    let offset: usize = syscall_msg
        .payload
        .windows(SocketAddress::SIZE)
        .position(|bytes| bytes == address.to_bytes())
        .expect("the request should carry the address");
    syscall_msg.payload[offset + index] = value;
    message.payload = syscall_msg.into_bytes();
    message
}

/// Tests that a request whose address has a length that is not valid for its family fails with
/// `EINVAL`, and one whose address has an unsupported family fails with `EAFNOSUPPORT`, before it
/// reaches the host, even if the policy allows everything.
#[test]
fn malformed_addresses_are_rejected() {
    let daemon: NetworkDaemon = unrestricted();
    let datagram: i32 = socket(&daemon, AddressFamily::Inet, SocketType::Datagram, Protocol::Udp)
        .expect("create a datagram socket");
    let address: SocketAddress = loopback(9);
    for (index, value, expected) in [
        (0, 15, ErrorCode::InvalidArgument),
        (0, 29, ErrorCode::InvalidArgument),
        (1, 3, ErrorCode::AddressFamilyNotSupported),
    ] {
        let bind: Message = BindSocketRequest::build(tid(), datagram, &address);
        let bind: Result<SystemCallMessage, ErrorCode> =
            call(&daemon, corrupt(bind, &address, index, value));
        assert_eq!(bind.err(), Some(expected), "bind() with byte {index} set to {value}");
        let connect: Message = ConnectSocketRequest::build(tid(), datagram, &address);
        let connect: Result<SystemCallMessage, ErrorCode> =
            call(&daemon, corrupt(connect, &address, index, value));
        assert_eq!(connect.err(), Some(expected), "connect() with byte {index} set to {value}");
        let sendto: Message = corrupt(
            SendToSocketRequest::build(tid(), datagram, 0, &address),
            &address,
            index,
            value,
        );
        let syscall_msg: SystemCallMessage = SystemCallMessage::try_from_bytes(sendto.payload)
            .expect("the request should carry a system call message");
        let status: i32 = daemon
            .handle_sendto(sendto.source, syscall_msg, b"ping")
            .expect("networkd should answer the request")
            .status;
        assert_eq!(ErrorCode::try_from(status).ok(), Some(expected), "sendto() with {index}");
    }
    close(&daemon, datagram).expect("close the datagram socket");
}

/// Tests that complete IPv6 socket addresses cross networkd and the host without truncation: a
/// datagram socket binds to the IPv6 loopback address, reports it, and exchanges datagrams with a
/// host socket. The test does nothing on a host without IPv6.
#[test]
fn ipv6_addresses_cross_networkd_unchanged() {
    let Ok(peer) = UdpSocket::bind("[::1]:0") else {
        eprintln!("skipping the test: the host has no IPv6 loopback address");
        return;
    };
    peer.set_read_timeout(Some(RETURN_TIMEOUT))
        .expect("set the read timeout");
    let peer_port: u16 = peer.local_addr().expect("peer address").port();
    let mut loopback6: [u8; 16] = [0; 16];
    loopback6[15] = 1;

    let daemon: NetworkDaemon = unrestricted();
    let datagram: i32 = socket(&daemon, AddressFamily::Inet6, SocketType::Datagram, Protocol::Udp)
        .expect("create an IPv6 datagram socket");
    call(&daemon, BindSocketRequest::build(tid(), datagram, &ipv6(loopback6, 0))).expect("bind");
    let response: SystemCallMessage =
        call(&daemon, GetSockNameRequest::build(tid(), datagram)).expect("getsockname");
    let local: SocketAddress = GetSockNameResponse::from_bytes(response.payload)
        .address()
        .expect("the response should carry a valid address");
    let local: sockaddr_in6 = sockaddr_in6::try_from(&local).expect("the address is IPv6");
    assert_eq!(local.sin6_addr.s6_addr, loopback6, "the local address should be ::1");
    let port: u16 = u16::from_be(local.sin6_port);
    assert_ne!(port, 0, "the socket should have a port");

    sendto(&daemon, datagram, b"ping", &ipv6(loopback6, peer_port)).expect("send to the peer");
    let mut buffer: [u8; 8] = [0; 8];
    let (count, source): (usize, ::std::net::SocketAddr) =
        peer.recv_from(&mut buffer).expect("receive the datagram");
    assert_eq!(&buffer[..count], b"ping", "the peer should receive the datagram");
    assert_eq!(source.port(), port, "the datagram should come from the socket");

    peer.send_to(b"pong", source).expect("send to the socket");
    let request: Message = ReceiveFromSocketRequest::build(tid(), datagram, 8, 0, false);
    let syscall_msg: SystemCallMessage = SystemCallMessage::try_from_bytes(request.payload)
        .expect("the request should carry a system call message");
    let (response, data): (Message, Vec<u8>) = daemon.handle_recvfrom(request.source, syscall_msg);
    assert_eq!({ response.status }, 0, "recvfrom() should succeed");
    assert_eq!(data, b"pong", "the socket should receive the datagram");
    let response: SystemCallMessage = SystemCallMessage::try_from_bytes(response.payload)
        .expect("the response should carry a system call message");
    let source: SocketAddress = ReceiveFromSocketResponse::from_bytes(response.payload)
        .address()
        .expect("the response should carry a valid address");
    assert_eq!(source, ipv6(loopback6, peer_port), "the source should be the complete address");
    close(&daemon, datagram).expect("close the datagram socket");
}

//==================================================================================================
// Ingress Policy
//==================================================================================================

/// Returns a network daemon that permits every egress, and exposes the guest endpoints that
/// `ingress` permits.
fn daemon_exposing(ingress: HostIngress) -> NetworkDaemon {
    NetworkDaemon::new(HostFilter::allow_all(), ingress).expect("networkd")
}

/// Creates a TCP socket through `daemon`, and returns its guest descriptor.
fn tcp_socket(daemon: &NetworkDaemon) -> i32 {
    socket(daemon, AddressFamily::Inet, SocketType::Stream, Protocol::Tcp)
        .expect("create a stream socket")
}

/// Creates a UDP socket through `daemon`, and returns its guest descriptor.
fn udp_socket(daemon: &NetworkDaemon) -> i32 {
    socket(daemon, AddressFamily::Inet, SocketType::Datagram, Protocol::Udp)
        .expect("create a datagram socket")
}

/// Binds the socket `sockfd` to `addr` through `daemon`.
fn bind(daemon: &NetworkDaemon, sockfd: i32, addr: &SocketAddress) -> Result<(), ErrorCode> {
    call(daemon, BindSocketRequest::build(tid(), sockfd, addr)).map(|_| ())
}

/// Makes the socket `sockfd` listen through `daemon`.
fn listen(daemon: &NetworkDaemon, sockfd: i32) -> Result<(), ErrorCode> {
    call(daemon, ListenSocketRequest::build(tid(), sockfd, 1)).map(|_| ())
}

/// Returns the port to which the socket `sockfd` is bound, through `daemon`.
fn local_port(daemon: &NetworkDaemon, sockfd: i32) -> u16 {
    let response: SystemCallMessage =
        call(daemon, GetSockNameRequest::build(tid(), sockfd)).expect("getsockname");
    let local: SocketAddress = GetSockNameResponse::from_bytes(response.payload)
        .address()
        .expect("the response should carry a valid address");
    as_ipv4(&local).port()
}

/// Binds a Unix socket to a path through `daemon`, and returns the result.
///
/// The host may not let the tests create Unix sockets, but the ingress policy denies the bind before
/// it reaches the host, so a TCP socket stands in for the Unix one (see `socket_recorded_as()`).
fn bind_unix_socket(daemon: &NetworkDaemon) -> Result<(), ErrorCode> {
    let unix: EndpointInfo =
        EndpointInfo::new(AddressFamily::Unix, SocketType::Stream, Protocol::Ip);
    let sockfd: i32 = socket_recorded_as(daemon, unix);
    let path: SocketAddress = SocketAddress::try_from(&SocketAddr::Unix(SocketAddrUnix::new("s")))
        .expect("a Unix address should encode");
    let bound: Result<(), ErrorCode> = bind(daemon, sockfd, &path);
    close(daemon, sockfd).expect("close the socket");
    bound
}

/// Tests that the default ingress policy keeps the guest from exposing an endpoint, with `EACCES`:
/// no socket listens, not even on the loopback address, no UDP socket binds to a port, and no Unix
/// socket binds. Binds that expose nothing still succeed.
#[test]
fn default_ingress_exposes_no_endpoint() {
    let daemon: NetworkDaemon = daemon_exposing(HostIngress::default());
    let denied: Result<(), ErrorCode> = Err(ErrorCode::PermissionDenied);

    let stream: i32 = tcp_socket(&daemon);
    bind(&daemon, stream, &loopback(0)).expect("a TCP socket should bind");
    assert_eq!(listen(&daemon, stream), denied, "listen() on the loopback address");
    close(&daemon, stream).expect("close the stream socket");

    let datagram: i32 = udp_socket(&daemon);
    assert_eq!(bind(&daemon, datagram, &loopback(9)), denied, "bind() to a UDP port");
    bind(&daemon, datagram, &loopback(0)).expect("bind to the ephemeral UDP port");
    close(&daemon, datagram).expect("close the datagram socket");

    assert_eq!(bind_unix_socket(&daemon), denied, "bind() of a Unix socket");
}

/// Tests that outbound traffic keeps working under the default ingress policy: a TCP connection to
/// a host service carries data both ways, and a UDP socket that sends first, and so binds to an
/// ephemeral port, receives the reply.
#[test]
fn default_ingress_keeps_outbound_traffic() {
    let daemon: NetworkDaemon = daemon_exposing(HostIngress::default());

    let listener: TcpListener = TcpListener::bind("127.0.0.1:0").expect("bind a listener");
    let port: u16 = listener.local_addr().expect("listener address").port();
    let stream: i32 = tcp_socket(&daemon);
    connect(&daemon, stream, &loopback(port)).expect("connect to the host service");
    let (mut peer, _): (TcpStream, ::std::net::SocketAddr) =
        listener.accept().expect("accept the connection");
    peer.write_all(b"pong").expect("reply to the guest");
    assert_eq!(recv(&daemon, stream), Ok(4), "the guest should receive the reply");
    close(&daemon, stream).expect("close the stream socket");

    let host: UdpSocket = UdpSocket::bind("127.0.0.1:0").expect("bind a host socket");
    host.set_read_timeout(Some(RETURN_TIMEOUT))
        .expect("set the read timeout");
    let port: u16 = host.local_addr().expect("host socket address").port();
    let datagram: i32 = udp_socket(&daemon);
    sendto(&daemon, datagram, b"ping", &loopback(port)).expect("send to the host socket");
    let mut buffer: [u8; 8] = [0; 8];
    let (count, source): (usize, ::std::net::SocketAddr) =
        host.recv_from(&mut buffer).expect("receive the datagram");
    assert_eq!(&buffer[..count], b"ping", "the host socket should receive the datagram");
    host.send_to(b"pong", source).expect("reply to the guest");
    assert_eq!(recv(&daemon, datagram), Ok(4), "the guest should receive the reply");
    close(&daemon, datagram).expect("close the datagram socket");
}

/// Tests that the loopback ingress policy exposes TCP and UDP endpoints on the loopback address,
/// which the host reaches, but no endpoint on the wildcard address or on another address, and no
/// Unix endpoint, with `EACCES`.
#[test]
fn loopback_ingress_exposes_loopback_endpoints_only() {
    let daemon: NetworkDaemon = daemon_exposing(HostIngress::Loopback);
    let denied: Result<(), ErrorCode> = Err(ErrorCode::PermissionDenied);

    let listener: i32 = tcp_socket(&daemon);
    bind(&daemon, listener, &loopback(0)).expect("bind to the loopback address");
    listen(&daemon, listener).expect("listen on the loopback address");
    let port: u16 = local_port(&daemon, listener);
    TcpStream::connect(("127.0.0.1", port)).expect("the host should reach the listener");
    close(&daemon, listener).expect("close the listener");

    // Listening on an unbound socket would bind it to the wildcard address.
    let wildcard: i32 = tcp_socket(&daemon);
    bind(&daemon, wildcard, &ipv4([0; 4], 0)).expect("bind to the wildcard address");
    assert_eq!(listen(&daemon, wildcard), denied, "listen() on the wildcard address");
    let unbound: i32 = tcp_socket(&daemon);
    assert_eq!(listen(&daemon, unbound), denied, "listen() on an unbound socket");
    for sockfd in [wildcard, unbound] {
        close(&daemon, sockfd).expect("close the stream socket");
    }

    let datagram: i32 = udp_socket(&daemon);
    let wildcard: SocketAddress = ipv4([0; 4], 9);
    assert_eq!(bind(&daemon, datagram, &wildcard), denied, "bind() to the wildcard address");
    let other: SocketAddress = ipv4([192, 0, 2, 1], 9);
    assert_eq!(bind(&daemon, datagram, &other), denied, "bind() to a non-loopback address");
    let host: UdpSocket = UdpSocket::bind("127.0.0.1:0").expect("bind a host socket");
    let port: u16 = {
        // Release a port of the loopback address for the guest.
        let free: UdpSocket = UdpSocket::bind("127.0.0.1:0").expect("find a free port");
        free.local_addr().expect("free port").port()
    };
    bind(&daemon, datagram, &loopback(port)).expect("bind to a port of the loopback address");
    host.send_to(b"ping", ("127.0.0.1", port))
        .expect("send to the guest");
    assert_eq!(recv(&daemon, datagram), Ok(4), "the guest should receive the datagram");
    close(&daemon, datagram).expect("close the datagram socket");

    assert_eq!(bind_unix_socket(&daemon), denied, "bind() of a Unix socket");
}

/// Tests that, under the loopback ingress policy, `listen()` excludes the calls that may change the
/// address of its socket, which share it: it fails with `EINVAL` while one runs, as on Linux while
/// the socket connects, and `bind()`, `connect()` and `shutdown()` wait for it.
#[test]
fn loopback_ingress_serializes_listen_and_address_changes() {
    let daemon: Arc<NetworkDaemon> = Arc::new(daemon_exposing(HostIngress::Loopback));
    let host: TcpListener = TcpListener::bind("127.0.0.1:0").expect("bind a host listener");
    let port: u16 = host.local_addr().expect("listener address").port();
    let stream: i32 = tcp_socket(&daemon);
    let endpoint: crate::endpoint::PinnedEndpoint<'_> = daemon
        .endpoints
        .pin(&daemon.backend, stream - SOCKET_FD_BASE)
        .expect("pin the socket");

    // A call that may change the address holds it for reading, as a connect() in flight does.
    let changing: ::std::sync::RwLockReadGuard<'_, ()> =
        endpoint.address_lock().read().expect("lock the address");
    bind(&daemon, stream, &loopback(0)).expect("bind() should share the address");
    assert_eq!(listen(&daemon, stream), Err(ErrorCode::InvalidArgument), "listen()");
    drop(changing);

    // A listen() holds it for writing from its check to its listen.
    let listening: ::std::sync::RwLockWriteGuard<'_, ()> =
        endpoint.address_lock().write().expect("lock the address");
    let shutdown: Message = ShutdownSocketRequest::build(tid(), stream, Shutdown::ReadWrite);
    let calls: Vec<mpsc::Receiver<Result<(), ErrorCode>>> = vec![
        spawn_call(&daemon, move |daemon| bind(daemon, stream, &loopback(0))),
        spawn_call(&daemon, move |daemon| connect(daemon, stream, &loopback(port))),
        spawn_call(&daemon, move |daemon| call(daemon, shutdown).map(|_| ())),
    ];
    thread::sleep(BLOCK_DELAY);
    for (index, waiting) in calls.iter().enumerate() {
        assert!(waiting.try_recv().is_err(), "call {index} should wait for the listen()");
    }
    drop(listening);
    for waiting in calls {
        assert!(waiting.recv_timeout(RETURN_TIMEOUT).is_ok(), "the call should return");
    }
    close(&daemon, stream).expect("close the stream socket");
}

/// Receives a datagram from the socket `sockfd` through `daemon` into a buffer of `count` bytes,
/// with `flags`, and returns the bytes that arrived, with their source, or the error of the call.
fn recvfrom_with(
    daemon: &NetworkDaemon,
    sockfd: i32,
    count: u32,
    flags: i32,
) -> Result<(Vec<u8>, SocketAddress), ErrorCode> {
    let request: Message = ReceiveFromSocketRequest::build(tid(), sockfd, count, flags, false);
    let syscall_msg: SystemCallMessage = SystemCallMessage::try_from_bytes(request.payload)
        .expect("the request should carry a system call message");
    let (response, data): (Message, Vec<u8>) = daemon.handle_recvfrom(request.source, syscall_msg);
    if response.status != 0 {
        return Err(ErrorCode::try_from(response.status).expect("an error code"));
    }
    let response: SystemCallMessage = SystemCallMessage::try_from_bytes(response.payload)
        .expect("the response should carry a system call message");
    let source: SocketAddress = ReceiveFromSocketResponse::from_bytes(response.payload)
        .address()
        .expect("the response should carry a valid address");
    Ok((data, source))
}

/// Tests that, under the default policy and under `loopback`, a UDP socket bound to an ephemeral
/// port of the wildcard address, by its first send or explicitly, receives only the replies of its
/// destinations: a datagram from another source, which arrives first, is discarded, whether the
/// guest receives with or without its source, or peeks at it. Under `any`, it arrives.
#[test]
fn unsolicited_datagrams_reach_exposed_sockets_only() {
    let unsolicited: &[u8] = b"unsolicited";
    for (ingress, explicit) in [
        (HostIngress::Deny, false),
        (HostIngress::Deny, true),
        (HostIngress::Loopback, false),
        (HostIngress::Loopback, true),
        (HostIngress::Any, false),
    ] {
        let daemon: NetworkDaemon = daemon_exposing(ingress);
        let peer: UdpSocket = UdpSocket::bind("127.0.0.1:0").expect("bind the peer");
        peer.set_read_timeout(Some(RETURN_TIMEOUT))
            .expect("set the read timeout");
        let stranger: UdpSocket = UdpSocket::bind("127.0.0.1:0").expect("bind a stranger");
        let peer_port: u16 = peer.local_addr().expect("peer address").port();
        let datagram: i32 = udp_socket(&daemon);
        if explicit {
            bind(&daemon, datagram, &ipv4([0; 4], 0)).expect("bind to an ephemeral port");
        }
        sendto(&daemon, datagram, b"ping", &loopback(peer_port)).expect("send to the peer");
        let mut buffer: [u8; 8] = [0; 8];
        let (_, guest): (usize, ::std::net::SocketAddr) = peer
            .recv_from(&mut buffer)
            .expect("receive the datagram of the guest");
        for _ in 0..3 {
            stranger
                .send_to(unsolicited, guest)
                .expect("send an unsolicited datagram");
            peer.send_to(b"pong", guest).expect("reply to the guest");
        }

        let case: String = format!("{ingress:?}, explicit bind: {explicit}");
        let expected: &[u8] = if ingress == HostIngress::Any {
            unsolicited
        } else {
            b"pong"
        };
        assert_eq!(recv(&daemon, datagram), Ok(expected.len() as u32), "recv() ({case})");
        let (peeked, source): (Vec<u8>, SocketAddress) =
            recvfrom_with(&daemon, datagram, 16, message_flags::MSG_PEEK).expect("peek");
        assert_eq!(peeked, b"pong", "peek ({case})");
        assert_eq!(as_ipv4(&source).port(), peer_port, "source of the peek ({case})");
        let (received, _): (Vec<u8>, SocketAddress) =
            recvfrom_with(&daemon, datagram, 16, 0).expect("recvfrom()");
        assert_eq!(received, b"pong", "the peeked datagram should stay queued ({case})");
        let (received, _): (Vec<u8>, SocketAddress) =
            recvfrom_with(&daemon, datagram, 16, 0).expect("recvfrom()");
        assert_eq!(received, expected, "recvfrom() ({case})");
        close(&daemon, datagram).expect("close the datagram socket");
    }
}

/// Tests that a connected UDP socket receives the datagrams of its peer under the default policy,
/// truncated to the buffer of the guest if they do not fit, as POSIX requires, on every host.
#[test]
fn connected_datagram_socket_receives_its_peer() {
    let daemon: NetworkDaemon = daemon_exposing(HostIngress::default());
    let peer: UdpSocket = UdpSocket::bind("127.0.0.1:0").expect("bind the peer");
    let peer_port: u16 = peer.local_addr().expect("peer address").port();
    let datagram: i32 = udp_socket(&daemon);
    connect(&daemon, datagram, &loopback(peer_port)).expect("connect to the peer");
    let guest_port: u16 = local_port(&daemon, datagram);
    for _ in 0..2 {
        peer.send_to(b"pong", ("127.0.0.1", guest_port))
            .expect("send to the guest");
    }
    assert_eq!(recv(&daemon, datagram), Ok(4), "the guest should receive the datagram");
    let (received, _): (Vec<u8>, SocketAddress) =
        recvfrom_with(&daemon, datagram, 2, 0).expect("recvfrom()");
    assert_eq!(received, b"po", "the datagram should be truncated to the buffer");
    close(&daemon, datagram).expect("close the datagram socket");
}

/// Tests that a receive that does not wait, as the guest sends them, discards the datagrams of other
/// sources than the destinations of a UDP socket, and fails with `EAGAIN` once no datagram is
/// queued, or once it discarded `MAX_DISCARDS` of them, so that it answers at once however many
/// arrive, under the default policy.
#[test]
fn receives_that_do_not_wait_discard_unsolicited_datagrams() {
    let daemon: NetworkDaemon = daemon_exposing(HostIngress::default());
    let peer: UdpSocket = UdpSocket::bind("127.0.0.1:0").expect("bind the peer");
    let stranger: UdpSocket = UdpSocket::bind("127.0.0.1:0").expect("bind a stranger");
    let peer_port: u16 = peer.local_addr().expect("peer address").port();
    let datagram: i32 = udp_socket(&daemon);
    sendto(&daemon, datagram, b"ping", &loopback(peer_port)).expect("send to the peer");
    let guest: (&str, u16) = ("127.0.0.1", local_port(&daemon, datagram));
    for _ in 0..=dispatch::MAX_DISCARDS {
        stranger
            .send_to(b"unsolicited", guest)
            .expect("send an unsolicited datagram");
    }
    peer.send_to(b"pong", guest).expect("reply to the guest");
    thread::sleep(BLOCK_DELAY);
    let receive = || recvfrom_with(&daemon, datagram, 16, message_flags::MSG_DONTWAIT);
    assert_eq!(receive().map(|(data, _)| data), Err(ErrorCode::TryAgain), "first receive");
    assert_eq!(receive().map(|(data, _)| data), Ok(b"pong".to_vec()), "second receive");
    assert_eq!(receive().map(|(data, _)| data), Err(ErrorCode::TryAgain), "third receive");
    close(&daemon, datagram).expect("close the datagram socket");
}

/// Tests that, under `loopback`, a UDP socket that a send bound to the wildcard address discards
/// the datagrams that another source sent it before it connected to a loopback peer, although the
/// connection gives it a loopback address on Linux: only a bind to a loopback address exposes it.
#[test]
fn connecting_to_loopback_exposes_no_datagram_socket() {
    let daemon: NetworkDaemon = daemon_exposing(HostIngress::Loopback);
    let peer: UdpSocket = UdpSocket::bind("127.0.0.1:0").expect("bind the peer");
    peer.set_read_timeout(Some(RETURN_TIMEOUT))
        .expect("set the read timeout");
    let stranger: UdpSocket = UdpSocket::bind("127.0.0.1:0").expect("bind a stranger");
    let peer_port: u16 = peer.local_addr().expect("peer address").port();
    let datagram: i32 = udp_socket(&daemon);
    sendto(&daemon, datagram, b"ping", &loopback(peer_port)).expect("send to the peer");
    let mut buffer: [u8; 8] = [0; 8];
    let (_, guest): (usize, ::std::net::SocketAddr) = peer
        .recv_from(&mut buffer)
        .expect("receive the datagram of the guest");
    stranger
        .send_to(b"unsolicited", guest)
        .expect("send an unsolicited datagram");
    // The datagram of the stranger is queued before the connection.
    thread::sleep(BLOCK_DELAY);
    connect(&daemon, datagram, &loopback(peer_port)).expect("connect to the peer");
    peer.send_to(b"pong", guest).expect("reply to the guest");
    let (received, _): (Vec<u8>, SocketAddress) =
        recvfrom_with(&daemon, datagram, 16, 0).expect("recvfrom()");
    assert_eq!(received, b"pong", "the guest should receive only the reply");
    close(&daemon, datagram).expect("close the datagram socket");
}

/// Tests that, under `loopback`, a UDP socket that the guest bound to a loopback address stays
/// exposed after another bind of it fails, which leaves it bound there.
#[test]
fn failed_bind_keeps_the_exposure_of_a_datagram_socket() {
    let daemon: NetworkDaemon = daemon_exposing(HostIngress::Loopback);
    let peer: UdpSocket = UdpSocket::bind("127.0.0.1:0").expect("bind the peer");
    peer.set_read_timeout(Some(RETURN_TIMEOUT))
        .expect("set the read timeout");
    let stranger: UdpSocket = UdpSocket::bind("127.0.0.1:0").expect("bind a stranger");
    let peer_port: u16 = peer.local_addr().expect("peer address").port();
    let datagram: i32 = udp_socket(&daemon);
    bind(&daemon, datagram, &loopback(0)).expect("bind to the loopback address");
    let rebound: Result<(), ErrorCode> = bind(&daemon, datagram, &ipv4([0; 4], 0));
    assert!(rebound.is_err(), "a bound socket should not bind again");
    sendto(&daemon, datagram, b"ping", &loopback(peer_port)).expect("send to the peer");
    let mut buffer: [u8; 8] = [0; 8];
    let (_, guest): (usize, ::std::net::SocketAddr) = peer
        .recv_from(&mut buffer)
        .expect("receive the datagram of the guest");
    stranger
        .send_to(b"unsolicited", guest)
        .expect("send an unsolicited datagram");
    peer.send_to(b"pong", guest).expect("reply to the guest");
    let (received, _): (Vec<u8>, SocketAddress) =
        recvfrom_with(&daemon, datagram, 16, 0).expect("recvfrom()");
    assert_eq!(received, b"unsolicited", "the socket should still be exposed");
    close(&daemon, datagram).expect("close the datagram socket");
}

/// Tests that a UDP socket whose connection to another peer fails keeps receiving its peer, under
/// the default policy.
#[test]
fn failed_connect_keeps_the_peer_of_a_datagram_socket() {
    let daemon: Arc<NetworkDaemon> = Arc::new(daemon_exposing(HostIngress::default()));
    let peer: UdpSocket = UdpSocket::bind("127.0.0.1:0").expect("bind the peer");
    let peer_port: u16 = peer.local_addr().expect("peer address").port();
    let datagram: i32 = udp_socket(&daemon);
    connect(&daemon, datagram, &loopback(peer_port)).expect("connect to the peer");
    let mut other: [u8; 16] = [0; 16];
    other[15] = 1;
    let refused: Result<(), ErrorCode> = connect(&daemon, datagram, &ipv6(other, 9));
    assert!(refused.is_err(), "an IPv4 socket should not connect to an IPv6 peer");
    let guest_port: u16 = local_port(&daemon, datagram);
    peer.send_to(b"pong", ("127.0.0.1", guest_port))
        .expect("send to the guest");
    let received: mpsc::Receiver<Result<u32, ErrorCode>> =
        spawn_call(&daemon, move |daemon| recv(daemon, datagram));
    let received: Result<u32, ErrorCode> = received
        .recv_timeout(RETURN_TIMEOUT)
        .expect("the guest should still receive its peer");
    assert_eq!(received, Ok(4));
    close(&daemon, datagram).expect("close the datagram socket");
}

//==================================================================================================
// Receives That Do Not Wait
//==================================================================================================

/// Connects a TCP socket to a host peer through `daemon`, and returns its guest descriptor and the
/// peer.
fn connected_stream(daemon: &NetworkDaemon) -> (i32, TcpStream) {
    let listener: TcpListener = TcpListener::bind("127.0.0.1:0").expect("bind a host listener");
    let port: u16 = listener.local_addr().expect("listener address").port();
    let sockfd: i32 = socket(daemon, AddressFamily::Inet, SocketType::Stream, Protocol::Tcp)
        .expect("create a stream socket");
    connect(daemon, sockfd, &loopback(port)).expect("connect");
    (sockfd, listener.accept().expect("accept").0)
}

/// Tests that a poll that waits is answered only once its socket is ready, that cancelling it ends
/// it promptly, without an answer, before it completed only, and that closing the socket ends it
/// with `POLLNVAL`.
#[test]
fn cancel_ends_a_waiting_poll() {
    let daemon: Arc<NetworkDaemon> = Arc::new(unrestricted());
    let (sockfd, mut peer): (i32, TcpStream) = connected_stream(&daemon);
    let poll = |request_id: u32| {
        move |daemon: &NetworkDaemon| {
            let request: Message =
                PollSocketRequest::build_waiting(tid(), sockfd, POLLIN, WaitBudget::Initial);
            let request: Message = with_id(request, request_id);
            daemon.admit(&request);
            daemon.handle_message(request)
        }
    };
    let revents = |answer: mpsc::Receiver<Option<Message>>| {
        let answer: Message = answer
            .recv_timeout(RETURN_TIMEOUT)
            .expect("the poll should return promptly")
            .expect("the poll should be answered");
        let response: SystemCallMessage = SystemCallMessage::try_from_bytes(answer.payload)
            .expect("the response should carry a system call message");
        PollSocketResponse::from_bytes(response.payload).revents()
    };

    let cancelled: mpsc::Receiver<Option<Message>> = spawn_call(&daemon, poll(1));
    thread::sleep(BLOCK_DELAY);
    assert!(cancel(&daemon, sockfd, 1), "the poll should be cancelled before it completed");
    let answer: Option<Message> = cancelled
        .recv_timeout(RETURN_TIMEOUT)
        .expect("the cancelled poll should return promptly");
    assert!(answer.is_none(), "a cancelled poll should not be answered");

    let ready: mpsc::Receiver<Option<Message>> = spawn_call(&daemon, poll(2));
    thread::sleep(BLOCK_DELAY);
    assert!(ready.try_recv().is_err(), "the poll should wait for its socket");
    peer.write_all(b"ping").expect("write to the socket");
    assert_eq!(revents(ready) & POLLIN, POLLIN, "the poll should report the data");
    assert!(!cancel(&daemon, sockfd, 2), "a completed poll should not be cancelled");

    assert_eq!(recv(&daemon, sockfd), Ok(4), "the data should be queued");
    let closed: mpsc::Receiver<Option<Message>> = spawn_call(&daemon, poll(3));
    thread::sleep(BLOCK_DELAY);
    close(&daemon, sockfd).expect("close the stream socket");
    assert_eq!(revents(closed), POLLNVAL, "the poll should report the closed descriptor");
}

/// Tests that a receive with `MSG_DONTWAIT` fails with `EAGAIN` at once if no data is queued, and
/// that one with `MSG_WAITALL` too that gets some bytes tells the guest that it may receive more,
/// whether it filled its buffer or not.
#[test]
fn receives_that_do_not_wait_tell_whether_to_receive_more() {
    let daemon: NetworkDaemon = unrestricted();
    let (sockfd, mut peer): (i32, TcpStream) = connected_stream(&daemon);
    let receive = |count: u32, continues: bool| -> Result<(Vec<u8>, bool), ErrorCode> {
        let flags: i32 = message_flags::MSG_WAITALL | message_flags::MSG_DONTWAIT;
        let request: Message = ReceiveSocketRequest::build(tid(), sockfd, count, flags, continues);
        let syscall_msg: SystemCallMessage = SystemCallMessage::try_from_bytes(request.payload)
            .expect("the request should carry a system call message");
        let (response, data): (Message, Vec<u8>) = daemon.handle_recv(request.source, syscall_msg);
        if response.status != 0 {
            return Err(ErrorCode::try_from(response.status).expect("an error code"));
        }
        let response: SystemCallMessage = SystemCallMessage::try_from_bytes(response.payload)
            .expect("the response should carry a system call message");
        Ok((data, ReceiveSocketResponse::from_bytes(response.payload).more()))
    };

    assert_eq!(receive(4, false), Err(ErrorCode::TryAgain), "nothing should be queued");
    for (data, count, continues, more) in [(b"ab", 4, false, true), (b"cd", 2, true, true)] {
        peer.write_all(data).expect("write to the socket");
        call(&daemon, PollSocketRequest::build_waiting(tid(), sockfd, POLLIN, WaitBudget::Initial))
            .expect("poll");
        assert_eq!(receive(count, continues), Ok((data.to_vec(), more)), "{data:?}");
    }
    // A receive that another one beat to the data that a poll reported fails at once too.
    peer.write_all(b"ef").expect("write to the socket");
    call(&daemon, PollSocketRequest::build_waiting(tid(), sockfd, POLLIN, WaitBudget::Initial))
        .expect("poll");
    assert_eq!(receive(2, false), Ok((b"ef".to_vec(), true)), "the first one gets the data");
    assert_eq!(receive(2, false), Err(ErrorCode::TryAgain), "the second one should not wait");
    close(&daemon, sockfd).expect("close the stream socket");
}
