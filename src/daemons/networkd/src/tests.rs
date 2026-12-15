// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use crate::endpoint::EndpointInfo;
use ::std::{
    io::Read,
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
    poll::{
        poll_errors::POLLNVAL,
        poll_flags::POLLIN,
    },
    sys_socket::{
        sockaddr,
        socket_address_family::AF_UNIX,
        socklen_t,
    },
    sys_types::c_size_t,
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
            SendToSocketRequest,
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

//==================================================================================================
// Egress Policy
//==================================================================================================

/// Port of the DNS service.
const DNS_PORT: u16 = 53;

/// Returns a network daemon whose egress policy permits only what the host rule `allow` names.
fn daemon_allowing(allow: &str) -> NetworkDaemon {
    let filter: HostFilter =
        HostFilter::from_lists(&[allow.to_string()], &[], false).expect("the rule should be valid");
    NetworkDaemon::new(filter).expect("networkd")
}

/// Returns the IPv4 address `octets` with `port`.
fn ipv4(octets: [u8; 4], port: u16) -> sockaddr {
    sockaddr::from(&SocketAddrV4::new(Ipv4Addr::new(octets), port))
}

/// Sends `data` to `addr` from the socket `sockfd` through `daemon`.
fn sendto(
    daemon: &NetworkDaemon,
    sockfd: i32,
    data: &[u8],
    addr: &sockaddr,
) -> Result<(), ErrorCode> {
    let count: c_size_t = c_size_t::try_from(data.len()).expect("the datagram should fit");
    let request: Message = SendToSocketRequest::build(tid(), sockfd, count, 0, addr);
    let source: MessageSender = request.source;
    let syscall_msg: SystemCallMessage = SystemCallMessage::try_from_bytes(request.payload)
        .expect("the request should carry a system call message");
    match daemon.handle_sendto(source, syscall_msg, data).status {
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

    let destinations: [(sockaddr, Result<(), ErrorCode>); 4] = [
        (loopback(port), Ok(())),
        (loopback(other_port), Err(ErrorCode::PermissionDenied)),
        (ipv4([127, 0, 0, 2], port), Err(ErrorCode::PermissionDenied)),
        (loopback(DNS_PORT), Err(ErrorCode::PermissionDenied)),
    ];
    for (addr, expected) in destinations {
        // The default protocol of a stream socket is TCP.
        let stream: i32 = socket(&daemon, AddressFamily::Inet, SocketType::Stream, Protocol::Ip)
            .expect("create a stream socket");
        let destination: SocketAddrV4 = SocketAddrV4::from(&addr);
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

/// Tests that raw sockets reach a destination only through an address-only rule, and that sockets
/// other than IPv4 ones, Unix sockets included, are denied with `EACCES` under any restriction.
#[test]
fn sockets_without_ports_or_ipv4_are_restricted() {
    let listener: TcpListener = TcpListener::bind("127.0.0.1:0").expect("bind a listener");
    let port: u16 = listener.local_addr().expect("listener address").port();
    let raw: EndpointInfo = EndpointInfo::new(AddressFamily::Inet, SocketType::Raw, Protocol::Ip);

    // A rule with a port names TCP and UDP only.
    let daemon: NetworkDaemon = daemon_allowing(&format!("127.0.0.1:{port}"));
    let sockets: [i32; 3] = [
        socket_recorded_as(&daemon, raw),
        socket_recorded_as(
            &daemon,
            EndpointInfo::new(AddressFamily::Inet6, SocketType::Stream, Protocol::Tcp),
        ),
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
    let path: sockaddr = sockaddr {
        sa_family: AF_UNIX as u8,
        ..loopback(0)
    };
    for sockfd in [sockets[2], stream] {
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
    NetworkDaemon::new(filter).expect("networkd")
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
