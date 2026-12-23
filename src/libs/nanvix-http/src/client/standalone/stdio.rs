// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Host endpoints of the standard streams of a guest.
//!
//! A NEW request may name host endpoints for the standard streams of its guest, instead of getting
//! a gateway endpoint. nanvixd opens them before it starts the VM, and relays each write of the
//! guest to its endpoint as it is, without buffering. A stream that the request does not name
//! behaves as `/dev/null`. Once the guest exits, the relay writes the output that is still queued,
//! and then closes the endpoints, so that their readers get EOF after the last byte. The guest does
//! not notice an output endpoint that fails: the relay logs it once, and discards the rest of the
//! stream.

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
use ::std::{
    future::Future,
    io,
    time::Duration,
};
use ::tokio::{
    io::{
        AsyncRead,
        AsyncReadExt,
        AsyncWrite,
        AsyncWriteExt,
    },
    sync::{
        mpsc,
        watch,
    },
    time::{
        timeout_at,
        Instant,
    },
};
use ::uservm::standalone::StandaloneVmIo;

//==================================================================================================
// Constants
//==================================================================================================

/// Time within which the host endpoints that a NEW request names must open.
pub(super) const ENDPOINT_OPEN_TIMEOUT: Duration = Duration::from_secs(10);

/// Size of the buffer into which the relay reads the standard input endpoint.
const INPUT_BUFFER_SIZE: usize = 4096;

//==================================================================================================
// Structures
//==================================================================================================

/// Host endpoint from which the guest reads its standard input.
type InputEndpoint = Box<dyn AsyncRead + Send + Unpin>;

/// Host endpoint to which the guest writes one of its output streams.
type OutputEndpoint = Box<dyn AsyncWrite + Send + Unpin>;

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
    /// any order. Standard output and error that name the same path share one endpoint, which then
    /// gets both streams in the order in which the guest writes them.
    ///
    /// # Parameters
    ///
    /// - `paths`: Paths of the endpoints.
    /// - `open_timeout`: Time within which the endpoints must open.
    ///
    /// # Returns
    ///
    /// On success, returns the open endpoints. On failure, returns an error if an endpoint cannot
    /// be opened in time.
    ///
    pub(super) async fn open(paths: StdioPaths<'_>, open_timeout: Duration) -> Result<Self> {
        let deadline: Instant = Instant::now() + open_timeout;
        let shared: bool = paths.stdout.is_some() && paths.stdout == paths.stderr;
        let stderr: Option<&str> = paths.stderr.filter(|_| !shared);
        let (stdin, stdout, stderr) = ::tokio::try_join!(
            open_endpoint("stdin", paths.stdin, |path| open_input(path, deadline)),
            open_endpoint("stdout", paths.stdout, |path| open_output(path, deadline)),
            open_endpoint("stderr", stderr, |path| open_output(path, deadline)),
        )?;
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
    /// did not write yet, but it completes a write that it started, which a file would otherwise
    /// complete in the background.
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
/// Opens the endpoint from which the guest reads its standard input: a file, read from its start.
///
/// # Parameters
///
/// - `path`: Path of the endpoint.
/// - `deadline`: Time by which the endpoint must open.
///
/// # Returns
///
/// On success, returns the endpoint. On failure, returns the error of the open.
///
async fn open_input(path: &str, deadline: Instant) -> io::Result<InputEndpoint> {
    let file: ::tokio::fs::File = timeout_at(deadline, ::tokio::fs::File::open(path)).await??;
    Ok(Box::new(file))
}

///
/// # Description
///
/// Opens an endpoint to which the guest writes an output stream: a file, appended to, and created
/// if missing.
///
/// # Parameters
///
/// - `path`: Path of the endpoint.
/// - `deadline`: Time by which the endpoint must open.
///
/// # Returns
///
/// On success, returns the endpoint. On failure, returns the error of the open.
///
async fn open_output(path: &str, deadline: Instant) -> io::Result<OutputEndpoint> {
    let mut options: ::tokio::fs::OpenOptions = ::tokio::fs::OpenOptions::new();
    options.append(true).create(true);
    let file: ::tokio::fs::File = timeout_at(deadline, options.open(path)).await??;
    Ok(Box::new(file))
}

///
/// # Description
///
/// Relays the standard input endpoint to the guest, until it reaches its end, or fails, and then
/// drops `input_tx`, which delivers EOF to the standard input of the guest: at once, without an
/// endpoint.
///
/// # Parameters
///
/// - `endpoint`: Endpoint of the standard input, if any.
/// - `input_tx`: Channel from which the guest reads its standard input.
///
async fn relay_input(endpoint: Option<InputEndpoint>, input_tx: mpsc::Sender<Vec<u8>>) {
    let Some(mut reader) = endpoint else {
        return;
    };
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
    loop {
        let data: Vec<u8> = ::tokio::select! {
            biased;
            _ = stop.wait_for(|stop| *stop) => break,
            data = output_rx.recv() => match data {
                Some(data) => data,
                None => break,
            },
        };
        let Some(writer) = endpoint.as_mut() else {
            continue;
        };
        let written: io::Result<()> = async {
            writer.write_all(&data).await?;
            writer.flush().await
        }
        .await;
        if let Err(error) = written {
            warn!(
                "relay_output(): failed to write {stream} endpoint, discarding the rest of the \
                 stream (error={error})"
            );
            endpoint = None;
        }
    }
    debug!("relay_output(): closing {stream} endpoint");
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(test)]
mod tests;
