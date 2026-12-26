// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Workloads of the HTTP executor whose NEW request names host endpoints for their standard
//! streams, instead of using the gateway: FIFOs on Unix, and named pipes on Windows.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    config::RunnerConfig,
    executor::WorkloadSpec,
    uservm::{
        UserVm,
        UserVmArgs,
    },
};
use ::anyhow::Result;
use ::log::{
    debug,
    error,
    warn,
};
use ::std::io::ErrorKind;
#[cfg(windows)]
use ::tokio::net::windows::named_pipe::{
    NamedPipeServer,
    ServerOptions,
};
use ::tokio::{
    io::{
        AsyncRead,
        AsyncReadExt,
        AsyncWrite,
        AsyncWriteExt,
    },
    time::{
        Duration,
        timeout,
    },
};
#[cfg(unix)]
use ::tokio::{
    net::unix::pipe,
    time::{
        Instant,
        sleep,
    },
};

//==================================================================================================
// Constants
//==================================================================================================

/// Suffixes of the names of the endpoints of the standard input, output, and error.
const STREAMS: [&str; 3] = ["in", "out", "err"];

/// Interval at which the writing end of the FIFO of the standard input is opened again, until the
/// Nanvix Daemon opens its reading end.
#[cfg(unix)]
const FIFO_RETRY_INTERVAL: Duration = Duration::from_millis(10);

//==================================================================================================
// Structures
//==================================================================================================

/// Writing end of the endpoint of the standard input of a workload.
type InputEnd = Box<dyn AsyncWrite + Send + Unpin>;

/// Reading end of the endpoint of an output stream of a workload.
type OutputEnd = Box<dyn AsyncRead + Send + Unpin>;

///
/// # Description
///
/// Host endpoints of the standard streams of a workload, as the harness creates them before the
/// workload starts. The harness removes the FIFOs that it created once it is done with them.
///
struct Endpoints {
    /// Paths of the endpoints of the standard input, output, and error.
    paths: [String; 3],
    /// Number of FIFOs that the harness created, the first ones of `paths`.
    #[cfg(unix)]
    created: usize,
    /// Reading ends of the FIFOs of the standard output and error, opened without waiting for their
    /// writers, until the harness takes them.
    #[cfg(unix)]
    outputs: Option<[pipe::Receiver; 2]>,
    /// Servers of the named pipes of the standard input, output, and error, until the harness
    /// takes them.
    #[cfg(windows)]
    servers: Option<[NamedPipeServer; 3]>,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl Endpoints {
    ///
    /// # Description
    ///
    /// Creates the endpoints of the standard streams of a workload: FIFOs in the temporary
    /// directory of the runner, whose reading ends for the output streams it opens at once.
    ///
    /// # Parameters
    ///
    /// - `runner_config`: Configuration of the runner.
    /// - `name`: Name of the workload, unique to the run of the runner.
    ///
    /// # Return Value
    ///
    /// Returns the endpoints; returns an error if one cannot be created.
    ///
    #[cfg(unix)]
    fn create(runner_config: &RunnerConfig, name: &str) -> Result<Self> {
        let directory: &::std::path::Path = ::std::path::Path::new(&runner_config.tmp_directory);
        let mut endpoints: Self = Self {
            paths: STREAMS.map(|stream| {
                let file: String = format!("nanvix-test-{}-{name}-{stream}", ::std::process::id());
                directory.join(file).to_string_lossy().into_owned()
            }),
            created: 0,
            outputs: None,
        };
        for path in &endpoints.paths {
            let c_path: ::std::ffi::CString = ::std::ffi::CString::new(path.as_str())?;
            // SAFETY: `c_path` is a valid NUL-terminated path.
            if unsafe { ::libc::mkfifo(c_path.as_ptr(), 0o600) } != 0 {
                let reason: String = format!(
                    "failed to create FIFO (path={path}, error={})",
                    ::std::io::Error::last_os_error()
                );
                error!("create(): {reason}");
                return Err(::anyhow::anyhow!(reason));
            }
            endpoints.created += 1;
        }
        endpoints.outputs = Some([
            pipe::OpenOptions::new().open_receiver(&endpoints.paths[1])?,
            pipe::OpenOptions::new().open_receiver(&endpoints.paths[2])?,
        ]);
        Ok(endpoints)
    }

    ///
    /// # Description
    ///
    /// Creates the endpoints of the standard streams of a workload: named pipes, whose servers the
    /// harness holds. Each lets data flow one way only, from the server for the standard input, and
    /// to it for the output streams, so that nanvixd must open each in the direction it documents.
    ///
    /// # Parameters
    ///
    /// - `_runner_config`: Configuration of the runner.
    /// - `name`: Name of the workload, unique to the run of the runner.
    ///
    /// # Return Value
    ///
    /// Returns the endpoints; returns an error if one cannot be created.
    ///
    #[cfg(windows)]
    fn create(_runner_config: &RunnerConfig, name: &str) -> Result<Self> {
        let paths: [String; 3] = STREAMS.map(|stream| {
            format!(r"\\.\pipe\nanvix-test-{}-{name}-{stream}", ::std::process::id())
        });
        let mut servers: Vec<NamedPipeServer> = Vec::new();
        for (index, path) in paths.iter().enumerate() {
            let input: bool = index == 0;
            servers.push(
                ServerOptions::new()
                    .first_pipe_instance(true)
                    .access_inbound(!input)
                    .access_outbound(input)
                    .create(path)?,
            );
        }
        let servers: [NamedPipeServer; 3] = servers
            .try_into()
            .map_err(|_| ::anyhow::anyhow!("failed to create named pipes"))?;
        Ok(Self {
            paths,
            servers: Some(servers),
        })
    }

    ///
    /// # Description
    ///
    /// Waits for the Nanvix Daemon to open the endpoints, as it does while it serves the NEW
    /// request that names them, and takes the ends of the endpoints that the harness holds.
    ///
    /// # Parameters
    ///
    /// - `time_limit`: Maximum time to wait for the Nanvix Daemon.
    ///
    /// # Return Value
    ///
    /// Returns the ends of the endpoints of the standard input, output, and error that the harness
    /// holds; returns an error if the Nanvix Daemon does not open them in time.
    ///
    #[cfg(unix)]
    async fn connect(&mut self, time_limit: Duration) -> Result<(InputEnd, OutputEnd, OutputEnd)> {
        let deadline: Instant = Instant::now() + time_limit;
        // Opening the writing end of a FIFO without blocking fails until its reader opens it.
        let input: pipe::Sender = loop {
            match pipe::OpenOptions::new().open_sender(&self.paths[0]) {
                Ok(input) => break input,
                Err(error)
                    if error.raw_os_error() == Some(::libc::ENXIO) && Instant::now() < deadline =>
                {
                    sleep(FIFO_RETRY_INTERVAL).await;
                },
                Err(error) => {
                    let reason: String = format!("failed to open stdin FIFO (error={error})");
                    error!("connect(): {reason}");
                    return Err(::anyhow::anyhow!(reason));
                },
            }
        };
        let [output, error] = self
            .outputs
            .take()
            .ok_or_else(|| ::anyhow::anyhow!("FIFOs already taken"))?;
        Ok((Box::new(input), Box::new(output), Box::new(error)))
    }

    ///
    /// # Description
    ///
    /// Waits for the Nanvix Daemon to open the endpoints, as it does while it serves the NEW
    /// request that names them, and takes the ends of the endpoints that the harness holds.
    ///
    /// # Parameters
    ///
    /// - `time_limit`: Maximum time to wait for the Nanvix Daemon.
    ///
    /// # Return Value
    ///
    /// Returns the ends of the endpoints of the standard input, output, and error that the harness
    /// holds; returns an error if the Nanvix Daemon does not open them in time.
    ///
    #[cfg(windows)]
    async fn connect(&mut self, time_limit: Duration) -> Result<(InputEnd, OutputEnd, OutputEnd)> {
        let [input, output, error] = self
            .servers
            .take()
            .ok_or_else(|| ::anyhow::anyhow!("named pipes already taken"))?;
        timeout(time_limit, async {
            ::tokio::try_join!(input.connect(), output.connect(), error.connect())
        })
        .await??;
        Ok((Box::new(input), Box::new(output), Box::new(error)))
    }
}

#[cfg(unix)]
impl Drop for Endpoints {
    fn drop(&mut self) {
        for path in &self.paths[..self.created] {
            if let Err(error) = ::std::fs::remove_file(path) {
                error!("drop(): failed to remove FIFO (path={path}, error={error})");
            }
        }
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Runs a workload whose NEW request names host endpoints for its standard streams, feeds it its
/// input, and checks that its standard output is exactly the expected output (empty without one),
/// and its standard error the expected error, as the endpoints carry nothing but these streams,
/// and that it exits with the expected code.
///
/// # Parameters
///
/// - `runner_config`: Configuration of the runner.
/// - `uservm_args`: Arguments of the NEW request.
/// - `workload`: Workload under test.
/// - `expected_error`: Text that the standard error of the workload must be.
/// - `name`: Name of the workload, unique to the run of the runner.
/// - `time_limit`: Maximum time to wait for the endpoints to open, and for the workload to end its
///   output.
///
/// # Return Value
///
/// Returns the standard output of the workload; returns an error if a step or a check fails.
///
pub(super) async fn run_with_endpoints(
    runner_config: &RunnerConfig,
    uservm_args: UserVmArgs,
    workload: &WorkloadSpec<'_>,
    expected_error: &str,
    name: &str,
    time_limit: Duration,
) -> Result<Vec<u8>> {
    let mut endpoints: Endpoints = Endpoints::create(runner_config, name)?;
    debug!("run_with_endpoints(): endpoints={:?}", endpoints.paths);
    let uservm_args: UserVmArgs =
        uservm_args.with_stdio(endpoints.paths.each_ref().map(String::as_str));
    let (mut user_vm, (input, mut output, mut error)) = ::tokio::try_join!(
        UserVm::spawn(runner_config, &uservm_args),
        endpoints.connect(time_limit)
    )?;

    // The harness feeds the standard input while it reads the output streams, so that neither
    // waits on the other. Closing the standard input delivers EOF to the workload.
    let input_bytes: &[u8] = workload.input().unwrap_or("").as_bytes();
    let mut stdout: Vec<u8> = Vec::new();
    let mut stderr: Vec<u8> = Vec::new();
    timeout(time_limit, async {
        ::tokio::try_join!(
            feed_input(input, input_bytes),
            output.read_to_end(&mut stdout),
            error.read_to_end(&mut stderr)
        )
    })
    .await??;
    let exit_code: i32 = user_vm.wait().await?;

    let stdout_text: String = String::from_utf8_lossy(&stdout).into_owned();
    let stderr_text: String = String::from_utf8_lossy(&stderr).into_owned();
    let expected_output: &str = workload.expected_output().unwrap_or("");
    let streams_match: bool =
        stdout == expected_output.as_bytes() && stderr == expected_error.as_bytes();
    if !streams_match || exit_code != workload.expected_exit_code() {
        let reason: String = format!(
            "unexpected standard streams or exit code (stdout={stdout_text:?}, \
             stderr={stderr_text:?}, exit_code={exit_code}, expected_output={expected_output:?}, \
             expected_error={expected_error:?}, expected_exit_code={})",
            workload.expected_exit_code()
        );
        error!("run_with_endpoints(): {reason}");
        return Err(::anyhow::anyhow!(reason));
    }
    Ok(stdout)
}

///
/// # Description
///
/// Writes the input of a workload to its standard input endpoint, and then closes the endpoint,
/// which delivers EOF to the workload. A workload may exit before it reads all of its input, which
/// closes the other end: as with the gateway, the input that it did not read is then dropped.
///
/// # Parameters
///
/// - `input`: Standard input endpoint.
/// - `bytes`: Input of the workload.
///
/// # Return Value
///
/// Returns empty; returns the error of the write if it fails otherwise.
///
async fn feed_input(mut input: impl AsyncWrite + Unpin, bytes: &[u8]) -> ::std::io::Result<()> {
    if let Err(error) = input.write_all(bytes).await {
        if !matches!(error.kind(), ErrorKind::BrokenPipe | ErrorKind::ConnectionReset) {
            error!("feed_input(): failed to write standard input (error={error})");
            return Err(error);
        }
        warn!("feed_input(): workload closed its standard input early (error={error})");
    }
    Ok(())
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(test)]
mod tests;
