// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::config::RunnerConfig;
use ::anyhow::Result;
use ::log::{
    debug,
    error,
    trace,
};
use ::nanvix::{
    http::message::{
        ErrorResponse,
        HTTP_HEADER_MESSAGE_TYPE,
        Kill,
        KillResponse,
        MessageType,
        New,
        NewResponse,
        Wait,
        WaitResponse,
    },
    syscomm::{
        ReadExact,
        SocketStream,
        SocketType,
        WriteAll,
    },
};
use ::user_vm_api::UserVmIdentifier;
// The socket-based gateway transport is only used on Unix; on Windows the standalone gateway is
// exposed as a named pipe (see `GatewayStream::connect`).
#[cfg(unix)]
use ::nanvix::syscomm::UnboundSocket;
use ::reqwest::{
    Client,
    StatusCode,
    header::{
        CONNECTION,
        CONTENT_TYPE,
        HeaderMap,
        HeaderValue,
    },
};
use ::tokio::{
    task::{
        JoinHandle,
        block_in_place,
    },
    time::{
        Duration,
        Instant,
        sleep,
        timeout,
    },
};

//==================================================================================================
// Constants
//==================================================================================================

/// Maximum time that dropping a handle waits for the KILL request that terminates its User VM.
///
/// The Nanvix Daemon replies at once, unless it hangs, as when the test that runs the User VM ran
/// out of time. The handle then gives up rather than hang the runner, and the User VM goes down
/// with the Nanvix Daemon, which the test stops next.
const DROP_KILL_TIMEOUT: Duration = Duration::from_secs(10);

//==================================================================================================
// User VM Handle
//==================================================================================================

///
/// # Description
///
/// Request whose reply carries the exit code of a User VM.
///
#[derive(Clone, Copy)]
enum ExitCodeRequest {
    /// WAIT request, which waits for the User VM to exit.
    Wait,
    /// KILL request, naming a signal, if any, which terminates the User VM for `SIGKILL` or no
    /// signal, and which the Nanvix Daemon delivers to the workload otherwise.
    Kill(Option<u32>),
}

///
/// # Description
///
/// Handle to a User VM started through the Nanvix Daemon REST API.
///
pub struct UserVm {
    /// Fully qualified Nanvix Daemon endpoint used when talking to the control plane.
    request_url: String,
    /// Identifier assigned to this User VM by the Nanvix Daemon.
    user_vm_id: UserVmIdentifier,
    /// Address of the gateway endpoint of the User VM, as reported by the Nanvix Daemon.
    #[cfg_attr(not(unix), allow(dead_code))]
    gateway_sockaddr: String,
    /// Socket stream wired to the User VM gateway for I/O, unless the User VM has host endpoints
    /// for its standard streams instead.
    gateway_stream: Option<GatewayStream>,
    /// Milliseconds to wait after shutting down a User VM.
    cleanup_uservm_sleep_duration_ms: u64,
    /// Indicates whether the User VM has been explicitly terminated.
    terminated: bool,
}

impl UserVm {
    ///
    /// # Description
    ///
    /// Spawns a User VM by issuing a REST request to the Nanvix Daemon and wiring up the gateway
    /// socket returned by the service.
    ///
    /// # Parameters
    ///
    /// - `config`: Runtime configuration that provides the Nanvix Daemon endpoint and cleanup
    ///   timings.
    /// - `uservm_args`: Headers, workload metadata, and flags that describe the User VM to launch.
    ///
    /// # Return Value
    ///
    /// Returns a handle bound to the newly created User VM when the REST call and gateway
    /// connection succeed; returns an error when the request or socket setup fails.
    ///
    pub async fn spawn(config: &RunnerConfig, uservm_args: &UserVmArgs) -> Result<Self> {
        let http_endpoint: String = config.http_endpoint();
        let request_url: String = format!("http://{http_endpoint}");
        let client: Client = Self::build_control_plane_client()?;
        trace!("spawn(): http_endpoint={}", http_endpoint);

        let payload: New = New {
            tenant_id: uservm_args.tenant_id.clone(),
            app_name: uservm_args.app_name.clone(),
            program: uservm_args.program_path.clone(),
            program_args: uservm_args.combined_program_args(),
            stdin: uservm_args.stdio[0].clone(),
            stdout: uservm_args.stdio[1].clone(),
            stderr: uservm_args.stdio[2].clone(),
            terminal: uservm_args.terminal,
        };

        let mut request_headers: HeaderMap = uservm_args.headers();
        request_headers.insert(CONNECTION, HeaderValue::from_static("close"));

        let http_response: ::reqwest::Response = match client
            .post(request_url.as_str())
            .headers(request_headers)
            .json(&payload)
            .send()
            .await
        {
            Err(error) => {
                let reason: String = format!(
                    "failed to send user VM spawn request (url={}, error={error})",
                    request_url
                );
                error!("spawn(): {reason}");
                return Err(::anyhow::anyhow!(reason));
            },
            Ok(resp) => resp,
        };

        let status: StatusCode = http_response.status();
        let response: NewResponse = if status.is_success() {
            match http_response.json::<NewResponse>().await {
                Err(error) => {
                    let reason: String = format!(
                        "failed to decode user VM spawn response (url={}, error={error})",
                        request_url
                    );
                    error!("spawn(): {reason}");
                    return Err(::anyhow::anyhow!(reason));
                },
                Ok(parsed) => parsed,
            }
        } else {
            let details: String = Self::format_error_details(http_response, status).await;
            let reason: String =
                format!("nanvixd rejected user VM spawn (url={}, details={details})", request_url);
            error!("spawn(): {reason}");
            return Err(::anyhow::anyhow!(reason));
        };

        debug!("spawn(): uservm id={}, gateway={}", response.user_vm_id, response.gateway_sockaddr);

        // Host endpoints replace the gateway endpoint.
        let gateway_stream: Option<GatewayStream> = if response.gateway_sockaddr.is_empty() {
            None
        } else {
            let gateway_socktype: SocketType = SocketType::Unix;
            let address: &str = response.gateway_sockaddr.as_str();
            let stream: GatewayStream =
                Self::connect_to_gateway(config, address, gateway_socktype).await?;
            debug!("spawn(): connected to uservm gateway stream");
            Some(stream)
        };

        Ok(Self {
            request_url,
            user_vm_id: response.user_vm_id,
            gateway_sockaddr: response.gateway_sockaddr,
            gateway_stream,
            cleanup_uservm_sleep_duration_ms: config.cleanup_uservm_sleep_duration_ms,
            terminated: false,
        })
    }

    ///
    /// # Description
    ///
    /// Attempts to connect to the gateway socket created by nanvixd using a bounded retry loop
    /// with exponential backoff. This prevents the harness from hanging indefinitely when the
    /// gateway never becomes reachable.
    ///
    /// # Parameters
    ///
    /// - `address`: Socket address returned by nanvixd for the uservm gateway.
    /// - `socket_type`: Indicates whether the gateway is exposed via UNIX or TCP sockets.
    ///
    /// # Return Value
    ///
    /// Returns a connected `GatewayStream` when the gateway becomes reachable before the timeout;
    /// returns an error when the retry budget is exhausted.
    ///
    async fn connect_to_gateway(
        config: &RunnerConfig,
        address: &str,
        socket_type: SocketType,
    ) -> Result<GatewayStream> {
        let deadline: Duration = Duration::from_millis(config.gateway_connect_timeout_ms);
        let start: Instant = Instant::now();
        let mut attempts: usize = 0;
        let mut backoff_ms: u64 = config.gateway_connect_initial_backoff_ms;
        let max_attempts: usize = config.gateway_connect_max_attempts;
        let max_backoff_ms: u64 = config.gateway_connect_max_backoff_ms;

        loop {
            attempts = attempts.saturating_add(1);
            match GatewayStream::connect(socket_type, address).await {
                Ok(stream) => return Ok(stream),
                Err(error) => {
                    if error.kind() == ::std::io::ErrorKind::Unsupported {
                        let reason: String = format!(
                            "unsupported gateway transport for address {address} (error={error})"
                        );
                        error!("connect_to_gateway(): {reason}");
                        return Err(::anyhow::anyhow!(reason));
                    }
                    let elapsed: Duration = start.elapsed();
                    debug!(
                        "connect_to_gateway(): attempt {} failed (addr={}, elapsed_ms={}, \
                         error={error}), retrying after {} ms",
                        attempts,
                        address,
                        elapsed.as_millis(),
                        backoff_ms
                    );

                    if attempts >= max_attempts || elapsed >= deadline {
                        let reason: String = format!(
                            "failed to connect to gateway socket (addr={}, attempts={}, \
                             elapsed_ms={}, last_error={error})",
                            address,
                            attempts,
                            elapsed.as_millis()
                        );
                        error!("connect_to_gateway(): {reason}");
                        return Err(::anyhow::anyhow!(reason));
                    }

                    sleep(Duration::from_millis(backoff_ms)).await;
                    backoff_ms = (backoff_ms.saturating_mul(2)).min(max_backoff_ms);
                },
            }
        }
    }

    ///
    /// # Description
    ///
    /// Builds an HTTP client with connection pooling disabled so each control-plane request uses
    /// a fresh TCP session. This avoids reusing stale keep-alive sockets between the `New` and
    /// `Kill` requests issued by the test harness.
    ///
    /// # Return Value
    ///
    /// Returns a configured HTTP client on success; returns an error if the builder fails.
    ///
    fn build_control_plane_client() -> Result<Client> {
        Client::builder()
            .pool_idle_timeout(Duration::from_secs(0))
            .pool_max_idle_per_host(0)
            .build()
            .map_err(|error| {
                let reason: String =
                    format!("failed to build control-plane client without pooling (error={error})");
                error!("build_control_plane_client(): {reason}");
                ::anyhow::anyhow!(reason)
            })
    }

    ///
    /// # Description
    ///
    /// Provides mutable access to the gateway stream used for User VM I/O.
    ///
    /// # Return Value
    ///
    /// Returns a mutable reference to the socket stream connected to the User VM gateway; returns
    /// an error if the User VM has host endpoints for its standard streams instead.
    ///
    pub fn gateway_stream(&mut self) -> Result<&mut GatewayStream> {
        self.gateway_stream.as_mut().ok_or_else(|| {
            let reason: &str = "user VM has no gateway stream, as it has host endpoints";
            error!("gateway_stream(): {reason}");
            ::anyhow::anyhow!(reason)
        })
    }

    ///
    /// # Description
    ///
    /// Computes how long callers should wait after shutting down this User VM using the timing
    /// configuration supplied by the test runner.
    ///
    /// # Return Value
    ///
    /// Returns the duration callers should wait before launching another User VM.
    ///
    fn cleanup_delay(&self) -> Duration {
        Duration::from_millis(self.cleanup_uservm_sleep_duration_ms)
    }

    ///
    /// # Description
    ///
    /// Attempts to decode a structured error payload returned by nanvixd for better diagnostics.
    ///
    /// # Parameters
    ///
    /// - `response`: Raw HTTP response returned by nanvixd.
    /// - `status`: HTTP status code associated with the response.
    ///
    /// # Return Value
    ///
    /// Returns a string that either embeds the decoded error payload or contains a fallback
    /// message when decoding fails.
    ///
    async fn format_error_details(response: ::reqwest::Response, status: StatusCode) -> String {
        match response.json::<ErrorResponse>().await {
            Ok(payload) => {
                format!("status={}, code={}, message={}", status, payload.code, payload.message)
            },
            Err(error) => {
                format!("status={}, failed to decode error payload (error={error})", status)
            },
        }
    }

    ///
    /// # Description
    ///
    /// Sends a WAIT or KILL request for the User VM to the Nanvix Daemon, which replies with the
    /// exit code of the User VM once it exits, and waits for the cleanup delay to elapse. The Nanvix
    /// Daemon delivers the signal of a KILL request that names neither `SIGKILL` nor no signal to
    /// the workload instead, and replies once the workload acknowledges it, without an exit code.
    ///
    /// # Parameters
    ///
    /// - `request_url`: Endpoint used to reach the Nanvix Daemon.
    /// - `user_vm_id`: Identifier of the User VM.
    /// - `request`: Request to send: a WAIT request waits for the User VM to exit, and a KILL
    ///   request terminates it, or delivers its signal.
    /// - `cleanup_delay`: Time to wait after the User VM exits.
    ///
    /// # Return Value
    ///
    /// Returns the exit code reported by the User VM on success, or `None` for a KILL request whose
    /// signal the workload acknowledged; returns an error if the request or response handling
    /// fails.
    ///
    async fn request_exit_code(
        request_url: String,
        user_vm_id: UserVmIdentifier,
        request: ExitCodeRequest,
        cleanup_delay: Duration,
    ) -> Result<Option<i32>> {
        let message_type: MessageType = match request {
            ExitCodeRequest::Wait => MessageType::Wait,
            ExitCodeRequest::Kill(_) => MessageType::Kill,
        };
        trace!("request_exit_code(): user_vm_id={user_vm_id}, message_type={message_type}");

        let client: Client = Self::build_control_plane_client()?;

        let mut headers: HeaderMap = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        let message_type_value: HeaderValue =
            match HeaderValue::from_str(message_type.to_string().as_str()) {
                Ok(value) => value,
                Err(error) => {
                    let reason: String =
                        format!("failed to build header value for {message_type} ({error})");
                    error!("request_exit_code(): {reason}");
                    return Err(::anyhow::anyhow!(reason));
                },
            };
        headers.insert(HTTP_HEADER_MESSAGE_TYPE, message_type_value);
        headers.insert(CONNECTION, HeaderValue::from_static("close"));

        let builder: ::reqwest::RequestBuilder = client.post(request_url.as_str()).headers(headers);
        let builder: ::reqwest::RequestBuilder = match request {
            ExitCodeRequest::Wait => builder.json(&Wait { user_vm_id }),
            ExitCodeRequest::Kill(signal) => builder.json(&Kill { user_vm_id, signal }),
        };
        let http_response: ::reqwest::Response = match builder.send().await {
            Err(error) => {
                let reason: String = format!(
                    "failed to send user VM {message_type} request (url={}, error={error})",
                    request_url
                );
                error!("request_exit_code(): {reason}");
                return Err(::anyhow::anyhow!(reason));
            },
            Ok(resp) => resp,
        };

        let status: StatusCode = http_response.status();
        let exit_code: Option<i32> = if status.is_success() {
            let parsed: ::reqwest::Result<Option<i32>> = match request {
                ExitCodeRequest::Wait => http_response
                    .json::<WaitResponse>()
                    .await
                    .map(|response| Some(response.exit_code)),
                ExitCodeRequest::Kill(_) => http_response
                    .json::<KillResponse>()
                    .await
                    .map(|response| response.exit_code),
            };
            match parsed {
                Err(error) => {
                    let reason: String = format!(
                        "failed to decode user VM {message_type} response (url={}, error={error})",
                        request_url
                    );
                    error!("request_exit_code(): {reason}");
                    return Err(::anyhow::anyhow!(reason));
                },
                Ok(exit_code) => exit_code,
            }
        } else {
            let details: String = Self::format_error_details(http_response, status).await;
            let reason: String = format!(
                "nanvixd rejected user VM {message_type} (user_vm_id={}, details={details})",
                user_vm_id
            );
            error!("request_exit_code(): {reason}");
            return Err(::anyhow::anyhow!(reason));
        };

        match exit_code {
            Some(0) => debug!("request_exit_code(): uservm {} exited", user_vm_id),
            Some(exit_code) => {
                debug!(
                    "request_exit_code(): nanvixd reported non-zero exit code (user_vm_id={}, \
                     exit_code={})",
                    user_vm_id, exit_code
                );
            },
            None => {
                // The User VM still runs, so it leaves nothing to clean up yet.
                debug!("request_exit_code(): uservm {} acknowledged the signal", user_vm_id);
                return Ok(None);
            },
        }

        sleep(cleanup_delay).await;

        Ok(exit_code)
    }

    ///
    /// # Description
    ///
    /// Requires the exit code that the reply to a WAIT or KILL request must carry.
    ///
    /// # Parameters
    ///
    /// - `exit_code`: Exit code of the reply, if any.
    /// - `user_vm_id`: Identifier of the User VM.
    ///
    /// # Return Value
    ///
    /// Returns the exit code; returns an error if the reply carries none.
    ///
    fn require_exit_code(exit_code: Option<i32>, user_vm_id: UserVmIdentifier) -> Result<i32> {
        exit_code.ok_or_else(|| {
            let reason: String =
                format!("nanvixd replied without an exit code (user_vm_id={user_vm_id})");
            error!("require_exit_code(): {reason}");
            ::anyhow::anyhow!(reason)
        })
    }

    ///
    /// # Description
    ///
    /// Terminates the User VM with a KILL request, and returns the exit code reported by the
    /// workload. The User VM is then not terminated again when dropped.
    ///
    /// # Parameters
    ///
    /// - `signal`: Signal that the KILL request names, if any: `SIGKILL`, or none, as the Nanvix
    ///   Daemon delivers any other signal to the workload without terminating it (see
    ///   [`Self::signal`]).
    ///
    /// # Return Value
    ///
    /// Returns the exit code reported by the User VM on success; returns an error if the
    /// termination request fails.
    ///
    pub async fn terminate(&mut self, signal: Option<u32>) -> Result<i32> {
        let request_url: String = self.request_url.clone();
        let user_vm_id: UserVmIdentifier = self.user_vm_id;
        let request: ExitCodeRequest = ExitCodeRequest::Kill(signal);
        let exit_code: Option<i32> =
            Self::request_exit_code(request_url, user_vm_id, request, self.cleanup_delay()).await?;
        let exit_code: i32 = Self::require_exit_code(exit_code, user_vm_id)?;
        self.terminated = true;
        Ok(exit_code)
    }

    ///
    /// # Description
    ///
    /// Delivers a signal to the workload with a KILL request, which the Nanvix Daemon delivers
    /// without terminating the User VM, unless the signal is `SIGKILL`.
    ///
    /// # Parameters
    ///
    /// - `signal`: Signal to deliver.
    ///
    /// # Return Value
    ///
    /// Returns `None` once the workload acknowledged the signal, or the exit code of the User VM if
    /// it already exited; returns an error if the request fails.
    ///
    pub async fn signal(&mut self, signal: u32) -> Result<Option<i32>> {
        let request_url: String = self.request_url.clone();
        let request: ExitCodeRequest = ExitCodeRequest::Kill(Some(signal));
        Self::request_exit_code(request_url, self.user_vm_id, request, self.cleanup_delay()).await
    }

    ///
    /// # Description
    ///
    /// Waits for the User VM to exit, and returns the exit code reported by the workload.
    ///
    /// The Nanvix Daemon replies to the WAIT request once the workload exits, without terminating
    /// it. After calling this method, the User VM will not be terminated when dropped, as it exited.
    ///
    /// # Return Value
    ///
    /// Returns the exit code reported by the User VM on success; returns an error if the WAIT
    /// request fails.
    ///
    pub async fn wait(&mut self) -> Result<i32> {
        let request_url: String = self.request_url.clone();
        let user_vm_id: UserVmIdentifier = self.user_vm_id;
        let request: ExitCodeRequest = ExitCodeRequest::Wait;
        let exit_code: Option<i32> =
            Self::request_exit_code(request_url, user_vm_id, request, self.cleanup_delay()).await?;
        let exit_code: i32 = Self::require_exit_code(exit_code, user_vm_id)?;
        self.terminated = true;
        Ok(exit_code)
    }

    ///
    /// # Description
    ///
    /// Sends a WAIT request for the User VM from a background task, without waiting for it to
    /// complete.
    ///
    /// The Nanvix Daemon only replies to a WAIT request once the workload exits, so the request
    /// stays in flight until then. It fails if the Nanvix Daemon closes the connection first, for
    /// instance because it shuts down.
    ///
    /// # Return Value
    ///
    /// Returns a handle to the background task, which yields the exit code reported by the User
    /// VM, or an error if the request fails.
    ///
    pub fn spawn_wait(&self) -> JoinHandle<Result<i32>> {
        let request_url: String = self.request_url.clone();
        let user_vm_id: UserVmIdentifier = self.user_vm_id;
        let cleanup_delay: Duration = self.cleanup_delay();
        ::tokio::spawn(async move {
            let exit_code: Option<i32> = Self::request_exit_code(
                request_url,
                user_vm_id,
                ExitCodeRequest::Wait,
                cleanup_delay,
            )
            .await?;
            Self::require_exit_code(exit_code, user_vm_id)
        })
    }

    ///
    /// # Description
    ///
    /// Gives up the responsibility of terminating the User VM, so that dropping this handle no
    /// longer terminates it.
    ///
    /// This method should be called when the User VM is taken down by other means, such as when
    /// the Nanvix Daemon shuts down, after which a request to terminate it would fail.
    ///
    pub fn disown(&mut self) {
        self.terminated = true;
    }

    ///
    /// # Description
    ///
    /// Terminates a User VM with a KILL request, unless the Nanvix Daemon does not reply in time.
    ///
    /// # Parameters
    ///
    /// - `request_url`: Endpoint used to reach the Nanvix Daemon.
    /// - `user_vm_id`: Identifier of the User VM.
    /// - `cleanup_delay`: Time to wait after the User VM exits.
    /// - `time_limit`: Maximum time to wait for the reply of the Nanvix Daemon.
    ///
    /// # Return Value
    ///
    /// Returns the exit code reported by the User VM on success; returns an error if the request
    /// fails or if the Nanvix Daemon does not reply in time.
    ///
    async fn kill_within(
        request_url: String,
        user_vm_id: UserVmIdentifier,
        cleanup_delay: Duration,
        time_limit: Duration,
    ) -> Result<i32> {
        let request: ExitCodeRequest = ExitCodeRequest::Kill(None);
        match timeout(
            time_limit,
            Self::request_exit_code(request_url, user_vm_id, request, cleanup_delay),
        )
        .await
        {
            Ok(result) => Self::require_exit_code(result?, user_vm_id),
            Err(_elapsed) => {
                let reason: String = format!(
                    "nanvixd did not reply to the KILL request in time (user_vm_id={user_vm_id}, \
                     timeout_ms={})",
                    time_limit.as_millis()
                );
                error!("kill_within(): {reason}");
                Err(::anyhow::anyhow!(reason))
            },
        }
    }

    ///
    /// # Description
    ///
    /// Returns the address of the gateway endpoint of the User VM, as reported by the Nanvix
    /// Daemon.
    ///
    /// # Return Value
    ///
    /// Returns the gateway endpoint address (a socket path on Unix).
    ///
    #[cfg_attr(not(unix), allow(dead_code))]
    pub fn gateway_sockaddr(&self) -> &str {
        self.gateway_sockaddr.as_str()
    }
}

impl Drop for UserVm {
    ///
    /// # Description
    ///
    /// Ensures the User VM is terminated when this handle goes out of scope by synchronously
    /// sending a KILL request, for at most [`DROP_KILL_TIMEOUT`]. Skips termination if `wait()`
    /// reported that the User VM exited.
    ///
    /// # Return Value
    ///
    /// Returns `()`; logs errors when termination cannot be completed.
    ///
    fn drop(&mut self) {
        trace!("drop(): user_vm_id={}", self.user_vm_id);

        // Skip termination if already explicitly terminated.
        if self.terminated {
            trace!("drop(): user_vm_id={} already terminated, skipping", self.user_vm_id);
            return;
        }

        if let Ok(handle) = ::tokio::runtime::Handle::try_current() {
            let request_url: String = self.request_url.clone();
            let user_vm_id: UserVmIdentifier = self.user_vm_id;

            let kill_result: Result<i32> = block_in_place(|| {
                handle.block_on(Self::kill_within(
                    request_url,
                    user_vm_id,
                    self.cleanup_delay(),
                    DROP_KILL_TIMEOUT,
                ))
            });

            match kill_result {
                Ok(exit_code) if exit_code != 0 => {
                    debug!(
                        "drop(): user VM terminated with non-zero exit code (user_vm_id={}, \
                         exit_code={exit_code})",
                        self.user_vm_id
                    );
                },
                Ok(_) => {},
                Err(error) => {
                    error!(
                        "drop(): failed to terminate user VM (user_vm_id={}, error={error})",
                        self.user_vm_id
                    );
                },
            }
        } else {
            match ::tokio::runtime::Runtime::new() {
                Ok(runtime) => match runtime.block_on(Self::kill_within(
                    self.request_url.clone(),
                    self.user_vm_id,
                    self.cleanup_delay(),
                    DROP_KILL_TIMEOUT,
                )) {
                    Ok(exit_code) if exit_code != 0 => {
                        debug!(
                            "drop(): user VM terminated with non-zero exit code (user_vm_id={}, \
                             exit_code={exit_code})",
                            self.user_vm_id
                        );
                    },
                    Ok(_) => {},
                    Err(error) => {
                        error!(
                            "drop(): failed to terminate user VM (user_vm_id={}, error={error})",
                            self.user_vm_id
                        );
                    },
                },
                Err(error) => {
                    error!(
                        "drop(): failed to build runtime for user VM termination (user_vm_id={}, \
                         error={error})",
                        self.user_vm_id
                    );
                },
            }
        }
    }
}

//==================================================================================================
// Gateway Stream
//==================================================================================================

/// Number of bytes in the little-endian length prefix for a Windows gateway input frame.
#[cfg(windows)]
const GATEWAY_INPUT_FRAME_HEADER_LEN: usize = ::std::mem::size_of::<u32>();

/// Encoded header and borrowed payload segments for a Windows gateway input frame.
#[cfg(windows)]
type GatewayInputFrame<'a> = ([u8; GATEWAY_INPUT_FRAME_HEADER_LEN], &'a [u8]);

/// Encodes a Windows gateway input frame without copying its payload.
///
/// Empty payloads are suppressed because a zero-length frame is reserved for EOF.
#[cfg(windows)]
fn encode_gateway_input_frame(payload: &[u8]) -> ::std::io::Result<Option<GatewayInputFrame<'_>>> {
    let header: Option<[u8; GATEWAY_INPUT_FRAME_HEADER_LEN]> =
        encode_gateway_input_frame_header(payload.len())?;
    Ok(header.map(|header| (header, payload)))
}

/// Encodes the length prefix for a Windows gateway input frame.
#[cfg(windows)]
fn encode_gateway_input_frame_header(
    payload_len: usize,
) -> ::std::io::Result<Option<[u8; GATEWAY_INPUT_FRAME_HEADER_LEN]>> {
    if payload_len == 0 {
        return Ok(None);
    }

    let payload_len: u32 = u32::try_from(payload_len).map_err(|_| {
        ::std::io::Error::new(
            ::std::io::ErrorKind::InvalidInput,
            "gateway input record exceeds u32 length",
        )
    })?;
    Ok(Some(payload_len.to_le_bytes()))
}

/// Encodes the in-band EOF marker for a Windows gateway input stream.
#[cfg(windows)]
fn encode_gateway_input_eof_frame() -> [u8; GATEWAY_INPUT_FRAME_HEADER_LEN] {
    0u32.to_le_bytes()
}

///
/// # Description
///
/// Transport-agnostic handle to the User VM gateway endpoint exposed by nanvixd.
///
/// The standalone gateway is a single point at which the test harness exchanges guest stdio.
/// Its underlying transport is platform-dependent:
///
/// - **Unix**: a Unix-domain socket, wrapped in [`SocketStream`].
/// - **Windows**: a named pipe (`\\.\pipe\...`), since Unix-domain sockets are unavailable.
///   Windows only supports standalone deployments. Because
///   named pipes have no half-close primitive, the input (stdin) direction is framed to emulate
///   one: each record is a little-endian `u32` length followed by that many payload bytes, and a
///   zero-length record signals EOF. The output direction stays a raw byte stream.
///
pub(crate) enum GatewayStream {
    /// Gateway exposed via a `syscomm` socket stream (TCP, or a Unix-domain socket on Unix).
    /// Only constructed on Unix; on Windows the gateway is always a named pipe.
    #[cfg_attr(windows, allow(dead_code))]
    Socket(SocketStream),
    /// Gateway exposed via a Windows named pipe (used by the standalone deployment).
    #[cfg(windows)]
    Pipe(::tokio::net::windows::named_pipe::NamedPipeClient),
}

impl GatewayStream {
    ///
    /// # Description
    ///
    /// Establishes a single connection to the gateway endpoint, selecting the transport that
    /// matches the requested socket type and host platform.
    ///
    /// # Parameters
    ///
    /// - `socket_type`: Transport requested by the caller (`Unix` for standalone deployments).
    /// - `address`: Gateway endpoint address returned by nanvixd.
    ///
    /// # Return Value
    ///
    /// Returns a connected gateway stream on success; returns an I/O error on failure so the
    /// caller's retry loop can decide whether to try again.
    ///
    pub(crate) async fn connect(socket_type: SocketType, address: &str) -> ::std::io::Result<Self> {
        // On Windows the standalone gateway is exposed as a named pipe rather than a
        // Unix-domain socket, which the platform does not provide. TCP gateways are
        // not supported on Windows, so reject them up front rather than falling through to the
        // socket path and surfacing confusing connection retries/timeouts.
        #[cfg(windows)]
        {
            match socket_type {
                SocketType::Unix => {
                    let client: ::tokio::net::windows::named_pipe::NamedPipeClient =
                        ::tokio::net::windows::named_pipe::ClientOptions::new().open(address)?;
                    Ok(GatewayStream::Pipe(client))
                },
                SocketType::Tcp => Err(::std::io::Error::new(
                    ::std::io::ErrorKind::Unsupported,
                    "TCP gateways are not supported on Windows",
                )),
            }
        }

        #[cfg(unix)]
        {
            let stream: SocketStream = UnboundSocket::new(socket_type).connect(address).await?;
            Ok(GatewayStream::Socket(stream))
        }
    }

    ///
    /// # Description
    ///
    /// Writes the entire buffer to the gateway endpoint.
    ///
    pub(crate) async fn write_all(&mut self, buf: &[u8]) -> ::std::io::Result<()> {
        match self {
            GatewayStream::Socket(stream) => stream.write_all(buf).await,
            #[cfg(windows)]
            GatewayStream::Pipe(pipe) => {
                use ::tokio::io::AsyncWriteExt;
                // The Windows gateway emulates the Unix half-close with a framed input
                // direction: each record is a little-endian `u32` length followed by that many
                // payload bytes (see `shutdown_write` for the matching zero-length EOF record).
                let frame: Option<GatewayInputFrame<'_>> = encode_gateway_input_frame(buf)?;
                match frame {
                    Some((header, payload)) => {
                        pipe.write_all(&header).await?;
                        pipe.write_all(payload).await
                    },
                    None => Ok(()),
                }
            },
        }
    }

    ///
    /// # Description
    ///
    /// Signals end-of-input to the gateway endpoint.
    ///
    /// On Unix this half-closes the write direction so the peer observes EOF on the guest's stdin.
    ///
    /// Windows named pipes have no half-close primitive. The gateway therefore emulates one with a
    /// framed input direction: this writes a zero-length EOF record so the daemon-side bridge
    /// closes the guest's stdin while the pipe stays open for reading the guest's output.
    ///
    pub(crate) async fn shutdown_write(&mut self) -> ::std::io::Result<()> {
        match self {
            GatewayStream::Socket(stream) => stream.shutdown_write().await,
            #[cfg(windows)]
            GatewayStream::Pipe(pipe) => {
                use ::tokio::io::AsyncWriteExt;
                // Zero-length record = in-band EOF marker. Flush so the bridge observes it
                // promptly; the pipe stays open so guest output can still be read.
                let eof_frame: [u8; GATEWAY_INPUT_FRAME_HEADER_LEN] =
                    encode_gateway_input_eof_frame();
                pipe.write_all(&eof_frame).await?;
                pipe.flush().await
            },
        }
    }

    ///
    /// # Description
    ///
    /// Reads exactly enough bytes to fill the provided buffer from the gateway endpoint.
    ///
    pub(crate) async fn read_exact(&mut self, buf: &mut [u8]) -> ::std::io::Result<usize> {
        match self {
            GatewayStream::Socket(stream) => stream.read_exact(buf).await,
            #[cfg(windows)]
            GatewayStream::Pipe(pipe) => {
                use ::tokio::io::AsyncReadExt;
                pipe.read_exact(buf).await?;
                Ok(buf.len())
            },
        }
    }
}

//==================================================================================================
// User VM Arguments
//==================================================================================================

///
/// # Description
///
/// Arguments required to request a new User VM deployment from the Nanvix Daemon.
pub struct UserVmArgs {
    /// HTTP headers forwarded to the Nanvix Daemon REST endpoint.
    headers: HeaderMap,
    /// Tenant identifier forwarded to the Nanvix Daemon.
    tenant_id: String,
    /// Application workload name used to identify the sandbox.
    app_name: String,
    /// Binary path that should execute inside the User VM.
    program_path: String,
    /// Optional command-line arguments forwarded to the workload.
    program_args: Option<String>,
    /// Optional environment variables forwarded to the workload (combined into program_args
    /// using the documented `<args>;<env>` format before sending to nanvixd).
    program_env: Option<String>,
    /// Host endpoints of the standard input, output, and error of the workload, if any.
    stdio: [Option<String>; 3],
    /// Whether the console of the workload is a terminal, rather than a pipe.
    terminal: bool,
}

impl UserVmArgs {
    ///
    /// # Description
    ///
    /// Creates and configures the HTTP headers and workload metadata required to request a new
    /// User VM deployment via the Nanvix Daemon REST API.
    ///
    /// # Parameters
    ///
    /// - `tenant_id`: Identifier used to isolate the sandbox resources.
    /// - `app_name`: Human-readable application workload name.
    /// - `program_path`: Absolute path to the executable launched inside the User VM.
    /// - `program_args`: Optional command-line arguments forwarded to the executable.
    /// - `program_env`: Optional environment variables forwarded to the executable.
    ///
    /// # Return Value
    ///
    /// Returns a fully prepared argument bundle with headers and metadata when header
    /// construction succeeds; returns an error if the message-type header value cannot be built.
    ///
    pub fn new(
        tenant_id: &str,
        app_name: &str,
        program_path: &str,
        program_args: Option<&str>,
        program_env: Option<&str>,
    ) -> Result<Self> {
        let mut headers: HeaderMap = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));

        let message_type_value: HeaderValue =
            match HeaderValue::from_str(MessageType::New.to_string().as_str()) {
                Ok(value) => value,
                Err(error) => {
                    let reason: String =
                        format!("failed to build header value for MessageType::New ({error})");
                    error!("new(): {reason}");
                    return Err(::anyhow::anyhow!(reason));
                },
            };
        headers.insert(HTTP_HEADER_MESSAGE_TYPE, message_type_value);

        Ok(Self {
            headers,
            tenant_id: tenant_id.to_string(),
            app_name: app_name.to_string(),
            program_path: program_path.to_string(),
            program_args: program_args.map(|value| value.to_string()),
            program_env: program_env.map(|value| value.to_string()),
            stdio: [None, None, None],
            terminal: false,
        })
    }

    ///
    /// # Description
    ///
    /// Names host endpoints for the standard input, output, and error of the workload, which then
    /// gets no gateway endpoint.
    ///
    /// # Parameters
    ///
    /// - `stdio`: Paths of the endpoints of the standard input, output, and error.
    ///
    /// # Return Value
    ///
    /// Returns the argument bundle with the endpoints.
    ///
    pub fn with_stdio(mut self, stdio: [&str; 3]) -> Self {
        self.stdio = stdio.map(|path| Some(path.to_string()));
        self
    }

    ///
    /// # Description
    ///
    /// Sets whether the console of the workload is a terminal, rather than a pipe.
    ///
    /// # Parameters
    ///
    /// - `terminal`: Whether the console of the workload is a terminal.
    ///
    /// # Return Value
    ///
    /// Returns the argument bundle with the mode of the console.
    ///
    pub fn with_terminal(mut self, terminal: bool) -> Self {
        self.terminal = terminal;
        self
    }

    ///
    /// # Description
    ///
    /// Returns a fresh copy of the HTTP headers prepared for the Nanvix Daemon request.
    ///
    /// # Return Value
    ///
    /// Returns a header map containing the content type and message type markers needed to spawn
    /// the User VM.
    ///
    pub fn headers(&self) -> HeaderMap {
        self.headers.clone()
    }

    ///
    /// # Description
    ///
    /// Builds the combined `program_args` string using the documented `<args>;<env>` format.
    ///
    /// When environment variables are present, they are appended after a `;` separator so that
    /// the kernel's `split_cmdline()` can split them. When only one of args or env is present,
    /// the appropriate prefix or suffix is used.
    ///
    /// # Return Value
    ///
    /// Returns the combined string ready to be sent as the `program_args` field in the HTTP
    /// `New` message.
    ///
    fn combined_program_args(&self) -> String {
        crate::executor::combine_args_env(self.program_args.as_deref(), self.program_env.as_deref())
    }
}

//==================================================================================================
// Tests
//==================================================================================================

#[cfg(test)]
mod tests;
