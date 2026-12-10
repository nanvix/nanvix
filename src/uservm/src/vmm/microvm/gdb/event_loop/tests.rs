// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use crate::vmm::ShutdownRequest;
use ::std::{
    io,
    net::Ipv4Addr,
    pin::Pin,
    sync::atomic::Ordering,
    task::Poll,
    thread::{
        self,
        JoinHandle,
    },
    time::Duration,
};
use ::tokio::{
    runtime::{
        Builder,
        Runtime,
    },
    task::JoinError,
    time::timeout,
};

/// Maximum time to wait for an operation to complete, so that a test fails instead of hanging.
const TIMEOUT: Duration = Duration::from_secs(10);

/// Byte that a client sends to check that its connection works.
const PROBE: u8 = b'x';

/// Outcome of waiting for a GDB client to connect.
type Accepted = io::Result<Option<(::tokio::net::TcpStream, SocketAddr)>>;

/// Builds the runtime on which the tests run futures.
fn test_runtime() -> Runtime {
    Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("failed to build the runtime")
}

/// Runs a future on a runtime, and returns its output, or `None` if it does not complete within
/// [`TIMEOUT`].
fn complete<F: Future>(runtime: &Runtime, future: F) -> Option<F::Output> {
    runtime.block_on(async { timeout(TIMEOUT, future).await.ok() })
}

/// Polls a future once on a runtime, and returns whether it completed.
fn poll_once<F: Future + Unpin>(runtime: &Runtime, future: &mut F) -> Poll<F::Output> {
    runtime.block_on(::std::future::poll_fn(|context| {
        Poll::Ready(Pin::new(&mut *future).poll(context))
    }))
}

/// Binds a TCP listener to an ephemeral port of the loopback interface.
fn bind() -> TcpListener {
    TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("failed to bind a TCP listener")
}

/// Returns both ends of a TCP connection: that of the client, and that of the server, whose reads
/// time out after [`TIMEOUT`].
fn connect() -> (TcpStream, TcpStream) {
    let listener: TcpListener = bind();
    let address: SocketAddr = listener
        .local_addr()
        .expect("failed to get the address of the listener");
    let client: TcpStream = TcpStream::connect(address).expect("failed to connect to the listener");
    let (server, _peer): (TcpStream, SocketAddr) =
        listener.accept().expect("failed to accept the connection");
    server
        .set_read_timeout(Some(TIMEOUT))
        .expect("failed to set the read timeout of the connection");
    (client, server)
}

#[test]
fn connection_is_shut_down_once_a_shutdown_is_requested() {
    let runtime: Runtime = test_runtime();
    let (mut client, mut server): (TcpStream, TcpStream) = connect();
    let shutdown: ShutdownRequest = ShutdownRequest::default();
    let mut closer: Pin<Box<dyn Future<Output = ()>>> = Box::pin(shut_down_on_request(
        ShutdownOnDrop(server.try_clone().expect("failed to clone the connection")),
        shutdown.clone(),
    ));

    assert!(
        poll_once(&runtime, &mut closer).is_pending(),
        "the connection was shut down although no shutdown was requested"
    );
    Write::write_all(&mut client, &[PROBE]).expect("failed to write to the connection");
    let mut received: [u8; 1] = [0];
    Read::read_exact(&mut server, &mut received)
        .expect("the connection was shut down although no shutdown was requested");
    assert_eq!(received, [PROBE]);

    // Stands for the stub, which blocks reading the connection.
    let mut stub_stream: TcpStream = server.try_clone().expect("failed to clone the connection");
    let stub: JoinHandle<io::Result<usize>> =
        thread::spawn(move || Read::read(&mut stub_stream, &mut [0; 1]));
    shutdown.request();
    complete(&runtime, closer)
        .expect("the connection was not shut down once a shutdown was requested");

    let read: io::Result<usize> = stub.join().expect("the stub panicked");
    assert!(matches!(read, Ok(0)), "the read of the stub did not end: {read:?}");
}

#[test]
fn connection_is_shut_down_once_the_closer_is_cancelled_before_its_first_poll() {
    let runtime: Runtime = test_runtime();
    // The client keeps its end open, so that only a shutdown of the server ends the connection.
    let (_client, mut server): (TcpStream, TcpStream) = connect();
    let shutdown: ShutdownRequest = ShutdownRequest::default();
    // No thread drives the runtime yet, so the task is cancelled before its first poll.
    let closer: ::tokio::task::JoinHandle<()> = runtime.spawn(shut_down_on_request(
        ShutdownOnDrop(server.try_clone().expect("failed to clone the connection")),
        shutdown,
    ));
    closer.abort();

    let cancelled: JoinError = complete(&runtime, closer)
        .expect("the closer was not cancelled")
        .expect_err("the closer ended although no shutdown was requested");
    assert!(cancelled.is_cancelled(), "the closer failed: {cancelled}");

    let read: io::Result<usize> = Read::read(&mut server, &mut [0; 1]);
    assert!(matches!(read, Ok(0)), "the connection was not shut down: {read:?}");
}

#[test]
fn interrupted_run_reports_termination_only_once_a_shutdown_is_requested() {
    SHUTDOWN.with(|shutdown| shutdown.store(false, Ordering::SeqCst));
    assert_eq!(interrupted_stop_reason(), SingleThreadStopReason::Signal(Signal::SIGINT));

    SHUTDOWN.with(|shutdown| shutdown.store(true, Ordering::SeqCst));
    let stop_reason: SingleThreadStopReason<u64> = interrupted_stop_reason();
    SHUTDOWN.with(|shutdown| shutdown.store(false, Ordering::SeqCst));
    assert_eq!(stop_reason, SingleThreadStopReason::Terminated(Signal::SIGKILL));
}

#[test]
fn waiting_for_a_client_ends_once_a_shutdown_is_requested() {
    let runtime: Runtime = test_runtime();
    let shutdown: ShutdownRequest = ShutdownRequest::default();
    let mut waiting: Pin<Box<dyn Future<Output = Accepted> + '_>> =
        Box::pin(accept_client(bind(), &shutdown));

    let polled: Poll<Accepted> = poll_once(&runtime, &mut waiting);
    assert!(polled.is_pending(), "the server stopped waiting for a client: {polled:?}");
    shutdown.request();

    let accepted: Accepted = complete(&runtime, waiting)
        .expect("the server kept waiting for a client once a shutdown was requested");
    assert!(matches!(accepted, Ok(None)), "unexpected outcome of the wait: {accepted:?}");
}

#[test]
fn waiting_for_a_client_ends_once_a_client_connects() {
    let runtime: Runtime = test_runtime();
    let listener: TcpListener = bind();
    let address: SocketAddr = listener
        .local_addr()
        .expect("failed to get the address of the listener");
    // The connection completes before the server accepts it.
    let client: TcpStream = TcpStream::connect(address).expect("failed to connect to the listener");
    let client_address: SocketAddr = client
        .local_addr()
        .expect("failed to get the address of the client");
    let shutdown: ShutdownRequest = ShutdownRequest::default();

    let accepted: Accepted = complete(&runtime, accept_client(listener, &shutdown))
        .expect("the server kept waiting for a client that connected");
    let (_stream, peer): (::tokio::net::TcpStream, SocketAddr) = accepted
        .expect("failed to accept the client")
        .expect("the server stopped waiting although no shutdown was requested");
    assert_eq!(peer, client_address);
}
