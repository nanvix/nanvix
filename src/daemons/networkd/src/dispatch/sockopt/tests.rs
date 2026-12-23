// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use crate::NetworkDaemon;
use ::net_backend::HostFilter;
use ::std::{
    io::{
        ErrorKind,
        Read,
    },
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
use ::sys::ipc::MessageType;
use ::sysapi::{
    netinet_in::{
        sockopt_ipv6::IPV6_V6ONLY,
        sockopt_levels::{
            IPPROTO_IPV6,
            IPPROTO_TCP,
        },
    },
    netinet_tcp::socket_option_values::TCP_NODELAY,
    sys_socket::{
        SOL_SOCKET,
        sockopt_option_names::{
            SO_BROADCAST,
            SO_ERROR,
            SO_KEEPALIVE,
            SO_LINGER,
            SO_RCVBUF,
            SO_RCVTIMEO,
            SO_REUSEADDR,
            SO_SNDBUF,
            SO_TYPE,
        },
    },
};
use ::syscall::{
    netinet::in_::{
        Ipv4Addr,
        Protocol,
        SocketAddrV4,
    },
    sys::socket::{
        SocketAddr,
        SocketAddress,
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
        },
    },
    unistd::message::CloseRequest,
};

//==================================================================================================
// Helpers
//==================================================================================================

/// Name of a socket option: its protocol level and its name.
type Name = (c_int, c_int);

/// Thread that issues the requests of the tests.
const TID: i32 = 7;

/// Size that the tests set the buffers of a socket to.
const BUFFER_SIZE: c_int = 16384;

/// Size that the host reports for a buffer of [`BUFFER_SIZE`] bytes: Linux doubles it.
const REPORTED_BUFFER_SIZE: c_int = BUFFER_SIZE * if cfg!(target_os = "linux") { 2 } else { 1 };

/// Time that the peer of a socket waits for its close.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(10);

/// Time that the tests give a call to block.
const BLOCK_DELAY: Duration = Duration::from_millis(200);

/// Time that a blocked call gets to return once it can.
const RETURN_TIMEOUT: Duration = Duration::from_secs(10);

/// Returns the thread that issues the requests of the tests.
fn tid() -> ThreadIdentifier {
    ThreadIdentifier::from(TID)
}

/// Returns the IPv4 loopback address with `port`.
fn loopback(port: u16) -> SocketAddress {
    let addr: SocketAddr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new([127, 0, 0, 1]), port));
    SocketAddress::try_from(&addr).expect("an IPv4 address should encode")
}

/// Sends `request` to `daemon`, and returns the payload of a successful response.
fn call(
    daemon: &NetworkDaemon,
    request: Message,
) -> Result<[u8; SystemCallMessage::PAYLOAD_SIZE], ErrorCode> {
    let response: Message = daemon
        .handle_message(request)
        .expect("networkd should answer the request");
    match response.status {
        0 => Ok(SystemCallMessage::try_from_bytes(response.payload)
            .expect("the response should carry a system call message")
            .payload),
        status => Err(ErrorCode::try_from(status).expect("the status should be an error code")),
    }
}

/// Creates a socket of `domain` and `typ` through `daemon`, and returns its guest descriptor.
fn socket(daemon: &NetworkDaemon, domain: AddressFamily, typ: SocketType) -> i32 {
    let request: Message = CreateSocketRequest::build(tid(), domain, typ, Protocol::Ip);
    CreateSocketResponse::from_bytes(call(daemon, request).expect("create a socket")).sockfd
}

/// Gets the option `name` of the socket `sockfd` through `daemon`.
fn get(daemon: &NetworkDaemon, sockfd: i32, name: Name) -> Result<SocketOptionValue, ErrorCode> {
    let payload: [u8; SystemCallMessage::PAYLOAD_SIZE] =
        call(daemon, SocketOptionRequest::build(tid(), sockfd, name, None))?;
    Ok(SocketOptionResponse::from_bytes(payload).value())
}

/// Sets the option `name` of the socket `sockfd` to `value` through `daemon`.
fn set(
    daemon: &NetworkDaemon,
    sockfd: i32,
    name: Name,
    value: SocketOptionValue,
) -> Result<(), ErrorCode> {
    call(daemon, SocketOptionRequest::build(tid(), sockfd, name, Some(value))).map(|_| ())
}

/// Closes the socket `sockfd` through `daemon`.
fn close(daemon: &NetworkDaemon, sockfd: i32) {
    let request: Message =
        CloseRequest::build(tid(), sockfd, ::syscall::NETWORKD, MessageType::Ikc);
    call(daemon, request).expect("close the socket");
}

/// Binds the socket `sockfd` to the loopback address with `port` through `daemon`, and returns the
/// port that it is bound to.
fn bind(daemon: &NetworkDaemon, sockfd: i32, port: u16) -> Result<u16, ErrorCode> {
    call(daemon, BindSocketRequest::build(tid(), sockfd, &loopback(port)))?;
    let payload: [u8; SystemCallMessage::PAYLOAD_SIZE] =
        call(daemon, GetSockNameRequest::build(tid(), sockfd))?;
    let addr: SocketAddress = GetSockNameResponse::from_bytes(payload)
        .address()
        .expect("the response should carry a valid address");
    match SocketAddr::try_from(&addr) {
        Ok(SocketAddr::V4(addr)) => Ok(addr.port()),
        other => panic!("the socket should have an IPv4 address, not {other:?}"),
    }
}

/// Creates a TCP socket through `daemon`, connects it to a loopback listener, and returns it with
/// its peer.
fn connected(daemon: &NetworkDaemon) -> (i32, TcpStream) {
    let listener: TcpListener = TcpListener::bind("127.0.0.1:0").expect("bind a listener");
    let port: u16 = listener.local_addr().expect("listener address").port();
    let sockfd: i32 = socket(daemon, AddressFamily::Inet, SocketType::Stream);
    call(daemon, ConnectSocketRequest::build(tid(), sockfd, &loopback(port))).expect("connect");
    let (peer, _): (TcpStream, _) = listener.accept().expect("accept the socket");
    peer.set_read_timeout(Some(CLOSE_TIMEOUT))
        .expect("set the read timeout");
    (sockfd, peer)
}

//==================================================================================================
// Unit Tests
//==================================================================================================

/// Tests that the options of a socket report the values that the guest set, with flags turned into
/// 0 or 1, and that the read-only ones report the type and the pending error of the socket.
#[test]
fn options_report_what_the_guest_set() {
    let daemon: NetworkDaemon = NetworkDaemon::new(HostFilter::allow_all(), HostIngress::Any)
        .expect("networkd should initialize");
    let tcp: i32 = socket(&daemon, AddressFamily::Inet, SocketType::Stream);
    let udp: i32 = socket(&daemon, AddressFamily::Inet, SocketType::Datagram);

    assert_eq!(get(&daemon, tcp, (SOL_SOCKET, SO_TYPE)), Ok([SocketType::Stream as c_int, 0]));
    assert_eq!(get(&daemon, udp, (SOL_SOCKET, SO_TYPE)), Ok([SocketType::Datagram as c_int, 0]));
    assert_eq!(get(&daemon, tcp, (SOL_SOCKET, SO_ERROR)), Ok([0, 0]), "no pending error");
    assert_eq!(get(&daemon, tcp, (SOL_SOCKET, SO_LINGER)), Ok([0, 0]), "no linger by default");
    let flags: [(i32, Name); 4] = [
        (tcp, (SOL_SOCKET, SO_KEEPALIVE)),
        (tcp, (IPPROTO_TCP, TCP_NODELAY)),
        (tcp, (SOL_SOCKET, SO_REUSEADDR)),
        (udp, (SOL_SOCKET, SO_BROADCAST)),
    ];
    for (sockfd, name) in flags {
        assert_eq!(get(&daemon, sockfd, name), Ok([0, 0]), "{name:?} should be off by default");
        assert_eq!(set(&daemon, sockfd, name, [5, 0]), Ok(()), "{name:?} should turn on");
        assert_eq!(get(&daemon, sockfd, name), Ok([1, 0]), "{name:?} should be on");
        assert_eq!(set(&daemon, sockfd, name, [0, 0]), Ok(()), "{name:?} should turn off");
        assert_eq!(get(&daemon, sockfd, name), Ok([0, 0]), "{name:?} should be off");
    }
    for name in [(SOL_SOCKET, SO_RCVBUF), (SOL_SOCKET, SO_SNDBUF)] {
        assert_eq!(set(&daemon, tcp, name, [BUFFER_SIZE, 0]), Ok(()), "{name:?} should be set");
        assert_eq!(get(&daemon, tcp, name), Ok([REPORTED_BUFFER_SIZE, 0]), "{name:?}");
    }
    for linger in [[1, 30], [1, 0], [0, 5]] {
        assert_eq!(set(&daemon, tcp, (SOL_SOCKET, SO_LINGER), linger), Ok(()), "{linger:?}");
        assert_eq!(get(&daemon, tcp, (SOL_SOCKET, SO_LINGER)), Ok(linger), "{linger:?}");
    }
    close(&daemon, tcp);
    close(&daemon, udp);
}

/// Tests that unsupported options, options that do not apply to a socket, read-only options, and
/// invalid values fail, as do the options of a descriptor that names no socket.
#[test]
fn unsupported_options_and_invalid_values_fail() {
    let daemon: NetworkDaemon = NetworkDaemon::new(HostFilter::allow_all(), HostIngress::Any)
        .expect("networkd should initialize");
    let tcp: i32 = socket(&daemon, AddressFamily::Inet, SocketType::Stream);
    let udp: i32 = socket(&daemon, AddressFamily::Inet, SocketType::Datagram);

    let unavailable: [(i32, Name); 4] = [
        (tcp, (SOL_SOCKET, SO_RCVTIMEO)),
        (tcp, (IPPROTO_TCP, SO_KEEPALIVE)),
        (udp, (IPPROTO_TCP, TCP_NODELAY)),
        (tcp, (IPPROTO_IPV6, IPV6_V6ONLY)),
    ];
    for (sockfd, name) in unavailable {
        let error: Option<ErrorCode> = Some(ErrorCode::ProtocolOptionNotAvailable);
        assert_eq!(get(&daemon, sockfd, name).err(), error, "getting {name:?}");
        assert_eq!(set(&daemon, sockfd, name, [1, 0]).err(), error, "setting {name:?}");
    }
    for name in [(SOL_SOCKET, SO_TYPE), (SOL_SOCKET, SO_ERROR)] {
        let error: Option<ErrorCode> = Some(ErrorCode::ProtocolOptionNotAvailable);
        assert_eq!(set(&daemon, tcp, name, [1, 0]).err(), error, "{name:?} is read-only");
    }
    let invalid: [(Name, SocketOptionValue); 2] = [
        ((SOL_SOCKET, SO_RCVBUF), [-1, 0]),
        ((SOL_SOCKET, SO_LINGER), [1, -1]),
    ];
    for (name, value) in invalid {
        let error: Option<ErrorCode> = Some(ErrorCode::InvalidArgument);
        assert_eq!(set(&daemon, tcp, name, value).err(), error, "{name:?} set to {value:?}");
    }
    assert_eq!(get(&daemon, tcp, (SOL_SOCKET, SO_LINGER)), Ok([0, 0]), "linger is unchanged");
    close(&daemon, tcp);
    assert_eq!(get(&daemon, tcp, (SOL_SOCKET, SO_TYPE)).err(), Some(ErrorCode::BadFile));
    close(&daemon, udp);
}

/// Tests that a zero linger timeout makes the close of a connection abortive, which resets it, and
/// that a nonzero one keeps it graceful.
#[test]
fn linger_aborts_closes_with_a_zero_timeout_only() {
    let daemon: NetworkDaemon = NetworkDaemon::new(HostFilter::allow_all(), HostIngress::Any)
        .expect("networkd should initialize");
    let mut buffer: [u8; 1] = [0; 1];

    let (sockfd, mut peer): (i32, TcpStream) = connected(&daemon);
    set(&daemon, sockfd, (SOL_SOCKET, SO_LINGER), [1, 0]).expect("set an abortive close");
    close(&daemon, sockfd);
    let error: ErrorKind = peer
        .read(&mut buffer)
        .expect_err("the peer should be reset")
        .kind();
    assert_eq!(error, ErrorKind::ConnectionReset, "the close should reset the connection");

    let (sockfd, mut peer): (i32, TcpStream) = connected(&daemon);
    set(&daemon, sockfd, (SOL_SOCKET, SO_LINGER), [1, 0]).expect("set an abortive close");
    set(&daemon, sockfd, (SOL_SOCKET, SO_LINGER), [1, 30]).expect("set a timeout");
    close(&daemon, sockfd);
    assert_eq!(peer.read(&mut buffer).ok(), Some(0), "the close should be graceful");
}

/// Tests that an accepted socket starts with the options that its listening socket records when the
/// connection is accepted, including those set while `accept()` waited.
#[test]
fn accepted_sockets_start_with_the_options_of_their_listener() {
    let daemon: Arc<NetworkDaemon> = Arc::new(
        NetworkDaemon::new(HostFilter::allow_all(), HostIngress::Any)
            .expect("networkd should initialize"),
    );
    let listener: i32 = socket(&daemon, AddressFamily::Inet, SocketType::Stream);
    let port: u16 = bind(&daemon, listener, 0).expect("bind the listening socket");
    call(&daemon, ListenSocketRequest::build(tid(), listener, 1)).expect("listen");
    let (sender, accepted): (mpsc::Sender<i32>, mpsc::Receiver<i32>) = mpsc::channel();
    let waiter: Arc<NetworkDaemon> = Arc::clone(&daemon);
    thread::spawn(move || {
        let request: Message = AcceptSocketRequest::build(tid(), listener);
        let payload: [u8; SystemCallMessage::PAYLOAD_SIZE] =
            call(&waiter, request).expect("accept the connection");
        // The receiver is gone only if the test failed already.
        let _ = sender.send(AcceptSocketResponse::from_bytes(payload).sockfd);
    });

    thread::sleep(BLOCK_DELAY);
    set(&daemon, listener, (SOL_SOCKET, SO_LINGER), [1, 30]).expect("set a linger timeout");
    let _client: TcpStream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    let accepted: i32 = accepted
        .recv_timeout(RETURN_TIMEOUT)
        .expect("accept() should return");
    assert_eq!(get(&daemon, accepted, (SOL_SOCKET, SO_LINGER)), Ok([1, 30]), "inherited linger");
    close(&daemon, accepted);
    close(&daemon, listener);
}

/// Tests that the host socket of an accepted socket gets the options that it reports, even if its
/// connection arrived before its listening socket changed them: it closes as its linger says, and
/// it reuses addresses on a Linux host, which applies `SO_REUSEADDR`.
#[test]
fn accepted_sockets_get_their_options_on_the_host() {
    let daemon: NetworkDaemon = NetworkDaemon::new(HostFilter::allow_all(), HostIngress::Any)
        .expect("networkd should initialize");
    let listener: i32 = socket(&daemon, AddressFamily::Inet, SocketType::Stream);
    let port: u16 = bind(&daemon, listener, 0).expect("bind the listening socket");
    call(&daemon, ListenSocketRequest::build(tid(), listener, 1)).expect("listen");
    set(&daemon, listener, (SOL_SOCKET, SO_LINGER), [1, 0]).expect("set an abortive close");
    let mut peer: TcpStream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    peer.set_read_timeout(Some(CLOSE_TIMEOUT))
        .expect("set the read timeout");

    // Let the connection arrive before the options of the listening socket change.
    thread::sleep(BLOCK_DELAY);
    set(&daemon, listener, (SOL_SOCKET, SO_LINGER), [1, 30]).expect("set a linger timeout");
    set(&daemon, listener, (SOL_SOCKET, SO_REUSEADDR), [1, 0]).expect("set SO_REUSEADDR");
    let payload: [u8; SystemCallMessage::PAYLOAD_SIZE] =
        call(&daemon, AcceptSocketRequest::build(tid(), listener)).expect("accept");
    let accepted: i32 = AcceptSocketResponse::from_bytes(payload).sockfd;
    assert_eq!(get(&daemon, accepted, (SOL_SOCKET, SO_LINGER)), Ok([1, 30]), "inherited linger");
    assert_eq!(get(&daemon, accepted, (SOL_SOCKET, SO_REUSEADDR)), Ok([1, 0]), "inherited reuse");
    if cfg!(target_os = "linux") {
        let reuse: Result<SocketOptionValue, NetError> = daemon
            .backend
            .get_option(to_host_fd(accepted), SocketOption::ReuseAddress);
        assert_eq!(reuse.ok(), Some([1, 0]), "the host socket should reuse addresses");
    }
    close(&daemon, accepted);
    let mut buffer: [u8; 1] = [0; 1];
    assert_eq!(peer.read(&mut buffer).ok(), Some(0), "the close should be graceful");
    close(&daemon, listener);
}

/// Tests that `SO_REUSEADDR` lets two UDP sockets share a port on a Linux host only if the ingress
/// policy lets the guest expose any endpoint, but that it is recorded under every policy.
#[test]
fn reuse_address_shares_udp_ports_under_any_ingress_only() {
    for ingress in [HostIngress::Loopback, HostIngress::Any] {
        let daemon: NetworkDaemon = NetworkDaemon::new(HostFilter::allow_all(), ingress)
            .expect("networkd should initialize");
        let sockets: [i32; 2] = [0; 2].map(|_| {
            let sockfd: i32 = socket(&daemon, AddressFamily::Inet, SocketType::Datagram);
            set(&daemon, sockfd, (SOL_SOCKET, SO_REUSEADDR), [1, 0]).expect("set SO_REUSEADDR");
            assert_eq!(get(&daemon, sockfd, (SOL_SOCKET, SO_REUSEADDR)), Ok([1, 0]));
            sockfd
        });
        let port: u16 = bind(&daemon, sockets[0], 0).expect("bind the first socket");
        let shared: bool = cfg!(target_os = "linux") && ingress == HostIngress::Any;
        assert_eq!(
            bind(&daemon, sockets[1], port).is_ok(),
            shared,
            "under {ingress:?} ingress, the port should be shared: {shared}"
        );
        for sockfd in sockets {
            close(&daemon, sockfd);
        }
    }
}
