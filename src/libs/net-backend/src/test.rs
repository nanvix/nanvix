// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use crate::cancel::Cancellation;
#[cfg(any(windows, target_os = "linux"))]
use ::std::io::Read;
use ::std::{
    net::{
        TcpListener,
        TcpStream,
    },
    sync::mpsc,
    thread,
    time::Duration,
};
#[cfg(any(windows, target_os = "linux"))]
use ::std::process::{
    Child,
    Command,
};
use ::syscall::{
    netinet::in_::{
        Ipv4Addr,
        Protocol,
        SocketAddrV4,
    },
    sys::socket::{
        AddressFamily,
        SocketAddr,
        SocketAddress,
        SocketType,
    },
};

//==================================================================================================
// Helpers
//==================================================================================================

/// Cancellation of the calls of the tests that wait until they complete, which is never cancelled.
pub(crate) static WAIT: Cancellation = Cancellation::new();

/// Time that a call gets to block before the test goes on.
pub(crate) const BLOCK_DELAY: Duration = Duration::from_millis(200);

/// Time that a call that should return promptly gets to return.
pub(crate) const RETURN_TIMEOUT: Duration = Duration::from_secs(10);

/// Number of connections that fill the backlog of a TCP listener whose backlog is 1, as Linux
/// queues one more connection than the backlog (see [`silent_listener`]).
#[cfg(target_os = "linux")]
const QUEUED_CONNECTIONS: usize = 2;

/// Socket option of Windows that leaves the connections to a listener unanswered until the
/// listener accepts them with `WSAAccept()` (see [`silent_listener`]).
#[cfg(windows)]
const SO_CONDITIONAL_ACCEPT: libc::c_int = 0x3002;

/// Returns the IPv4 loopback address with `port`.
pub(crate) fn loopback(port: u16) -> SocketAddress {
    let addr: SocketAddr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new([127, 0, 0, 1]), port));
    SocketAddress::try_from(&addr).expect("an IPv4 address should encode")
}

/// Returns the port of the IPv4 address `addr`.
pub(crate) fn port(addr: &SocketAddress) -> u16 {
    match SocketAddr::try_from(addr) {
        Ok(SocketAddr::V4(addr)) => addr.port(),
        other => panic!("{addr:?} should be an IPv4 address, not {other:?}"),
    }
}

/// Creates a TCP socket, connects it to a fresh loopback listener, and returns it with its peer.
pub(crate) fn connected_socket(backend: &NetBackend) -> (i32, TcpStream) {
    let listener: TcpListener = TcpListener::bind("127.0.0.1:0").expect("bind a listener");
    let port: u16 = listener.local_addr().expect("listener address").port();
    let fd: i32 = backend
        .socket(AddressFamily::Inet, SocketType::Stream, Protocol::Tcp)
        .expect("create a socket");
    backend
        .connect(fd, &loopback(port), Some(&WAIT))
        .expect("connect the socket");
    let (peer, _): (TcpStream, _) = listener.accept().expect("accept the socket");
    (fd, peer)
}

/// Creates a TCP socket that listens on a loopback port with the backlog `backlog`, and returns it
/// with its address.
pub(crate) fn listening_socket(backend: &NetBackend, backlog: i32) -> (i32, SocketAddress) {
    let fd: i32 = backend
        .socket(AddressFamily::Inet, SocketType::Stream, Protocol::Tcp)
        .expect("create a socket");
    backend.bind(fd, &loopback(0)).expect("bind the socket");
    backend.listen(fd, backlog).expect("listen on the socket");
    let addr: SocketAddress = backend.getsockname(fd).expect("get the address");
    (fd, addr)
}

/// Creates a TCP listener that does not answer a new connection, and returns it with its address
/// and the connections that keep it from answering, if any, which it never accepts. Linux drops a
/// new connection while the backlog of the listener is full, which these connections fill. A
/// Windows listener with a full backlog refuses a new connection only after about two seconds, but
/// completes some at once under load, so on Windows the listener accepts connections conditionally
/// (`SO_CONDITIONAL_ACCEPT`) instead: Windows does not answer a connection until the listener
/// accepts it, which it never does, and the connection times out after about 21 seconds.
pub(crate) fn silent_listener(backend: &NetBackend) -> (i32, SocketAddress, Vec<i32>) {
    #[cfg(target_os = "linux")]
    {
        let (fd, addr): (i32, SocketAddress) = listening_socket(backend, 1);
        let queued: Vec<i32> = (0..QUEUED_CONNECTIONS)
            .map(|_| {
                let client: i32 = backend
                    .socket(AddressFamily::Inet, SocketType::Stream, Protocol::Tcp)
                    .expect("create a socket");
                backend
                    .connect(client, &addr, Some(&WAIT))
                    .expect("connect the socket");
                client
            })
            .collect();
        (fd, addr, queued)
    }
    #[cfg(windows)]
    {
        let fd: i32 = backend
            .socket(AddressFamily::Inet, SocketType::Stream, Protocol::Tcp)
            .expect("create a socket");
        backend.bind(fd, &loopback(0)).expect("bind the socket");
        let enable: u32 = 1;
        // SAFETY: `enable` is valid for reads of its size, and the host reports an invalid socket
        // as an error. The option applies only to a socket that does not listen yet.
        let set: libc::c_int = unsafe {
            crate::platform::raw_setsockopt(
                crate::platform::i32_to_raw(fd),
                crate::platform::SOL_SOCKET,
                SO_CONDITIONAL_ACCEPT,
                (&raw const enable).cast(),
                size_of::<u32>() as crate::platform::SocklenT,
            )
        };
        assert_eq!(set, 0, "the listener should accept connections conditionally");
        backend.listen(fd, 1).expect("listen on the socket");
        let addr: SocketAddress = backend.getsockname(fd).expect("get the address");
        (fd, addr, Vec::new())
    }
}

/// Runs `call` on another thread, and returns the receiver of its result.
pub(crate) fn spawn_call<T: Send + 'static>(
    call: impl FnOnce(&NetBackend) -> T + Send + 'static,
) -> mpsc::Receiver<T> {
    let (sender, receiver): (mpsc::Sender<T>, mpsc::Receiver<T>) = mpsc::channel();
    thread::spawn(move || {
        let backend: NetBackend = NetBackend::new().expect("networking should initialize");
        // The receiver is gone only if the test failed already.
        let _ = sender.send(call(&backend));
    });
    receiver
}

/// Returns a Unix socket address in the abstract namespace, unique to this process and `tag`.
#[cfg(target_os = "linux")]
pub(crate) fn unix_address(tag: u8) -> SocketAddress {
    use ::sysapi::sys_socket::socket_address_family::AF_UNIX;
    // The leading zero selects the abstract namespace, and the name fills the rest of the address:
    // two hexadecimal digits fit every tag.
    let name: String = format!("nvx{:08}{tag:02x}", ::std::process::id() % 100_000_000);
    let mut path: [u8; 14] = [0; 14];
    path[1..].copy_from_slice(name.as_bytes());
    SocketAddress::new(AF_UNIX as u8, &path).expect("a Unix address should encode")
}

/// Creates a Unix stream socket that listens on the address of `tag`, with a backlog full of a
/// connection that it does not accept, and returns it with its address and that connection.
#[cfg(target_os = "linux")]
pub(crate) fn full_unix_listener(backend: &NetBackend, tag: u8) -> (i32, SocketAddress, i32) {
    let addr: SocketAddress = unix_address(tag);
    let fd: i32 = backend
        .socket(AddressFamily::Unix, SocketType::Stream, Protocol::Ip)
        .expect("create a socket");
    backend.bind(fd, &addr).expect("bind the socket");
    // Linux queues one more connection than the backlog.
    backend.listen(fd, 0).expect("listen on the socket");
    let client: i32 = backend
        .socket(AddressFamily::Unix, SocketType::Stream, Protocol::Ip)
        .expect("create a socket");
    backend
        .connect(client, &addr, None)
        .expect("connect the socket");
    (fd, addr, client)
}

//==================================================================================================
// Unit Tests
//==================================================================================================

/// Tests that `NetBackend::default()` creates a valid instance.
#[test]
#[allow(clippy::default_constructed_unit_structs)]
fn default_creates_backend() {
    let _backend: NetBackend = NetBackend::default();
}

/// Tests that `NetBackend::new()` creates a valid instance.
#[test]
fn new_creates_backend() {
    let _backend: NetBackend = NetBackend::new().expect("platform initialization should succeed");
}

/// Spawns a child that stays alive for a few seconds with inherited standard handles, so that any
/// inheritable handle of this process (including Winsock sockets) is duplicated into it.
#[cfg(windows)]
fn spawn_holding_child() -> Child {
    Command::new("cmd.exe")
        .args(["/C", "ping -n 4 127.0.0.1 >nul"])
        .spawn()
        .expect("spawn a child process")
}

/// Spawns a child that stays alive for a few seconds with inherited standard descriptors, so that
/// any descriptor without `FD_CLOEXEC` is duplicated into it.
#[cfg(target_os = "linux")]
fn spawn_holding_child() -> Child {
    Command::new("sleep")
        .arg("3")
        .spawn()
        .expect("spawn a child process")
}

/// Tests that sockets created by the backend are not inherited by child processes.
///
/// A child spawned while a host socket is open must not hold a duplicate of it: once the backend
/// closes the socket, its loopback address must be free again while the child is still running.
#[cfg(any(windows, target_os = "linux"))]
#[test]
fn created_sockets_are_not_inherited_by_child_processes() {
    let backend: NetBackend = NetBackend::new().expect("initialize networking");
    let fd: i32 = backend
        .socket(AddressFamily::Inet, SocketType::Stream, Protocol::Tcp)
        .expect("create a socket");
    backend.bind(fd, &loopback(0)).expect("bind the socket");
    let bound_port: u16 = port(&backend.getsockname(fd).expect("get the address"));

    let mut child: Child = spawn_holding_child();
    assert!(
        child.try_wait().expect("poll child").is_none(),
        "child should still be running"
    );

    backend.close(fd).expect("close the socket");

    let replacement: i32 = backend
        .socket(AddressFamily::Inet, SocketType::Stream, Protocol::Tcp)
        .expect("create a replacement socket");
    let result = backend.bind(replacement, &loopback(bound_port));
    backend
        .close(replacement)
        .expect("close the replacement socket");
    let _ = child.kill();
    let _ = child.wait();
    result.expect("port should be free after the backend closes the socket");
}

/// Tests that sockets returned by `accept()` are not inherited by child processes.
///
/// If the accepted socket leaked into a child, closing it in the backend would not send EOF to the
/// peer until the child exited.
#[cfg(any(windows, target_os = "linux"))]
#[test]
fn accepted_sockets_are_not_inherited_by_child_processes() {
    let backend: NetBackend = NetBackend::new().expect("initialize networking");
    let (listener, addr): (i32, SocketAddress) = listening_socket(&backend, 1);
    let mut peer: TcpStream = TcpStream::connect(("127.0.0.1", port(&addr)))
        .expect("connect to the listening socket");
    let (accepted, _): (i32, SocketAddress) = backend
        .accept(listener, Some(&WAIT))
        .expect("accept the connection");

    let mut child: Child = spawn_holding_child();
    assert!(
        child.try_wait().expect("poll child").is_none(),
        "child should still be running"
    );

    backend.close(accepted).expect("close the accepted socket");
    backend.close(listener).expect("close the listening socket");
    peer.set_read_timeout(Some(Duration::from_secs(2)))
        .expect("set a read timeout");
    let mut buf: [u8; 1] = [0];
    let result = peer.read(&mut buf);
    let _ = child.kill();
    let _ = child.wait();
    assert_eq!(result.expect("peer should observe EOF"), 0, "connection should be closed");
}
