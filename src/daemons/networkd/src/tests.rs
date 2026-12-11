// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use crate::endpoint::EndpointInfo;
use ::std::{
    io::Read,
    net::{
        TcpListener,
        TcpStream,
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
    poll::{
        poll_errors::POLLNVAL,
        poll_flags::POLLIN,
    },
    sys_socket::{
        sockaddr,
        socklen_t,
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
    },
    sys::socket::{
        AddressFamily,
        Shutdown,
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
            ReceiveSocketRequest,
            ReceiveSocketResponse,
            ShutdownSocketRequest,
        },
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

/// Returns the IPv4 loopback address with `port`.
fn loopback(port: u16) -> sockaddr {
    sockaddr::from(&SocketAddrV4::new(Ipv4Addr::new([127, 0, 0, 1]), port))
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
fn connect(daemon: &NetworkDaemon, sockfd: i32, addr: &sockaddr) -> Result<(), ErrorCode> {
    let socklen: socklen_t = size_of::<sockaddr>() as socklen_t;
    call(daemon, ConnectSocketRequest::build(tid(), sockfd, addr, socklen)).map(|_| ())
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
    let request: Message = ReceiveSocketRequest::build(tid(), sockfd, 16, 0);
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
    let daemon: NetworkDaemon = NetworkDaemon::new(HostFilter::allow_all()).expect("networkd");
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
    let daemon: NetworkDaemon = NetworkDaemon::new(HostFilter::allow_all()).expect("networkd");
    let listener: i32 = socket(&daemon, AddressFamily::Inet, SocketType::Stream, Protocol::Ip)
        .expect("create the listening socket");
    call(&daemon, BindSocketRequest::build(tid(), listener, &loopback(0))).expect("bind");
    call(&daemon, ListenSocketRequest::build(tid(), listener, 1)).expect("listen");
    let response: SystemCallMessage =
        call(&daemon, GetSockNameRequest::build(tid(), listener)).expect("getsockname");
    let addr: sockaddr = GetSockNameResponse::from_bytes(response.payload).sockaddr;
    let port: u16 = SocketAddrV4::from(&addr).port();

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
    let daemon: NetworkDaemon = NetworkDaemon::new(HostFilter::allow_all()).expect("networkd");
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
    let daemon: Arc<NetworkDaemon> =
        Arc::new(NetworkDaemon::new(HostFilter::allow_all()).expect("networkd"));
    let listener: i32 = socket(&daemon, AddressFamily::Inet, SocketType::Stream, Protocol::Tcp)
        .expect("create the listening socket");
    call(&daemon, BindSocketRequest::build(tid(), listener, &loopback(0))).expect("bind");
    call(&daemon, ListenSocketRequest::build(tid(), listener, 1)).expect("listen");
    let response: SystemCallMessage =
        call(&daemon, GetSockNameRequest::build(tid(), listener)).expect("getsockname");
    let addr: sockaddr = GetSockNameResponse::from_bytes(response.payload).sockaddr;
    let port: u16 = SocketAddrV4::from(&addr).port();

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
