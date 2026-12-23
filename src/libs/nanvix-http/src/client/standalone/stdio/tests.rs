// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use crate::client::{
    standalone::EndpointRelay,
    HttpClient,
    StandaloneState,
};
use ::std::{
    path::Path,
    pin::Pin,
    sync::{
        atomic::{
            AtomicUsize,
            Ordering,
        },
        Arc,
    },
    task::{
        Context,
        Poll,
    },
};
use ::tempfile::TempDir;
use ::tokio::time::timeout;
use ::user_vm_api::UserVmIdentifier;

/// Time within which the relay is expected to make progress.
const RELAY_TIMEOUT: Duration = Duration::from_secs(10);

/// Time for which a request that waits for the relay is expected to stay pending.
const PENDING_TIME: Duration = Duration::from_millis(100);

/// Guest side of the I/O channels of a fake VM.
struct FakeGuest {
    /// Writes to the standard output.
    stdout: mpsc::Sender<Vec<u8>>,
    /// Writes to the standard error, if it is kept apart.
    stderr: Option<mpsc::Sender<Vec<u8>>>,
    /// Reads the standard input.
    stdin: mpsc::Receiver<Vec<u8>>,
}

/// Output endpoint whose writes fail, or its flushes if `.0` holds, and which counts in `.1` the
/// writes and flushes that it gets.
struct FailingEndpoint(bool, Arc<AtomicUsize>);

impl EndpointRelay {
    /// Waits for the relay to stop, as it does once the output of the guest ends.
    async fn join(self) {
        timeout(RELAY_TIMEOUT, self.task)
            .await
            .expect("relay should stop")
            .expect("relay failed");
    }
}

impl FakeGuest {
    /// Creates the I/O channels of a fake VM, which keeps the standard error apart if asked to.
    fn new(separate_stderr: bool) -> (Self, StandaloneVmIo) {
        let (stdout, output_rx) = mpsc::channel(1);
        let (stderr, error_rx) = mpsc::channel(1);
        let (input_tx, stdin) = mpsc::channel(1);
        let io: StandaloneVmIo = StandaloneVmIo {
            output_rx,
            error_rx: separate_stderr.then_some(error_rx),
            input_tx,
        };
        let guest: Self = Self {
            stdout,
            stderr: separate_stderr.then_some(stderr),
            stdin,
        };
        (guest, io)
    }

    /// Starts relaying the standard streams of a fake guest with `endpoints`.
    fn relay(endpoints: StdioEndpoints) -> (Self, EndpointRelay) {
        let (guest, io): (Self, StandaloneVmIo) = Self::new(endpoints.separates_stderr());
        (guest, EndpointRelay::spawn(endpoints, io))
    }

    /// Reads the standard input of the guest to its end.
    async fn read_stdin(&mut self) -> Vec<u8> {
        let mut input: Vec<u8> = Vec::new();
        while let Some(data) = timeout(RELAY_TIMEOUT, self.stdin.recv())
            .await
            .expect("the standard input should reach its end")
        {
            input.extend(data);
        }
        input
    }

    /// Writes to the standard error, and then stops the guest, which ends the relay.
    async fn exit(mut self, stderr: &str, relay: EndpointRelay) {
        let stderr_tx: mpsc::Sender<Vec<u8>> = self.stderr.take().expect("stderr should be apart");
        write(&stderr_tx, stderr).await;
        drop((self, stderr_tx));
        relay.join().await;
    }
}

impl FailingEndpoint {
    /// Counts a write, or a flush, which fails as the endpoint fails them, or else returns `done`.
    fn count<T>(&self, flush: bool, done: T) -> Poll<io::Result<T>> {
        self.1.fetch_add(1, Ordering::SeqCst);
        let failure: io::Error = io::ErrorKind::BrokenPipe.into();
        Poll::Ready((flush != self.0).then_some(done).ok_or(failure))
    }
}

impl AsyncWrite for FailingEndpoint {
    fn poll_write(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.count(false, data.len())
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.count(true, ())
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

/// Opens host endpoints.
async fn open(paths: StdioPaths<'_>) -> StdioEndpoints {
    StdioEndpoints::open(paths, RELAY_TIMEOUT)
        .await
        .expect("failed to open endpoints")
}

/// Returns an output endpoint that writes to `writer`.
fn endpoint(writer: impl AsyncWrite + Send + Unpin + 'static) -> OutputEndpoint {
    Box::new(writer)
}

/// Writes to an output stream of a fake guest, once the relay took what it wrote before.
async fn write(stream: &mpsc::Sender<Vec<u8>>, data: impl Into<Vec<u8>>) {
    timeout(RELAY_TIMEOUT, stream.send(data.into()))
        .await
        .expect("relay should take output")
        .expect("relay should not stop");
}

/// Returns the paths of host endpoints.
fn paths<'a>(
    stdin: Option<&'a str>,
    stdout: Option<&'a str>,
    stderr: Option<&'a str>,
) -> StdioPaths<'a> {
    StdioPaths {
        stdin,
        stdout,
        stderr,
    }
}

/// Returns the path of a file in a directory.
fn path_in(directory: &TempDir, name: &str) -> String {
    directory.path().join(name).to_string_lossy().into_owned()
}

#[tokio::test]
async fn relay_reads_and_appends_to_files() {
    let directory: TempDir = TempDir::new().expect("failed to create temporary directory");
    let (stdin, stdout, stderr): (String, String, String) =
        (path_in(&directory, "in"), path_in(&directory, "out"), path_in(&directory, "err"));
    ::std::fs::write(&stdin, b"input").expect("failed to write stdin file");
    ::std::fs::write(&stdout, b"old;").expect("failed to write stdout file");
    let endpoints: StdioEndpoints = open(paths(Some(&stdin), Some(&stdout), Some(&stderr))).await;
    let (mut guest, relay) = FakeGuest::relay(endpoints);

    assert_eq!(guest.read_stdin().await, b"input", "the guest should read the file to its end");
    for data in ["out", "put"] {
        write(&guest.stdout, data).await;
    }
    guest.exit("err", relay).await;
    assert_eq!(::std::fs::read(&stdout).expect("no stdout file"), b"old;output");
    assert_eq!(::std::fs::read(&stderr).expect("no stderr file"), b"err");
}

#[tokio::test]
async fn relay_shares_files_and_discards_lost_output() {
    let directory: TempDir = TempDir::new().expect("failed to create temporary directory");
    let log: String = path_in(&directory, "log");
    let endpoints: StdioEndpoints = open(paths(None, Some(&log), Some(&log))).await;
    assert!(endpoints.stderr.is_none(), "the same path should name one endpoint");
    let (mut guest, relay) = FakeGuest::relay(endpoints);

    // Without an endpoint, the standard input is at its end at once.
    assert!(guest.read_stdin().await.is_empty());
    for data in ["1", "2", "3"] {
        write(&guest.stdout, data).await;
    }
    drop(guest);
    relay.join().await;
    assert_eq!(::std::fs::read(&log).expect("no log file"), b"123");

    // Without an endpoint, or once its endpoint fails a write or a flush, the standard output is
    // discarded, and its endpoint gets no more writes, but the standard error goes on.
    for (fails, calls) in [(None, 0), (Some(false), 1), (Some(true), 2)] {
        let mut endpoints: StdioEndpoints = open(paths(None, None, Some(&log))).await;
        let count: Arc<AtomicUsize> = Arc::default();
        endpoints.stdout = fails.map(|flushes| endpoint(FailingEndpoint(flushes, count.clone())));
        let (guest, relay) = FakeGuest::relay(endpoints);
        for _ in 0..3 {
            write(&guest.stdout, "lost").await;
        }
        guest.exit("4", relay).await;
        assert_eq!(count.load(Ordering::SeqCst), calls, "{fails:?}");
    }
    assert_eq!(::std::fs::read(&log).expect("no log file"), b"123444");
}

#[tokio::test(flavor = "multi_thread")]
async fn release_completes_started_write_and_drops_queued_ones() {
    let (writer, mut reader) = ::tokio::io::duplex(1);
    let mut endpoints: StdioEndpoints = open(paths(None, None, None)).await;
    endpoints.stdout = Some(endpoint(writer));
    let (guest, relay) = FakeGuest::relay(endpoints);
    // The relay starts a write, which the endpoint takes a byte at a time, and the next one waits.
    write(&guest.stdout, "started").await;
    let mut output: Vec<u8> = vec![0u8; 1];
    timeout(RELAY_TIMEOUT, reader.read_exact(&mut output))
        .await
        .expect("the write should start")
        .expect("failed to read endpoint");
    write(&guest.stdout, "queued").await;
    let mut relay: Option<EndpointRelay> = Some(relay);
    let mut released = ::std::pin::pin!(EndpointRelay::release(&mut relay));
    assert!(timeout(PENDING_TIME, &mut released).await.is_err(), "the write should end first");
    timeout(RELAY_TIMEOUT, reader.read_to_end(&mut output))
        .await
        .expect("release should close the endpoint")
        .expect("failed to read endpoint");
    assert!(timeout(RELAY_TIMEOUT, released).await.is_ok(), "release should end with the write");
    assert_eq!(output, b"started", "release should drop the queued write");
    drop(guest);
}

#[tokio::test(flavor = "multi_thread")]
async fn serve_new_relays_to_endpoints_instead_of_gateway() {
    let directory: TempDir = TempDir::new().expect("failed to create temporary directory");
    let state: Arc<StandaloneState> =
        Arc::new(StandaloneState::new(crate::server::tests::test_config(directory.path(), None)));
    let mut new_message: message::New = message::New {
        program: path_in(&directory, "program.elf"),
        stdin: Some(path_in(&directory, "missing")),
        ..message::New::default()
    };
    // A NEW request whose endpoints do not open starts no VM.
    assert!(HttpClient::serve_new(state.clone(), &new_message)
        .await
        .is_err());
    let wait: message::Wait = message::Wait {
        user_vm_id: UserVmIdentifier::new(1),
    };
    assert!(HttpClient::serve_wait(state.clone(), &wait).await.is_err(), "no VM should start");

    // An empty path names no endpoint.
    new_message.stdin = Some(String::new());
    new_message.stdout = Some(path_in(&directory, "out"));
    let response: message::NewResponse = HttpClient::serve_new(state.clone(), &new_message)
        .await
        .expect("failed to start VM");
    assert!(response.gateway_sockaddr.is_empty(), "endpoints should replace the gateway");
    assert!(Path::new(&path_in(&directory, "out")).exists(), "stdout file should be created");

    // Once the VM exited, WAIT replies only once the relay gave the last output of the guest to its
    // endpoint, and closed it: here, the relay of a fake guest, whose endpoint takes a byte at once.
    let (guest, io): (FakeGuest, StandaloneVmIo) = FakeGuest::new(false);
    let (writer, mut reader) = ::tokio::io::duplex(1);
    let mut endpoints: StdioEndpoints = open(paths(None, None, None)).await;
    endpoints.stdout = Some(endpoint(writer));
    let exit_code = {
        let mut vm = state.vm.lock().await;
        let vm = vm.as_mut().expect("VM should be started");
        EndpointRelay::release(&mut vm.endpoints).await;
        vm.endpoints = Some(EndpointRelay::spawn(endpoints, io));
        vm.exit_code.clone()
    };
    assert!(HttpClient::wait_for_exit(exit_code).await.is_ok(), "VM should exit");
    write(&guest.stdout, "output").await;
    drop(guest);
    let wait: message::Wait = message::Wait {
        user_vm_id: response.user_vm_id,
    };
    let mut waiting = ::std::pin::pin!(HttpClient::serve_wait(state.clone(), &wait));
    assert!(timeout(PENDING_TIME, &mut waiting).await.is_err(), "WAIT should wait for the relay");
    let mut output: Vec<u8> = Vec::new();
    timeout(RELAY_TIMEOUT, reader.read_to_end(&mut output))
        .await
        .expect("the relay should close the endpoint")
        .expect("failed to read endpoint");
    assert_eq!(output, b"output", "the endpoint should get all output before it closes");
    let exit: message::WaitResponse = timeout(RELAY_TIMEOUT, waiting)
        .await
        .expect("WAIT should reply once the relay stops")
        .expect("failed to wait for VM");
    assert_eq!(exit.exit_code, -1, "VM without a kernel should fail");
    state.cleanup().await;
}
