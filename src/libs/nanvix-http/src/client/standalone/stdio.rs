// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Host endpoints of the standard streams of a guest.
//!
//! A NEW request may name host endpoints for the standard streams of its guest, instead of getting
//! a gateway endpoint: a named pipe (`\\.\pipe\...`) on Windows, a FIFO on Unix, or a file. nanvixd
//! opens them as a client before it starts the VM, and relays each write of the guest to its
//! endpoint as it is, without buffering. A stream that the request does not name behaves as
//! `/dev/null`. Once the guest exits, the relay writes the output that is still queued, and then
//! closes the endpoints, so that their readers get EOF after the last byte.
//!
//! A FIFO of the standard input opens without waiting for a writer, as its client may have closed
//! its write end already: `ctr run` does so with an empty standard input. A writer may still open
//! it until the deadline of the request: the guest reads what it writes, and then EOF, once every
//! writer closed the FIFO. If none opened it by the deadline, the guest gets EOF then.
//!
//! The guest does not notice an output endpoint whose reader goes away. On Unix, nanvixd holds a
//! read end of each output FIFO, which it must be allowed to read, so that the writes of the guest
//! wait while nobody reads, and a reader that opens the FIFO again gets the rest: the relay closes
//! the FIFO once a reader took it all. An endpoint that fails, such as a named pipe whose server
//! went away, gets no more output: the relay logs it once, and discards the rest of the stream.

//==================================================================================================
// Imports
//==================================================================================================

use crate::message;
use ::anyhow::{
    Context,
    Result,
};
use ::log::{
    debug,
    warn,
};
#[cfg(unix)]
use ::std::{
    ffi::CString,
    fs::{
        File,
        OpenOptions,
    },
    os::unix::{
        fs::{
            FileTypeExt,
            OpenOptionsExt,
        },
        io::AsRawFd,
    },
    path::PathBuf,
};
use ::std::{
    future::Future,
    io,
    time::Duration,
};
#[cfg(windows)]
use ::tokio::net::windows::named_pipe::ClientOptions;
use ::tokio::{
    io::{
        AsyncRead,
        AsyncReadExt,
        AsyncWrite,
        AsyncWriteExt,
    },
    sync::{
        mpsc,
        oneshot,
        watch,
    },
    time::{
        sleep,
        timeout_at,
        Instant,
    },
};
#[cfg(unix)]
use ::tokio::{
    net::unix::pipe,
    time::sleep_until,
};
use ::uservm::standalone::StandaloneVmIo;

//==================================================================================================
// Constants
//==================================================================================================

/// Time within which the host endpoints that a NEW request names must open, and within which a
/// writer must open a FIFO of the standard input, which otherwise ends.
pub(super) const ENDPOINT_OPEN_TIMEOUT: Duration = Duration::from_secs(10);

/// Size of the buffer into which the relay reads the standard input endpoint.
const INPUT_BUFFER_SIZE: usize = 4096;

/// Interval at which an endpoint that cannot be opened yet is opened again: a named pipe whose
/// instances are busy on Windows, or a FIFO without a reader on Unix. The relay checks at this
/// interval whether a writer opened a FIFO of the standard input, and interrupts a named pipe write
/// that it cancels, until the write ends.
const OPEN_RETRY_INTERVAL: Duration = Duration::from_millis(10);

/// Interval at which the relay checks whether a reader took what an output FIFO still holds.
#[cfg(unix)]
const FIFO_DRAIN_INTERVAL: Duration = Duration::from_millis(50);

/// Error with which opening a named pipe whose instances are all busy fails (`ERROR_PIPE_BUSY`).
#[cfg(windows)]
const ERROR_PIPE_BUSY: i32 = 231;

//==================================================================================================
// Structures
//==================================================================================================

/// Reads the host endpoint of the standard input of a guest.
type InputReader = Box<dyn AsyncRead + Send + Unpin>;

///
/// # Description
///
/// Host endpoint from which the guest reads its standard input.
///
enum InputEndpoint {
    /// File, or named pipe, which the relay reads.
    Reader(InputReader),
    /// FIFO, open for reading without blocking, and the deadline until which a writer may open it
    /// (see [`wait_for_writer()`]).
    #[cfg(unix)]
    Fifo(File, Instant),
}

/// Write that the thread of a [`PipeWriter`] makes, along with where it reports its result.
#[cfg(windows)]
type PipeWrite = (Vec<u8>, oneshot::Sender<io::Result<()>>);

///
/// # Description
///
/// Host endpoint to which the guest writes one of its output streams.
///
struct OutputEndpoint {
    /// Writes to the endpoint.
    writer: Box<dyn AsyncWrite + Send + Unpin>,
    /// Whether the endpoint is a pipe, whose writes may wait for a reader for ever: the relay
    /// cancels them once asked to stop. A file write goes on once started, so the relay completes
    /// it.
    pipe: bool,
    /// Read end of an output FIFO, which nanvixd holds on Unix so that the writes to the FIFO do
    /// not fail once its reader goes away. It is closed after `writer`.
    #[cfg_attr(not(unix), allow(dead_code))]
    reader: Option<::std::fs::File>,
    /// Thread of the [`PipeWriter`] of a named pipe on Windows, which the relay waits for once done
    /// with the endpoint, so that the pipe is closed by then.
    #[cfg(windows)]
    thread: Option<::std::thread::JoinHandle<()>>,
}

///
/// # Description
///
/// Client end of a named pipe to which the guest writes, on Windows: a thread of its own writes to
/// it, through a synchronous handle, so that a write completes once the pipe took all of its bytes,
/// which `flush()` waits for, and so that a write that waits for the server to read can be
/// cancelled (`CancelSynchronousIo()`). A client that tokio opens (overlapped) instead goes on
/// writing in the background, even once closed, so that output could land after the relay stopped.
///
#[cfg(windows)]
struct PipeWriter {
    /// Sends each write to the thread.
    writes: ::std::sync::mpsc::Sender<PipeWrite>,
    /// Result of the write in progress, if any.
    written: Option<oneshot::Receiver<io::Result<()>>>,
}

///
/// # Description
///
/// Paths of the host endpoints that a NEW request names for the standard streams of its guest.
///
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct StdioPaths<'a> {
    /// Endpoint of the standard input, if any.
    stdin: Option<&'a str>,
    /// Endpoint of the standard output, if any.
    stdout: Option<&'a str>,
    /// Endpoint of the standard error, if any.
    stderr: Option<&'a str>,
}

///
/// # Description
///
/// Host endpoints of the standard streams of a guest, once they are open.
///
pub(super) struct StdioEndpoints {
    /// Endpoint of the standard input, if any.
    stdin: Option<InputEndpoint>,
    /// Endpoint of the standard output, if any.
    stdout: Option<OutputEndpoint>,
    /// Endpoint of the standard error, unless it names none, or the endpoint of `stdout`.
    stderr: Option<OutputEndpoint>,
    /// Whether the standard error goes elsewhere than the standard output.
    separate_stderr: bool,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl OutputEndpoint {
    ///
    /// # Description
    ///
    /// Waits for a reader to take what an output FIFO still holds, which goes away with its last
    /// open end. It returns at once for any other endpoint.
    ///
    async fn drain(&mut self) {
        #[cfg(unix)]
        if let Some(reader) = &self.reader {
            let mut pending: ::libc::c_int = 0;
            // SAFETY: `reader` is an open FIFO, and `pending` holds the count that it reports.
            while unsafe { ::libc::ioctl(reader.as_raw_fd(), ::libc::FIONREAD, &mut pending) } == 0
                && pending > 0
            {
                sleep(FIFO_DRAIN_INTERVAL).await;
            }
        }
    }

    ///
    /// # Description
    ///
    /// Closes an endpoint, if any. A named pipe on Windows is closed once this returns: its thread
    /// ends once its write in progress, if any, ends, which this cancels, if asked to.
    ///
    /// # Parameters
    ///
    /// - `endpoint`: Endpoint to close, if any. Its writer is dropped first, which ends its thread.
    /// - `cancel`: Whether to cancel the write in progress, if any.
    ///
    async fn close(endpoint: Option<Self>, cancel: bool) {
        #[cfg(windows)]
        if let Some(thread) = endpoint.and_then(|endpoint| endpoint.thread) {
            use ::std::os::windows::io::AsRawHandle;
            use ::windows_sys::Win32::System::IO::CancelSynchronousIo;
            while !thread.is_finished() {
                if cancel {
                    // SAFETY: `thread` is not joined, so that its handle is open.
                    unsafe { CancelSynchronousIo(thread.as_raw_handle()) };
                }
                sleep(OPEN_RETRY_INTERVAL).await;
            }
        }
        #[cfg(not(windows))]
        let _ = (endpoint, cancel);
    }
}

#[cfg(windows)]
impl AsyncWrite for PipeWriter {
    fn poll_write(
        mut self: ::std::pin::Pin<&mut Self>,
        cx: &mut ::std::task::Context<'_>,
        buf: &[u8],
    ) -> ::std::task::Poll<io::Result<usize>> {
        ::std::task::ready!(self.as_mut().poll_flush(cx))?;
        let (written_tx, written_rx) = oneshot::channel::<io::Result<()>>();
        if self.writes.send((buf.to_vec(), written_tx)).is_err() {
            return ::std::task::Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()));
        }
        self.written = Some(written_rx);
        ::std::task::Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(
        mut self: ::std::pin::Pin<&mut Self>,
        cx: &mut ::std::task::Context<'_>,
    ) -> ::std::task::Poll<io::Result<()>> {
        let Some(written) = self.written.as_mut() else {
            return ::std::task::Poll::Ready(Ok(()));
        };
        let written: io::Result<()> = ::std::task::ready!(::std::pin::Pin::new(written).poll(cx))
            .unwrap_or_else(|_| Err(io::ErrorKind::BrokenPipe.into()));
        self.written = None;
        ::std::task::Poll::Ready(written)
    }

    fn poll_shutdown(
        self: ::std::pin::Pin<&mut Self>,
        cx: &mut ::std::task::Context<'_>,
    ) -> ::std::task::Poll<io::Result<()>> {
        self.poll_flush(cx)
    }
}

impl<'a> StdioPaths<'a> {
    ///
    /// # Description
    ///
    /// Returns the paths of the host endpoints that a NEW request names, where an empty path names
    /// none.
    ///
    /// # Parameters
    ///
    /// - `message`: NEW request.
    ///
    /// # Returns
    ///
    /// The paths of the endpoints, or `None` if the request names none.
    ///
    pub(super) fn of(message: &'a message::New) -> Option<Self> {
        let named = |path: &'a Option<String>| path.as_deref().filter(|path| !path.is_empty());
        let paths: Self = Self {
            stdin: named(&message.stdin),
            stdout: named(&message.stdout),
            stderr: named(&message.stderr),
        };
        (paths.stdin.is_some() || paths.stdout.is_some() || paths.stderr.is_some()).then_some(paths)
    }
}

impl StdioEndpoints {
    ///
    /// # Description
    ///
    /// Opens host endpoints, all at the same time, so that a client may open their other ends in
    /// any order. Standard output and error that name the same file share one endpoint, which then
    /// gets both streams in the order in which the guest writes them. A FIFO of the standard input
    /// opens without waiting for a writer, which may open it until the deadline of the endpoints.
    ///
    /// # Parameters
    ///
    /// - `paths`: Paths of the endpoints.
    /// - `open_timeout`: Time within which the endpoints must open.
    ///
    /// # Returns
    ///
    /// On success, returns the open endpoints. On failure, returns an error if an endpoint cannot
    /// be opened in time, as an output FIFO that nobody opens for reading.
    ///
    pub(super) async fn open(paths: StdioPaths<'_>, open_timeout: Duration) -> Result<Self> {
        let deadline: Instant = Instant::now() + open_timeout;
        let shared_path: bool = paths
            .stdout
            .zip(paths.stderr)
            .is_some_and(|(stdout, stderr)| same_endpoint(stdout, stderr));
        let stderr: Option<&str> = paths.stderr.filter(|_| !shared_path);
        let (stdin, stdout, stderr) = ::tokio::try_join!(
            open_endpoint("stdin", paths.stdin, |path| open_input(path, deadline)),
            open_endpoint("stdout", paths.stdout, |path| open_output(path, deadline)),
            open_endpoint("stderr", stderr, |path| open_output(path, deadline)),
        )?;
        let ((stdout, stdout_file), (mut stderr, stderr_file)) = (stdout.unzip(), stderr.unzip());
        // Two paths may name the same file, such as `log` and `./log`.
        let shared: bool = shared_path
            || stdout_file
                .flatten()
                .is_some_and(|file| Some(file) == stderr_file.flatten());
        if shared {
            stderr = None;
        }
        Ok(Self {
            stdin,
            stdout,
            stderr,
            separate_stderr: !shared && (paths.stdout.is_some() || paths.stderr.is_some()),
        })
    }

    ///
    /// # Description
    ///
    /// Returns whether the VM must keep the standard error of the guest apart from its standard
    /// output: unless both go to the same endpoint, or to none.
    ///
    pub(super) fn separates_stderr(&self) -> bool {
        self.separate_stderr
    }

    ///
    /// # Description
    ///
    /// Relays the standard streams of a guest with the endpoints, until the output of the guest
    /// ends, and then closes the endpoints. Once asked to stop, the relay drops the output that it
    /// did not write yet, and cancels a pipe write that it started, but it completes a file write
    /// that it started, which a file would otherwise complete in the background.
    ///
    /// # Parameters
    ///
    /// - `io`: I/O channels of the guest.
    /// - `stop`: Asks the relay to stop, once it holds `true` or once it closes.
    ///
    pub(super) async fn relay(self, io: StandaloneVmIo, stop: watch::Receiver<bool>) {
        let (stdin, stdout, stderr) = (self.stdin, self.stdout, self.stderr);
        let (output_rx, error_rx, input_tx) = (io.output_rx, io.error_rx, io.input_tx);
        let input = relay_input(stdin, input_tx);
        let output = async move {
            match error_rx {
                Some(error_rx) => {
                    ::tokio::join!(
                        relay_output("stdout", output_rx, stdout, stop.clone()),
                        relay_output("stderr", error_rx, stderr, stop),
                    );
                },
                None => relay_output("stdout", output_rx, stdout, stop).await,
            }
        };
        // The standard input may end first, but the output goes on until it ends.
        ::tokio::pin!(input, output);
        ::tokio::select! {
            () = &mut output => {},
            () = &mut input => output.await,
        }
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Returns whether two paths name the same endpoint, as far as their spelling tells, so that it
/// opens once: the same path, or, on Windows, the same named pipe, whatever its prefix (`\\.\pipe\`
/// or `\\?\pipe\`) and the case of its name, which Windows ignores, as in file names.
///
/// # Parameters
///
/// - `a`: Path of an endpoint.
/// - `b`: Path of another endpoint.
///
/// # Returns
///
/// Whether both paths name the same endpoint.
///
fn same_endpoint(a: &str, b: &str) -> bool {
    #[cfg(windows)]
    if ::uservm::is_windows_named_pipe(a) && ::uservm::is_windows_named_pipe(b) {
        use ::windows_sys::Win32::Globalization::{
            CompareStringOrdinal,
            CSTR_EQUAL,
        };
        // Both prefixes are ASCII, and as long.
        let prefix: usize = r"\\.\pipe\".len();
        let name = |path: &str| -> Vec<u16> { path[prefix..].encode_utf16().collect() };
        let (a, b): (Vec<u16>, Vec<u16>) = (name(a), name(b));
        let (Ok(a_len), Ok(b_len)) = (i32::try_from(a.len()), i32::try_from(b.len())) else {
            return false;
        };
        // Windows compares the names ordinally, ignoring case as its upper case table tells.
        // SAFETY: `a` and `b` hold `a_len` and `b_len` UTF-16 code units.
        return unsafe { CompareStringOrdinal(a.as_ptr(), a_len, b.as_ptr(), b_len, 1) }
            == CSTR_EQUAL;
    }
    a == b
}

///
/// # Description
///
/// Opens the endpoint of a standard stream, if it names one.
///
/// # Parameters
///
/// - `stream`: Name of the stream.
/// - `path`: Path of the endpoint, if any.
/// - `open`: Opens the endpoint at a given path.
///
/// # Returns
///
/// On success, returns the endpoint, if any. On failure, returns an error that names the stream
/// and the endpoint.
///
async fn open_endpoint<'a, T, F>(
    stream: &str,
    path: Option<&'a str>,
    open: impl FnOnce(&'a str) -> F,
) -> Result<Option<T>>
where
    F: Future<Output = io::Result<T>>,
{
    let Some(path) = path else {
        return Ok(None);
    };
    let endpoint: T = open(path)
        .await
        .with_context(|| format!("failed to open {stream} endpoint {path}"))?;
    debug!("open_endpoint(): opened {stream} endpoint {path}");
    Ok(Some(endpoint))
}

///
/// # Description
///
/// Opens the endpoint from which the guest reads its standard input: a FIFO on Unix, without
/// waiting for a writer, or a named pipe on Windows, opened for reading only, or a file, read from
/// its start.
///
/// # Parameters
///
/// - `path`: Path of the endpoint.
/// - `deadline`: Time by which the endpoint must open, and by which a writer must open a FIFO.
///
/// # Returns
///
/// On success, returns the endpoint. On failure, returns the error of the open.
///
async fn open_input(path: &str, deadline: Instant) -> io::Result<InputEndpoint> {
    #[cfg(unix)]
    let file: ::tokio::fs::File = {
        let (pinned, fifo): (File, bool) = pin(path, deadline).await?;
        if fifo {
            return Ok(InputEndpoint::Fifo(open_fifo_reader(&pinned)?, deadline));
        }
        // Anything else opens through the descriptor that pins it, which a FIFO, whose open would
        // wait for a writer past the deadline, cannot replace meanwhile.
        let open = move || File::open(format!("/proc/self/fd/{}", pinned.as_raw_fd()));
        let file: File = timeout_at(deadline, ::tokio::task::spawn_blocking(open)).await???;
        ::tokio::fs::File::from_std(file)
    };
    #[cfg(windows)]
    let file: ::tokio::fs::File = {
        if ::uservm::is_windows_named_pipe(path) {
            let pipe = || ClientOptions::new().write(false).open(path);
            return Ok(InputEndpoint::Reader(Box::new(open_named_pipe(deadline, pipe).await?)));
        }
        timeout_at(deadline, ::tokio::fs::File::open(path)).await??
    };
    Ok(InputEndpoint::Reader(Box::new(file)))
}

///
/// # Description
///
/// Opens an endpoint to which the guest writes an output stream: a FIFO on Unix, or a named pipe
/// on Windows, opened for writing only, or a file, appended to, and created if missing.
///
/// # Parameters
///
/// - `path`: Path of the endpoint.
/// - `deadline`: Time by which the endpoint must open.
///
/// # Returns
///
/// On success, returns the endpoint, and what identifies the file that it names. On failure,
/// returns the error of the open.
///
async fn open_output(
    path: &str,
    deadline: Instant,
) -> io::Result<(OutputEndpoint, Option<FileIdentity>)> {
    #[cfg(unix)]
    let pinned: Option<File> = match pin(path, deadline).await {
        Ok((pinned, true)) => {
            let (fifo, reader, identity): (File, File, Option<FileIdentity>) =
                open_fifo_writer(pinned, deadline).await?;
            let endpoint: OutputEndpoint = OutputEndpoint {
                writer: Box::new(pipe::Sender::from_file(fifo)?),
                pipe: true,
                reader: Some(reader),
            };
            return Ok((endpoint, identity));
        },
        Ok((pinned, false)) => Some(pinned),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    #[cfg(windows)]
    if ::uservm::is_windows_named_pipe(path) {
        return Ok((open_pipe_writer(path, deadline).await?, None));
    }
    let path: String = path.to_string();
    // The open and the lookup of the identity may both block: they run on a thread of their own.
    let (file, identity): (::std::fs::File, Option<FileIdentity>) = timeout_at(
        deadline,
        ::tokio::task::spawn_blocking(move || {
            let mut options: ::std::fs::OpenOptions = ::std::fs::OpenOptions::new();
            options.append(true).create(cfg!(windows));
            // On Unix, a file opens through the descriptor that pins it, and a missing one is
            // created, or opened if another path of it created it meanwhile, but a FIFO that
            // appears meanwhile is neither waited for, nor opened as a file.
            #[cfg(unix)]
            let path: String = match &pinned {
                Some(pinned) => format!("/proc/self/fd/{}", pinned.as_raw_fd()),
                None => {
                    options.create(true).custom_flags(::libc::O_NONBLOCK);
                    path
                },
            };
            let file: ::std::fs::File = options.open(path)?;
            #[cfg(unix)]
            if pinned.is_none() && file.metadata()?.file_type().is_fifo() {
                return Err(io::Error::other("a FIFO replaced the missing endpoint"));
            }
            let identity: Option<FileIdentity> = file_identity(&file);
            Ok::<_, io::Error>((file, identity))
        }),
    )
    .await???;
    let endpoint: OutputEndpoint = OutputEndpoint {
        writer: Box::new(::tokio::fs::File::from_std(file)),
        pipe: false,
        reader: None,
        #[cfg(windows)]
        thread: None,
    };
    Ok((endpoint, identity))
}

///
/// # Description
///
/// Pins what a path names, through a descriptor that refers to it without opening it for reading
/// or writing (`O_PATH`), so that its opens reach it, whatever happens to its path meanwhile, and
/// tells whether it is a FIFO. The lookup may block: it runs on a thread of its own.
///
/// # Parameters
///
/// - `path`: Path of the endpoint.
/// - `deadline`: Time by which the endpoint must open.
///
/// # Returns
///
/// On success, returns the pinned descriptor, and whether it refers to a FIFO. On failure, returns
/// the error of the lookup, as for a path that names nothing, or a time-out.
///
#[cfg(unix)]
async fn pin(path: &str, deadline: Instant) -> io::Result<(File, bool)> {
    let path: PathBuf = PathBuf::from(path);
    let pin = move || {
        let pinned: File = OpenOptions::new()
            .read(true)
            .custom_flags(::libc::O_PATH)
            .open(path)?;
        let fifo: bool = pinned.metadata()?.file_type().is_fifo();
        Ok((pinned, fifo))
    };
    timeout_at(deadline, ::tokio::task::spawn_blocking(pin)).await??
}

///
/// # Description
///
/// Opens a pinned FIFO for reading, without waiting for a writer, as its client may have closed its
/// write end before nanvixd opened the FIFO, and never open it again: `ctr run` does so with an
/// empty standard input. The relay waits for a writer instead (see [`wait_for_writer()`]).
///
/// # Parameters
///
/// - `pinned`: FIFO, as [`pin()`] pins it.
///
/// # Returns
///
/// On success, returns the FIFO, open for reading without blocking. On failure, returns the error
/// of the open, as once nanvixd may not read the FIFO.
///
#[cfg(unix)]
fn open_fifo_reader(pinned: &File) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(::libc::O_NONBLOCK)
        .open(format!("/proc/self/fd/{}", pinned.as_raw_fd()))
}

///
/// # Description
///
/// Waits until a writer opens a FIFO that nanvixd opened for reading without waiting for one, or
/// until a deadline. A FIFO reads as at its end while it has no writer, so the relay may not take
/// that for the end of the input before a writer opened the FIFO: a client may open its write end
/// once nanvixd opened the FIFO, or may have closed it before, which nanvixd cannot tell apart.
///
/// The wait checks the FIFO every [`OPEN_RETRY_INTERVAL`]: a poll tells whether it holds data, or
/// whether a writer opened and closed it meanwhile (`POLLHUP`, which a reader that opened a FIFO
/// without a writer gets only once one came), and a read tells whether a writer holds it open, as
/// the read then fails as it would block, unless it reads what the writer wrote.
///
/// # Parameters
///
/// - `fifo`: FIFO, open for reading without blocking.
/// - `deadline`: Time until which a writer may open the FIFO.
/// - `buffer`: Buffer into which the wait reads the FIFO.
///
/// # Returns
///
/// Once a writer opened the FIFO, returns the number of bytes that the wait read into `buffer`,
/// which may be zero, or `None` if no writer opened the FIFO by the deadline. On failure, returns
/// the error of the read.
///
#[cfg(unix)]
async fn wait_for_writer(
    mut fifo: &File,
    deadline: Instant,
    buffer: &mut [u8],
) -> io::Result<Option<usize>> {
    loop {
        let mut polled: ::libc::pollfd = ::libc::pollfd {
            fd: fifo.as_raw_fd(),
            events: ::libc::POLLIN,
            revents: 0,
        };
        // SAFETY: `polled` names an open descriptor, and the poll returns at once.
        if unsafe { ::libc::poll(&mut polled, 1, 0) } > 0 {
            return Ok(Some(0));
        }
        match io::Read::read(&mut fifo, buffer) {
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(Some(0)),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {},
            Ok(0) if Instant::now() < deadline => {
                sleep_until(deadline.min(Instant::now() + OPEN_RETRY_INTERVAL)).await;
            },
            Ok(0) => return Ok(None),
            read => return read.map(Some),
        }
    }
}

///
/// # Description
///
/// Waits for a writer of a FIFO of the standard input, as [`wait_for_writer()`] does, and then
/// returns a reader of the FIFO, which starts with what the wait read, if anything.
///
/// # Parameters
///
/// - `fifo`: FIFO, open for reading without blocking.
/// - `deadline`: Time until which a writer may open the FIFO.
///
/// # Returns
///
/// On success, returns the reader, or `None` if no writer opened the FIFO by the deadline. On
/// failure, returns the error of a read of the FIFO, or of its registration with tokio.
///
#[cfg(unix)]
async fn fifo_input(fifo: File, deadline: Instant) -> io::Result<Option<InputReader>> {
    let mut read: Vec<u8> = vec![0u8; INPUT_BUFFER_SIZE];
    let Some(length) = wait_for_writer(&fifo, deadline, &mut read).await? else {
        return Ok(None);
    };
    read.truncate(length);
    let fifo: pipe::Receiver = pipe::Receiver::from_file(fifo)?;
    Ok(Some(Box::new(::std::io::Cursor::new(read).chain(fifo))))
}

///
/// # Description
///
/// Opens a pinned FIFO for writing, once its reader opens it, and a read end of it, which nanvixd
/// holds so that the writes to the FIFO do not fail once its reader goes away. nanvixd must thus be
/// allowed to read the FIFO, which it checks first, rather than once a reader opened the FIFO.
///
/// A writer that does not block fails until a reader opens the FIFO, so the open runs again until
/// the deadline, or until the caller stops waiting, on a thread of its own: no open ever waits for
/// an end that nanvixd may not open. The thread gives up by itself, before it would open the FIFO
/// past the deadline, and the caller waits for it, so that no writer outlives its request, to give
/// a reader that opens the FIFO later an end of file.
///
/// # Parameters
///
/// - `pinned`: FIFO, as [`pin()`] pins it.
/// - `deadline`: Time by which a reader must open the FIFO.
///
/// # Returns
///
/// On success, returns the write end of the FIFO, its read end, and what identifies the FIFO. On
/// failure, returns the error of an open or of the check, or a time-out.
///
#[cfg(unix)]
async fn open_fifo_writer(
    pinned: File,
    deadline: Instant,
) -> io::Result<(File, File, Option<FileIdentity>)> {
    let fifo: String = format!("/proc/self/fd/{}", pinned.as_raw_fd());
    let give_up: ::std::time::Instant = deadline.into_std();
    let (waiter, _waiting) = oneshot::channel::<()>();
    let open = move || {
        let path: CString = CString::new(fifo.as_str())?;
        // SAFETY: `path` is a NUL-terminated path.
        if unsafe {
            ::libc::faccessat(::libc::AT_FDCWD, path.as_ptr(), ::libc::R_OK, ::libc::AT_EACCESS)
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
        let writer: File = loop {
            if ::std::time::Instant::now() >= give_up || waiter.is_closed() {
                let reason: &str = "nobody opened the FIFO for reading";
                return Err(io::Error::new(io::ErrorKind::TimedOut, reason));
            }
            match OpenOptions::new()
                .write(true)
                .custom_flags(::libc::O_NONBLOCK)
                .open(&fifo)
            {
                Err(error) if error.raw_os_error() == Some(::libc::ENXIO) => {
                    let left: Duration =
                        give_up.saturating_duration_since(::std::time::Instant::now());
                    ::std::thread::sleep(left.min(OPEN_RETRY_INTERVAL));
                },
                opened => break opened?,
            }
        };
        drop(pinned);
        // The read end opens through the write end, so that both are the same FIFO.
        let reader: File = OpenOptions::new()
            .read(true)
            .custom_flags(::libc::O_NONBLOCK)
            .open(format!("/proc/self/fd/{}", writer.as_raw_fd()))?;
        let identity: Option<FileIdentity> = file_identity(&writer);
        Ok((writer, reader, identity))
    };
    ::tokio::task::spawn_blocking(open).await?
}

///
/// # Description
///
/// Opens a named pipe as a client, waiting while its instances are busy.
///
/// # Parameters
///
/// - `deadline`: Time until which the named pipe is opened again while its instances are busy.
/// - `open`: Opens the named pipe.
///
/// # Returns
///
/// On success, returns the client end of the named pipe. On failure, returns the error of the
/// last open.
///
#[cfg(windows)]
async fn open_named_pipe<T>(deadline: Instant, open: impl Fn() -> io::Result<T>) -> io::Result<T> {
    loop {
        match open() {
            Err(error)
                if error.raw_os_error() == Some(ERROR_PIPE_BUSY) && Instant::now() < deadline =>
            {
                sleep(OPEN_RETRY_INTERVAL).await;
            },
            opened => return opened,
        }
    }
}

///
/// # Description
///
/// Opens a named pipe as a client for writing only, through a synchronous handle, waiting while its
/// instances are busy, and starts the thread of its [`PipeWriter`].
///
/// # Parameters
///
/// - `path`: Path of the named pipe.
/// - `deadline`: Time until which the named pipe is opened again while its instances are busy.
///
/// # Returns
///
/// On success, returns the endpoint of the named pipe. On failure, returns the error of the last
/// open, or of the start of its thread.
///
#[cfg(windows)]
async fn open_pipe_writer(path: &str, deadline: Instant) -> io::Result<OutputEndpoint> {
    use ::std::os::windows::fs::OpenOptionsExt;
    // As with tokio's clients, the server may identify the client, but not impersonate it.
    let pipe = || {
        ::std::fs::OpenOptions::new()
            .write(true)
            .security_qos_flags(::windows_sys::Win32::Storage::FileSystem::SECURITY_IDENTIFICATION)
            .open(path)
    };
    let mut pipe: ::std::fs::File = open_named_pipe(deadline, pipe).await?;
    let (writes, requests) = ::std::sync::mpsc::channel::<PipeWrite>();
    let thread: ::std::thread::JoinHandle<()> = ::std::thread::Builder::new()
        .name("pipe-write".to_string())
        .spawn(move || {
            for (data, written) in requests {
                let _ = written.send(::std::io::Write::write_all(&mut pipe, &data));
            }
        })?;
    let writer: PipeWriter = PipeWriter {
        writes,
        written: None,
    };
    Ok(OutputEndpoint {
        writer: Box::new(writer),
        pipe: true,
        reader: None,
        thread: Some(thread),
    })
}

/// What identifies an open file: its device and inode numbers.
#[cfg(unix)]
type FileIdentity = (u64, u64);

/// What identifies an open file: the serial number of its volume, and its identifier on that
/// volume.
#[cfg(windows)]
type FileIdentity = (u64, u128);

/// Returns what identifies an open file, as its handle tells, whatever happens to its path.
#[cfg(unix)]
fn file_identity(file: &::std::fs::File) -> Option<FileIdentity> {
    use ::std::os::unix::fs::MetadataExt;
    let metadata: ::std::fs::Metadata = file.metadata().ok()?;
    Some((metadata.dev(), metadata.ino()))
}

/// Returns what identifies an open file, as its handle tells, whatever happens to its path: its
/// 128-bit identifier, as its 64-bit index may not be unique, as on ReFS, or else its index, on a
/// file system that does not report the former.
#[cfg(windows)]
fn file_identity(file: &::std::fs::File) -> Option<FileIdentity> {
    use ::std::os::windows::io::AsRawHandle;
    use ::windows_sys::Win32::Storage::FileSystem::{
        FileIdInfo,
        GetFileInformationByHandle,
        GetFileInformationByHandleEx,
        BY_HANDLE_FILE_INFORMATION,
        FILE_ID_INFO,
    };
    let mut id: FILE_ID_INFO = FILE_ID_INFO::default();
    let size: u32 = u32::try_from(::std::mem::size_of::<FILE_ID_INFO>()).ok()?;
    // SAFETY: `file` is open, and `id` is writable for `size` bytes for the duration of the call.
    let found: bool = unsafe {
        GetFileInformationByHandleEx(file.as_raw_handle(), FileIdInfo, (&raw mut id).cast(), size)
    } != 0;
    if found {
        return Some((id.VolumeSerialNumber, u128::from_le_bytes(id.FileId.Identifier)));
    }
    let mut info: BY_HANDLE_FILE_INFORMATION = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: `file` is open, and `info` is writable for the duration of the call.
    let found: bool = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } != 0;
    let index: u128 = (u128::from(info.nFileIndexHigh) << 32) | u128::from(info.nFileIndexLow);
    found.then_some((u64::from(info.dwVolumeSerialNumber), index))
}

///
/// # Description
///
/// Relays the standard input endpoint to the guest, until it reaches its end, or fails, and then
/// drops `input_tx`, which delivers EOF to the standard input of the guest: at once, without an
/// endpoint, and at the deadline of a FIFO that no writer opened by then.
///
/// # Parameters
///
/// - `endpoint`: Endpoint of the standard input, if any.
/// - `input_tx`: Channel from which the guest reads its standard input.
///
async fn relay_input(endpoint: Option<InputEndpoint>, input_tx: mpsc::Sender<Vec<u8>>) {
    let reader: Option<InputReader> = match endpoint {
        None => return,
        Some(InputEndpoint::Reader(reader)) => Some(reader),
        #[cfg(unix)]
        Some(InputEndpoint::Fifo(fifo, deadline)) => match fifo_input(fifo, deadline).await {
            Ok(None) => {
                debug!("relay_input(): no writer opened the stdin endpoint in time");
                None
            },
            Ok(reader) => reader,
            Err(error) => {
                warn!("relay_input(): failed to read stdin endpoint (error={error})");
                None
            },
        },
    };
    if let Some(mut reader) = reader {
        let mut buffer: Vec<u8> = vec![0u8; INPUT_BUFFER_SIZE];
        loop {
            match reader.read(&mut buffer).await {
                Ok(0) => break,
                Ok(n) => {
                    if input_tx.send(buffer[..n].to_vec()).await.is_err() {
                        break;
                    }
                },
                Err(error) => {
                    warn!("relay_input(): failed to read stdin endpoint (error={error})");
                    break;
                },
            }
        }
    }
    debug!("relay_input(): closing standard input of the guest");
}

///
/// # Description
///
/// Relays an output stream of the guest to its endpoint, until the stream ends, or until the relay
/// is asked to stop, and then closes the endpoint. The output of a stream without an endpoint is
/// discarded, and so is the rest of the output of a stream whose endpoint fails, so that the guest
/// does not notice it.
///
/// # Parameters
///
/// - `stream`: Name of the stream.
/// - `output_rx`: Channel through which the guest writes the stream.
/// - `endpoint`: Endpoint of the stream, if any.
/// - `stop`: Asks the relay to stop, once it holds `true` or once it closes.
///
async fn relay_output(
    stream: &str,
    mut output_rx: mpsc::Receiver<Vec<u8>>,
    mut endpoint: Option<OutputEndpoint>,
    mut stop: watch::Receiver<bool>,
) {
    let stopped: bool = loop {
        let data: Vec<u8> = ::tokio::select! {
            biased;
            _ = stop.wait_for(|stop| *stop) => break true,
            data = output_rx.recv() => match data {
                Some(data) => data,
                None => break false,
            },
        };
        let Some(OutputEndpoint { writer, pipe, .. }) = endpoint.as_mut() else {
            continue;
        };
        let write = async {
            writer.write_all(&data).await?;
            writer.flush().await
        };
        let written: io::Result<()> = if *pipe {
            ::tokio::select! {
                biased;
                _ = stop.wait_for(|stop| *stop) => break true,
                written = write => written,
            }
        } else {
            write.await
        };
        if let Err(error) = written {
            warn!(
                "relay_output(): failed to write {stream} endpoint, discarding the rest of the \
                 stream (error={error})"
            );
            OutputEndpoint::close(endpoint.take(), false).await;
        }
    };
    // Unless the relay is stopped, a reader takes what remains before the endpoint closes.
    if let Some(endpoint) = endpoint.as_mut().filter(|_| !stopped) {
        ::tokio::select! {
            biased;
            _ = stop.wait_for(|stop| *stop) => {},
            () = endpoint.drain() => {},
        }
    }
    debug!("relay_output(): closing {stream} endpoint");
    OutputEndpoint::close(endpoint, stopped).await;
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(test)]
mod tests;
