// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use crate::cancel::Cancellation;
use ::std::{
    net::{
        TcpListener,
        TcpStream,
    },
    sync::mpsc,
    thread,
    time::Duration,
};
use ::sysapi::sys_socket::{
    sockaddr,
    socklen_t,
};
use ::syscall::{
    netinet::in_::{
        Ipv4Addr,
        Protocol,
        SocketAddrV4,
    },
    sys::socket::{
        AddressFamily,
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

/// Length of a socket address.
pub(crate) const SOCKLEN: socklen_t = size_of::<sockaddr>() as socklen_t;

/// Number of connections that fill the backlog of a TCP listener whose backlog is 1: Linux queues
/// one more connection than the backlog, and Windows none.
#[cfg(target_os = "linux")]
const QUEUED_CONNECTIONS: usize = 2;
#[cfg(windows)]
const QUEUED_CONNECTIONS: usize = 1;

/// Returns the IPv4 loopback address with `port`.
pub(crate) fn loopback(port: u16) -> sockaddr {
    sockaddr::from(&SocketAddrV4::new(Ipv4Addr::new([127, 0, 0, 1]), port))
}

/// Creates a TCP socket, connects it to a fresh loopback listener, and returns it with its peer.
pub(crate) fn connected_socket(backend: &NetBackend) -> (i32, TcpStream) {
    let listener: TcpListener = TcpListener::bind("127.0.0.1:0").expect("bind a listener");
    let port: u16 = listener.local_addr().expect("listener address").port();
    let fd: i32 = backend
        .socket(AddressFamily::Inet, SocketType::Stream, Protocol::Tcp)
        .expect("create a socket");
    backend
        .connect(fd, &loopback(port), SOCKLEN, Some(&WAIT))
        .expect("connect the socket");
    let (peer, _): (TcpStream, _) = listener.accept().expect("accept the socket");
    (fd, peer)
}

/// Creates a TCP socket that listens on a loopback port with the backlog `backlog`, and returns it
/// with its address.
pub(crate) fn listening_socket(backend: &NetBackend, backlog: i32) -> (i32, sockaddr) {
    let fd: i32 = backend
        .socket(AddressFamily::Inet, SocketType::Stream, Protocol::Tcp)
        .expect("create a socket");
    backend.bind(fd, &loopback(0)).expect("bind the socket");
    backend.listen(fd, backlog).expect("listen on the socket");
    let addr: sockaddr = backend.getsockname(fd).expect("get the address");
    (fd, addr)
}

/// Creates a TCP listener whose backlog is full of connections that it does not accept, and
/// returns it with its address and these connections. The listener does not answer a new
/// connection: Linux drops it until the backlog has room, and Windows refuses it after about two
/// seconds.
pub(crate) fn full_listener(backend: &NetBackend) -> (i32, sockaddr, Vec<i32>) {
    let (fd, addr): (i32, sockaddr) = listening_socket(backend, 1);
    let queued: Vec<i32> = (0..QUEUED_CONNECTIONS)
        .map(|_| {
            let client: i32 = backend
                .socket(AddressFamily::Inet, SocketType::Stream, Protocol::Tcp)
                .expect("create a socket");
            backend
                .connect(client, &addr, SOCKLEN, Some(&WAIT))
                .expect("connect the socket");
            client
        })
        .collect();
    (fd, addr, queued)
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
