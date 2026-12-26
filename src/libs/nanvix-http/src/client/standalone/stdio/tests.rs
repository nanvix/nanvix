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
#[cfg(windows)]
use ::tokio::net::windows::named_pipe::{
    NamedPipeServer,
    ServerOptions,
};
#[cfg(unix)]
use ::tokio::task::JoinHandle;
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

/// Returns an output endpoint that writes to `writer`, as to a file.
fn endpoint(writer: impl AsyncWrite + Send + Unpin + 'static) -> OutputEndpoint {
    OutputEndpoint {
        writer: Box::new(writer),
        pipe: false,
        reader: None,
        #[cfg(windows)]
        thread: None,
    }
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

/// Creates the first instance of a named pipe, as its server.
#[cfg(windows)]
fn pipe_server(name: &str) -> NamedPipeServer {
    ServerOptions::new()
        .first_pipe_instance(true)
        .create(name)
        .expect("failed to create named pipe")
}

/// Creates a FIFO in a directory, and returns its path.
#[cfg(unix)]
fn mkfifo(directory: &TempDir, name: &str) -> String {
    let path: String = path_in(directory, name);
    let c_path: ::std::ffi::CString =
        ::std::ffi::CString::new(path.clone()).expect("path should have no NUL");
    // SAFETY: `c_path` is a valid NUL-terminated string.
    assert_eq!(unsafe { ::libc::mkfifo(c_path.as_ptr(), 0o600) }, 0, "mkfifo failed");
    path
}

/// Opens a FIFO for reading, without waiting for its writer.
#[cfg(unix)]
fn receiver(path: &str) -> pipe::Receiver {
    pipe::OpenOptions::new()
        .open_receiver(path)
        .expect("failed to open FIFO for reading")
}

/// Reads a FIFO to its end, which must come within the time limit of the relay.
#[cfg(unix)]
async fn read_all(mut fifo: pipe::Receiver) -> Vec<u8> {
    let mut received: Vec<u8> = Vec::new();
    timeout(RELAY_TIMEOUT, fifo.read_to_end(&mut received))
        .await
        .expect("the FIFO should reach its end")
        .expect("failed to read FIFO");
    received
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
    let (log, log_alias): (String, String) =
        (path_in(&directory, "log"), path_in(&directory, "./log"));
    let endpoints: StdioEndpoints = open(paths(None, Some(&log), Some(&log_alias))).await;
    assert!(endpoints.stderr.is_none(), "paths of the same file should share one endpoint");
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

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn relay_waits_for_fifo_peers_and_outlives_readers() {
    let directory: TempDir = TempDir::new().expect("failed to create temporary directory");
    let fifos: [String; 3] = ["in", "out", "err"].map(|name| mkfifo(&directory, name));
    // The other ends of the FIFOs open in any order, while the endpoints open, and none of them
    // blocks: a reader opens at once, and a writer once its reader did.
    let [output, error]: [pipe::Receiver; 2] = [receiver(&fifos[1]), receiver(&fifos[2])];
    let input = timeout(RELAY_TIMEOUT, async {
        loop {
            match pipe::OpenOptions::new().open_sender(&fifos[0]) {
                Err(failed) if failed.raw_os_error() == Some(::libc::ENXIO) => {
                    sleep(OPEN_RETRY_INTERVAL).await;
                },
                opened => break opened.expect("failed to open stdin FIFO"),
            }
        }
    });
    let (endpoints, input) =
        ::tokio::join!(open(paths(Some(&fifos[0]), Some(&fifos[1]), Some(&fifos[2]))), input);
    let mut input: pipe::Sender = input.expect("the stdin FIFO should open for writing");
    let (mut guest, relay) = FakeGuest::relay(endpoints);

    input.write_all(b"input").await.expect("stdin write failed");
    drop(input);
    assert_eq!(guest.read_stdin().await, b"input", "the guest should read stdin to its end");

    // Output that nobody reads waits for the next reader, even once the guest exited.
    drop(output);
    write(&guest.stdout, "kept").await;
    let exited: JoinHandle<()> = ::tokio::spawn(guest.exit("err", relay));
    let errors: JoinHandle<Vec<u8>> = ::tokio::spawn(read_all(error));
    ::tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!exited.is_finished(), "the relay should wait for a reader to take the rest");
    assert_eq!(read_all(receiver(&fifos[1])).await, b"kept", "a new reader gets the rest");
    exited
        .await
        .expect("relay should stop once a reader took the rest");
    assert_eq!(errors.await.expect("stderr reader failed"), b"err");
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn fifo_opens_give_up_without_permission_for_the_other_end() {
    use ::std::os::unix::fs::PermissionsExt;
    let directory: TempDir = TempDir::new().expect("failed to create temporary directory");
    let fifo: String = mkfifo(&directory, "fifo");
    // nanvixd may open the FIFO only for reading, as stdin, or only for writing, as stdout.
    for (mode, named) in [
        (0o400, paths(Some(&fifo), None, None)),
        (0o200, paths(None, Some(&fifo), None)),
    ] {
        ::std::fs::set_permissions(&fifo, ::std::fs::Permissions::from_mode(mode))
            .expect("failed to set FIFO permissions");
        let opened: Result<StdioEndpoints> =
            StdioEndpoints::open(named, Duration::from_millis(100)).await;
        assert!(opened.is_err(), "FIFO without a peer should not open (mode={mode:o})");
    }
    // No read end is left open, even by an open whose request stops waiting for it, as once another
    // endpoint failed, which interrupts it at once: a writer that does not wait finds no reader.
    ::std::fs::set_permissions(&fifo, ::std::fs::Permissions::from_mode(0o600))
        .expect("failed to set FIFO permissions");
    let deadline: Instant = Instant::now() + RELAY_TIMEOUT;
    let (pinned, _): (File, bool) = pin(&fifo, deadline).await.expect("failed to pin FIFO");
    let mut reading = Box::pin(open_fifo_reader(pinned, deadline));
    assert!(timeout(PENDING_TIME, &mut reading).await.is_err(), "the open should wait");
    drop(reading);
    ::tokio::time::sleep(PENDING_TIME).await;
    let writer: ::std::io::Result<pipe::Sender> = pipe::OpenOptions::new().open_sender(&fifo);
    let error: Option<i32> = writer.err().and_then(|error| error.raw_os_error());
    assert_eq!(error, Some(::libc::ENXIO), "a read end of the FIFO is still open");

    // nanvixd must be allowed to read a FIFO for stdout, even once its reader opened it, unless it
    // runs as root, which may read it all the same.
    let _reader: pipe::Receiver = pipe::OpenOptions::new()
        .open_receiver(&fifo)
        .expect("failed to open FIFO reader");
    ::std::fs::set_permissions(&fifo, ::std::fs::Permissions::from_mode(0o200))
        .expect("failed to set FIFO permissions");
    let opened: Result<StdioEndpoints> =
        StdioEndpoints::open(paths(None, Some(&fifo), None), RELAY_TIMEOUT).await;
    let error: Option<io::ErrorKind> = opened
        .err()
        .and_then(|error| error.downcast_ref::<io::Error>().map(io::Error::kind));
    // SAFETY: `geteuid()` has no preconditions.
    let denied: bool = unsafe { ::libc::geteuid() } != 0;
    assert_eq!(error, denied.then_some(io::ErrorKind::PermissionDenied), "write-only FIFO opened");
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn fifo_open_stops_at_its_deadline() {
    let directory: TempDir = TempDir::new().expect("failed to create temporary directory");
    let fifo: String = mkfifo(&directory, "fifo");
    // An output endpoint gives up at its deadline, which falls here between two retries of its
    // open, once nobody read the FIFO by then, and then opens it no more: a reader that opens the
    // FIFO next sees no writer come and go, which would give it an end of file.
    let named: StdioPaths<'_> = paths(None, Some(&fifo), None);
    let opened: Result<StdioEndpoints> =
        StdioEndpoints::open(named, OPEN_RETRY_INTERVAL * 21 / 2).await;
    assert!(opened.is_err(), "FIFO without a reader should not open");
    let reader: pipe::Receiver = receiver(&fifo);
    let ready: bool = timeout(PENDING_TIME, reader.readable()).await.is_ok();
    assert!(!ready, "a writer came and went once the open gave up");
}

#[cfg(unix)]
#[tokio::test]
async fn fifo_open_gives_up_with_interrupt_signal_blocked() {
    let directory: TempDir = TempDir::new().expect("failed to create temporary directory");
    let fifo: String = mkfifo(&directory, "fifo");
    // SAFETY: an all-zero `sigset_t` is a valid value, which `sigemptyset()` then initializes.
    let (mut blocked, mut previous): (::libc::sigset_t, ::libc::sigset_t) =
        unsafe { (::std::mem::zeroed(), ::std::mem::zeroed()) };
    // The thread that opens the FIFO inherits the mask of this one, as it starts it.
    // SAFETY: `blocked` and `previous` are valid signal sets.
    unsafe {
        ::libc::sigemptyset(&mut blocked);
        ::libc::sigaddset(&mut blocked, INTERRUPT_SIGNAL);
        ::libc::pthread_sigmask(::libc::SIG_BLOCK, &blocked, &mut previous);
    }
    let named: StdioPaths<'_> = paths(Some(&fifo), None, None);
    let opened = timeout(RELAY_TIMEOUT, StdioEndpoints::open(named, Duration::from_millis(100)));
    let opened: Option<Result<StdioEndpoints>> = opened.await.ok();
    // SAFETY: `previous` holds the mask of this thread before this test.
    unsafe { ::libc::pthread_sigmask(::libc::SIG_SETMASK, &previous, ::std::ptr::null_mut()) };
    let opened: Result<StdioEndpoints> = opened.expect("the open should give up at its deadline");
    assert!(opened.is_err(), "FIFO without a writer should not open");
}

#[cfg(windows)]
#[tokio::test]
async fn relay_uses_named_pipes_and_drops_broken_ones() {
    let names: [String; 3] = ["in", "out", "err"]
        .map(|name| format!(r"\\.\pipe\nanvix-http-stdio-{}-{name}", ::std::process::id()));
    let mut servers: Vec<NamedPipeServer> = names.iter().map(|name| pipe_server(name)).collect();
    let endpoints: StdioEndpoints =
        open(paths(Some(&names[0]), Some(&names[1]), Some(&names[2]))).await;
    for server in &servers {
        server.connect().await.expect("client should be connected");
    }
    let mut error: NamedPipeServer = servers.pop().expect("no stderr pipe");
    let mut output: NamedPipeServer = servers.pop().expect("no stdout pipe");
    let mut input: NamedPipeServer = servers.pop().expect("no stdin pipe");
    let (mut guest, relay) = FakeGuest::relay(endpoints);

    input.write_all(b"input").await.expect("stdin write failed");
    drop(input);
    assert_eq!(guest.read_stdin().await, b"input", "the guest should read stdin to its end");

    write(&guest.stdout, "out").await;
    let mut received: [u8; 3] = [0u8; 3];
    output
        .read_exact(&mut received)
        .await
        .expect("failed to read stdout pipe");
    assert_eq!(&received, b"out");
    // Once the server of stdout goes away, the output of stdout is discarded, and stderr goes on.
    drop(output);
    for data in ["lost", "lost"] {
        write(&guest.stdout, data).await;
    }
    guest.exit("err", relay).await;
    let mut received: Vec<u8> = Vec::new();
    error
        .read_to_end(&mut received)
        .await
        .expect("failed to read stderr pipe");
    assert_eq!(received, b"err", "stderr should get its output, and then EOF");
}

#[cfg(windows)]
#[tokio::test]
async fn named_pipe_spelled_twice_opens_once() {
    let name: String = format!(r"\\.\pipe\nanvix-http-stdio-{}-shared-ä", ::std::process::id());
    let alias: String = format!(r"\\?\PIPE\NANVIX-HTTP-STDIO-{}-SHARED-Ä", ::std::process::id());
    // The named pipe has a single instance, which a second client would wait for in vain.
    let _server: NamedPipeServer = pipe_server(&name);
    let endpoints: StdioEndpoints =
        StdioEndpoints::open(paths(None, Some(&name), Some(&alias)), Duration::from_secs(1))
            .await
            .expect("the named pipe should open once");
    assert!(endpoints.stderr.is_none(), "two spellings of a named pipe should share one endpoint");
    assert!(!endpoints.separates_stderr(), "stdout and stderr should go to the same endpoint");
}

#[cfg(windows)]
#[tokio::test]
async fn relay_cancels_named_pipe_write_once_stopped() {
    const SIZE: usize = 1 << 20;
    let name: String = format!(r"\\.\pipe\nanvix-http-stdio-{}-stalled", ::std::process::id());
    let mut server: NamedPipeServer = pipe_server(&name);
    let endpoints: StdioEndpoints = open(paths(None, Some(&name), None)).await;
    server.connect().await.expect("client should be connected");
    let (guest, relay) = FakeGuest::relay(endpoints);

    // A write that the server does not read waits, until the relay stops, which cancels it.
    write(&guest.stdout, vec![0u8; SIZE]).await;
    let mut first: [u8; 1] = [0u8; 1];
    server
        .read_exact(&mut first)
        .await
        .expect("the write should start");
    relay.stop.send_replace(true);
    relay.join().await;
    // The pipe is closed by then: the server reads what the pipe holds, and then EOF.
    let mut received: Vec<u8> = Vec::new();
    timeout(RELAY_TIMEOUT, server.read_to_end(&mut received))
        .await
        .expect("the pipe should be closed")
        .expect("failed to read the pipe");
    assert!(received.len() + 1 < SIZE, "the rest of the write should be dropped");
    drop(guest);
}
