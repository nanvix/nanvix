// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Standalone HTTP client implementation.
//!
//! In standalone mode, the HTTP client directly drives User VM instances without going through a
//! sandbox cache, system VM, control-plane, or gateway. Each NEW request spawns a VM with IKC-based
//! I/O channels, which a task of its own supervises until the VM exits. A WAIT request waits for the
//! VM to exit and returns its exit code. A KILL request that names `SIGKILL`, or no signal, stops
//! the VM at once, waits for it to exit, releases its gateway endpoint, and returns its exit code. A
//! KILL request that names any other signal delivers it to the guest, and returns once the guest
//! acknowledges it. Guest stdout data is exposed via the I/O channels for gateway stream support,
//! or relayed to the host endpoints that the NEW request named (see [`stdio`]).

//==================================================================================================
// Modules
//==================================================================================================

mod stdio;

//==================================================================================================
// Imports
//==================================================================================================

use self::stdio::{
    StdioEndpoints,
    StdioPaths,
    ENDPOINT_OPEN_TIMEOUT,
};
use crate::{
    message,
    message::{
        ErrorCode,
        MessageType,
        HTTP_HEADER_MESSAGE_TYPE,
    },
};
#[cfg(unix)]
use ::anyhow::Context;
use ::anyhow::Result;
use ::http_body_util::{
    BodyExt,
    Full,
};
use ::hyper::{
    body::{
        Bytes,
        Incoming,
    },
    service::Service,
    Request,
    Response,
    StatusCode,
};
use ::log::{
    debug,
    error,
    info,
    trace,
    warn,
};
use ::nanvix_sandbox_config::StandaloneConfig;
use ::std::{
    future::Future,
    pin::Pin,
    sync::Arc,
    time::Duration,
};
#[cfg(windows)]
use ::tokio::net::windows::named_pipe::{
    NamedPipeServer,
    ServerOptions,
};
#[cfg(unix)]
use ::tokio::net::UnixListener;
use ::tokio::{
    io::{
        AsyncReadExt,
        AsyncWriteExt,
    },
    sync::{
        mpsc,
        oneshot,
        watch,
        Mutex,
    },
    task::JoinHandle,
    time::{
        sleep_until,
        timeout,
        Instant,
    },
};
use ::user_vm_api::UserVmIdentifier;
use ::uservm::{
    standalone::{
        SignalAcknowledgment,
        StandaloneVmController,
        StandaloneVmHandle,
        StandaloneVmIo,
    },
    teardown::UncleanShutdown,
};

//==================================================================================================
// Constants
//==================================================================================================

/// Exit code reported for a VM that failed, instead of the exit status of its guest.
const VM_FAILURE_EXIT_CODE: i32 = -1;

/// Signal of a KILL request that names none (`SIGKILL`).
const DEFAULT_KILL_SIGNAL: u32 = 9;

/// Largest signal that a KILL request may name (`SIGRTMAX` on Linux).
const MAX_KILL_SIGNAL: u32 = 64;

/// Base of the exit code of a VM that a KILL request stopped, to which the signal of the request is
/// added, as shells report a process that a signal terminated.
const KILLED_EXIT_CODE_BASE: i32 = 128;

/// Time that a VM has to stop through the shutdown path of its orchestrator once a KILL request asks
/// it to: its supervisor then aborts it, and the KILL requests for it fail.
const KILL_STOP_TIMEOUT: Duration = Duration::from_secs(10);

/// Time that the guest of a VM has to acknowledge the signal of a KILL request that it delivers:
/// the KILL request fails afterwards.
const KILL_SIGNAL_TIMEOUT: Duration = Duration::from_secs(10);

/// Time that the relay of the standard streams of a VM with host endpoints has to stop once it is
/// released, which it does once it completes the write that it started: it is aborted afterwards.
const RELAY_STOP_TIMEOUT: Duration = Duration::from_secs(5);

//==================================================================================================
// Structures
//==================================================================================================

///
/// # Description
///
/// User VM that runs in standalone mode, or that ran, until a NEW request replaces it.
///
/// A task of its own supervises the VM: it stops the VM when a KILL request asks it to, waits for
/// the VM to exit, and reports its exit code to every request that waits for it. The exit code is
/// kept once the VM exits, so that later requests get it as well.
///
struct StandaloneVm {
    /// Identifier of the VM, as the NEW request that started it returned it.
    id: UserVmIdentifier,
    /// Aborts the VM, and delivers signals to its guest.
    controller: StandaloneVmController,
    /// Asks the supervisor to stop the VM, with the exit code to report for it.
    kills: mpsc::Sender<i32>,
    /// Exit code of the VM, once it exits.
    exit_code: watch::Receiver<Option<VmExit>>,
    /// Task that waits for the VM to exit, and reports its exit code.
    supervisor: JoinHandle<()>,
    /// Gateway endpoint of the VM, until it is released.
    gateway: Option<Gateway>,
    /// Relay of the standard streams of the guest with the host endpoints that the NEW request
    /// named instead of the gateway endpoint, until it is released.
    endpoints: Option<EndpointRelay>,
}

///
/// # Description
///
/// Exit of a VM, as its supervisor reports it.
///
#[derive(Clone, Copy, Debug)]
struct VmExit {
    /// Exit code of the VM.
    code: i32,
    /// Whether the supervisor aborted the VM, as it did not stop in time after a KILL request: the
    /// VM then did not confirm that it stopped.
    aborted: bool,
}

///
/// # Description
///
/// Gateway endpoint of a VM, at which a host-side consumer exchanges the standard streams of the
/// guest, along with the task that bridges it with the guest's IKC I/O channels.
///
/// The gateway endpoint outlives the guest, so that a consumer that connects once the guest exited
/// still gets the output of the guest. Releasing it while the guest runs would drop the output
/// channel of the guest, which fails the guest's write() calls (see
/// `uservm::standalone::handle_write_request`). It is released once a KILL request that stops the VM,
/// or finds it exited, completes, once a NEW request replaces the VM, or once the daemon shuts down.
///
struct Gateway {
    /// Task bridging the cross-platform gateway endpoint with the
    /// guest's IKC I/O channels.
    bridge: JoinHandle<()>,
    /// Path of the gateway endpoint, held so that dropping it, along with the
    /// rest of the gateway endpoint, removes the gateway socket file on Unix
    /// (see [`GatewayEndpointPath`]).
    _path: GatewayEndpointPath,
}

///
/// # Description
///
/// Relay of the standard streams of the guest of a VM with the host endpoints that the NEW request
/// named, along with the task that runs it.
///
/// The relay writes the output of the guest to the endpoints until the guest exits, and then
/// closes them: WAIT requests reply once it did. It is released as a [`Gateway`] is, which drops the
/// output that the endpoints did not get yet.
///
struct EndpointRelay {
    /// Task that relays the standard streams of the guest.
    task: JoinHandle<()>,
    /// Closes once the task stops: once it closed the endpoints, or once it is released.
    stopped: watch::Receiver<()>,
    /// Asks the task to stop, which drops the output that it did not write yet.
    stop: watch::Sender<bool>,
}

///
/// # Description
///
/// Path of the gateway endpoint bound for a VM.
///
/// On Unix, the gateway endpoint is a Unix-domain socket, whose file outlives the listener that
/// bound it. Dropping this value removes the socket file, which ties the lifetime of the file to
/// the [`Gateway`] that owns it: the file is removed on every path that releases the gateway
/// endpoint or drops it. Only the socket file that was bound is removed: if another file has
/// replaced it at the same path, that file is left alone.
/// This check is best effort, as it cannot be made atomic with the removal, so a file that replaces
/// the socket right between the check and the removal is removed nonetheless. This only matters if
/// several daemons are configured with the same gateway path, which is not supported anyway, as
/// binding a gateway endpoint removes any file found at its path. On Windows, the gateway endpoint
/// is a named pipe, which the OS reclaims once its last handle is closed, so dropping this value
/// has no effect.
///
struct GatewayEndpointPath {
    /// Path at which the gateway endpoint is bound.
    path: String,
    /// Device and inode numbers of the socket file that was bound at `path`.
    #[cfg(unix)]
    file_id: (u64, u64),
}

///
/// # Description
///
/// Shared state for standalone mode, holding configuration and the single VM.
///
/// In standalone mode at most one VM runs at a time.
///
pub struct StandaloneState {
    /// Configuration for launching new VMs.
    config: StandaloneConfig,
    /// The VM that runs, or the last one that ran, until a NEW request replaces it.
    vm: Mutex<Option<StandaloneVm>>,
}

/// User VM identifier of the first VM in standalone mode: each NEW request that replaces a VM gives
/// the new one the next identifier.
const STANDALONE_VM_ID: UserVmIdentifier = UserVmIdentifier::new(1);

impl StandaloneState {
    ///
    /// # Description
    ///
    /// Creates a new standalone state with the given configuration.
    ///
    pub fn new(config: StandaloneConfig) -> Self {
        Self {
            config,
            vm: Mutex::new(None),
        }
    }

    ///
    /// # Description
    ///
    /// Returns whether a VM is currently running.
    ///
    pub async fn has_running_vm(&self) -> bool {
        self.vm
            .lock()
            .await
            .as_ref()
            .is_some_and(StandaloneVm::is_running)
    }

    ///
    /// # Description
    ///
    /// Performs cleanup by aborting the VM if it still runs, and releasing its gateway endpoint,
    /// which removes its gateway socket.
    ///
    pub async fn cleanup(&self) {
        if let Some(vm) = self.vm.lock().await.take() {
            info!("cleanup(): tearing down VM");
            vm.tear_down().await;
            debug!("cleanup(): VM cleaned up");
        }
    }
}

impl StandaloneVm {
    ///
    /// # Description
    ///
    /// Starts supervising a VM that was just spawned.
    ///
    /// # Parameters
    ///
    /// - `id`: Identifier of the VM.
    /// - `handle`: Handle of the VM.
    /// - `gateway`: Gateway endpoint of the VM, if any.
    /// - `endpoints`: Relay of the standard streams of the guest with host endpoints, if any.
    ///
    /// # Returns
    ///
    /// The supervised VM.
    ///
    fn supervise(
        id: UserVmIdentifier,
        handle: StandaloneVmHandle,
        gateway: Option<Gateway>,
        endpoints: Option<EndpointRelay>,
    ) -> Self {
        let controller: StandaloneVmController = handle.controller();
        let stopper: StandaloneVmController = controller.clone();
        let aborter: StandaloneVmController = controller.clone();
        // One pending request is enough: the supervisor stops the VM once.
        let (kills_tx, kills_rx): (mpsc::Sender<i32>, mpsc::Receiver<i32>) = mpsc::channel(1);
        let (exit_code_tx, exit_code_rx): (
            watch::Sender<Option<VmExit>>,
            watch::Receiver<Option<VmExit>>,
        ) = watch::channel(None);
        let supervisor: JoinHandle<()> = tokio::spawn(report_exit_code(
            handle.wait(),
            move || stopper.request_stop(),
            move || aborter.abort(),
            KILL_STOP_TIMEOUT,
            kills_rx,
            exit_code_tx,
        ));
        Self {
            id,
            controller,
            kills: kills_tx,
            exit_code: exit_code_rx,
            supervisor,
            gateway,
            endpoints,
        }
    }

    ///
    /// # Description
    ///
    /// Returns whether the VM still runs.
    ///
    fn is_running(&self) -> bool {
        // A supervisor that stopped without reporting the exit code no longer supervises any VM.
        self.exit_code.borrow().is_none() && !self.supervisor.is_finished()
    }

    ///
    /// # Description
    ///
    /// Tears the VM down: aborts it if it still runs, waits for its supervisor to settle, and then
    /// releases its gateway endpoint, which removes its gateway socket, or its endpoint relay.
    ///
    async fn tear_down(mut self) {
        // Aborting a VM that already exited has no effect.
        self.controller.abort();
        if let Err(error) = (&mut self.supervisor).await {
            warn!("tear_down(): VM supervisor failed (error={error:?})");
        }
        self.release_stdio().await;
    }

    ///
    /// # Description
    ///
    /// Releases the gateway endpoint of the VM, or the relay of its standard streams with host
    /// endpoints.
    ///
    async fn release_stdio(&mut self) {
        Gateway::release(&mut self.gateway).await;
        EndpointRelay::release(&mut self.endpoints).await;
    }
}

impl EndpointRelay {
    ///
    /// # Description
    ///
    /// Starts relaying the standard streams of a guest with host endpoints.
    ///
    /// # Parameters
    ///
    /// - `endpoints`: Host endpoints of the standard streams of the guest.
    /// - `io`: I/O channels of the guest.
    ///
    /// # Returns
    ///
    /// The relay.
    ///
    fn spawn(endpoints: StdioEndpoints, io: StandaloneVmIo) -> Self {
        let (stopped_tx, stopped): (watch::Sender<()>, watch::Receiver<()>) = watch::channel(());
        let (stop, stop_rx): (watch::Sender<bool>, watch::Receiver<bool>) = watch::channel(false);
        let task: JoinHandle<()> = tokio::spawn(async move {
            endpoints.relay(io, stop_rx).await;
            // The channel closes once the task stops, even if it is aborted.
            drop(stopped_tx);
        });
        Self {
            task,
            stopped,
            stop,
        }
    }

    ///
    /// # Description
    ///
    /// Releases a relay, unless it was released already, as [`Gateway::release`] does: asks its
    /// task to stop, which closes the endpoints, so that a NEW request may open them again, and
    /// waits for it. The task completes the write that it started, so that no write of the VM lands
    /// once the relay is released, unless it does not stop within [`RELAY_STOP_TIMEOUT`].
    ///
    async fn release(relay: &mut Option<Self>) {
        if let Some(Self { task, stop, .. }) = relay.as_mut() {
            stop.send_replace(true);
            let stopped: Result<(), ::tokio::task::JoinError> =
                match timeout(RELAY_STOP_TIMEOUT, &mut *task).await {
                    Ok(stopped) => stopped,
                    Err(_) => {
                        warn!(
                            "release(): relay did not stop in {RELAY_STOP_TIMEOUT:?}, aborting it"
                        );
                        task.abort();
                        (&mut *task).await
                    },
                };
            if let Some(error) = stopped.err().filter(|error| !error.is_cancelled()) {
                warn!("release(): endpoint relay failed (error={error:?})");
            }
            *relay = None;
        }
    }
}

impl Gateway {
    ///
    /// # Description
    ///
    /// Releases a gateway endpoint, unless it was released already: stops the bridge task, and then
    /// removes the gateway socket on Unix. It waits for the task to stop, so that the endpoint that
    /// the task holds is closed before a NEW request binds another one at the same path. The gateway
    /// is kept until then: if this function is cancelled, as closing the connection of a request
    /// does, the next call waits for the task to stop.
    ///
    async fn release(gateway: &mut Option<Self>) {
        if let Some(Self { bridge, .. }) = gateway.as_mut() {
            bridge.abort();
            if let Some(error) = bridge.await.err().filter(|error| !error.is_cancelled()) {
                warn!("release(): gateway bridge failed (error={error:?})");
            }
            *gateway = None;
        }
    }
}

impl GatewayEndpointPath {
    ///
    /// # Description
    ///
    /// Takes ownership of the gateway endpoint that was just bound at a given path.
    ///
    /// # Parameters
    ///
    /// - `path`: Path at which the gateway endpoint was bound.
    ///
    /// # Returns
    ///
    /// On success, returns the path of the gateway endpoint, which removes the endpoint from the
    /// filesystem when dropped on Unix. On failure, returns an error if the socket file of the
    /// endpoint cannot be inspected on Unix.
    ///
    fn new(path: &str) -> ::std::io::Result<Self> {
        #[cfg(unix)]
        let file_id: (u64, u64) = file_id(&::std::fs::symlink_metadata(path)?);
        Ok(Self {
            path: path.to_string(),
            #[cfg(unix)]
            file_id,
        })
    }

    ///
    /// # Description
    ///
    /// Returns the path at which the gateway endpoint is bound.
    ///
    fn as_str(&self) -> &str {
        self.path.as_str()
    }
}

#[cfg(unix)]
impl Drop for GatewayEndpointPath {
    fn drop(&mut self) {
        // Leave the path alone if it no longer refers to the socket file that was bound there.
        match ::std::fs::symlink_metadata(&self.path) {
            Ok(metadata) if file_id(&metadata) == self.file_id => {},
            Ok(_) => {
                warn!("drop(): gateway socket {} was replaced, leaving it in place", self.path);
                return;
            },
            Err(e) if e.kind() == ::std::io::ErrorKind::NotFound => return,
            Err(e) => {
                warn!("drop(): failed to inspect gateway socket {} (error={e})", self.path);
                return;
            },
        }
        match ::std::fs::remove_file(&self.path) {
            Ok(()) => debug!("drop(): removed gateway socket {}", self.path),
            Err(e) if e.kind() == ::std::io::ErrorKind::NotFound => {},
            Err(e) => warn!("drop(): failed to remove gateway socket {} (error={e})", self.path),
        }
    }
}

///
/// # Description
///
/// Returns the device and inode numbers that identify a file.
///
/// # Parameters
///
/// - `metadata`: Metadata of the file.
///
/// # Returns
///
/// The device and inode numbers of the file.
///
#[cfg(unix)]
fn file_id(metadata: &::std::fs::Metadata) -> (u64, u64) {
    use ::std::os::unix::fs::MetadataExt;
    (metadata.dev(), metadata.ino())
}

///
/// # Description
///
/// HTTP client handler for standalone mode.
///
/// This structure implements the Hyper Service trait to process incoming HTTP requests.
/// It directly drives User VM instances without going through a sandbox cache.
///
pub(crate) struct HttpClient {
    /// Shared standalone state holding configuration and running VMs.
    state: Arc<StandaloneState>,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl super::HttpClient {
    ///
    /// # Description
    ///
    /// Creates a new standalone HTTP client handler.
    ///
    /// # Parameters
    ///
    /// - `state`: Shared standalone state.
    ///
    /// # Returns
    ///
    /// A new HTTP client handler ready to process requests.
    ///
    pub(crate) fn new(state: Arc<StandaloneState>) -> Self {
        Self { state }
    }

    ///
    /// # Description
    ///
    /// Handles a NEW request by directly spawning a User VM with IKC-based I/O channels.
    ///
    /// Channels are created locally and the VM's stdout/stdin are bridged through the
    /// [`StandaloneVmIo`] channels. No system VM, control-plane, or gateway connections are
    /// established. The request fails while a VM runs, and it replaces a VM that exited. If the
    /// request names host endpoints for the standard streams of the guest, they replace the gateway
    /// endpoint: the request opens them before it starts the VM, and fails if it cannot.
    ///
    /// # Parameters
    ///
    /// - `state`: Shared standalone state.
    /// - `message`: NEW message containing program and argument information.
    ///
    /// # Returns
    ///
    /// On success, returns a `NewResponse` containing the assigned User VM ID.
    /// On failure, returns an error describing what went wrong.
    ///
    pub(super) async fn serve_new(
        state: Arc<StandaloneState>,
        message: &message::New,
    ) -> Result<message::NewResponse> {
        trace!("serve_new(): {message:?}");

        let mut guard = state.vm.lock().await;
        if let Some(vm) = guard.as_mut() {
            if vm.is_running() {
                let reason: &str = "a VM is already running in standalone mode";
                error!("serve_new(): {reason}");
                anyhow::bail!(reason);
            }
            // The new VM may use the same gateway endpoint path, or the same host endpoints.
            vm.release_stdio().await;
        }

        let endpoints: Option<StdioEndpoints> = match StdioPaths::of(message) {
            Some(paths) => match StdioEndpoints::open(paths, ENDPOINT_OPEN_TIMEOUT).await {
                Ok(endpoints) => Some(endpoints),
                Err(error) => {
                    error!("serve_new(): {error:#}");
                    return Err(error);
                },
            },
            None => None,
        };

        info!("serve_new(): spawning VM in standalone mode");

        let initrd_args: Option<String> = if message.program_args.is_empty() {
            None
        } else {
            Some(message.program_args.clone())
        };

        let (handle, io): (StandaloneVmHandle, StandaloneVmIo) = StandaloneVmHandle::spawn(
            state.config.kernel_binary_path().to_string(),
            Some(message.program.clone()),
            initrd_args,
            state.config.kernel_args().map(|s| s.to_string()),
            state.config.ramfs_filename().map(|s| s.to_string()),
            state.config.console_file().map(|s| s.to_string()),
            state.config.snapshot_path().map(|s| s.to_string()),
            state.config.host_mounts().to_vec(),
            state.config.denied_paths().to_vec(),
            state.config.networking_mode(),
            state.config.host_filter(),
            state.config.host_ingress(),
            endpoints
                .as_ref()
                .is_some_and(StdioEndpoints::separates_stderr),
            message.terminal,
            #[cfg(feature = "gdb")]
            state.config.gdb_port(),
        );

        // Each VM gets an identifier of its own, so that a request for the VM that this one
        // replaces fails instead of reaching this one.
        let user_vm_id: UserVmIdentifier = guard
            .as_ref()
            .map_or(STANDALONE_VM_ID, |vm| UserVmIdentifier::new(u32::from(vm.id).wrapping_add(1)));

        if let Some(endpoints) = endpoints {
            let relay: EndpointRelay = EndpointRelay::spawn(endpoints, io);
            *guard = Some(StandaloneVm::supervise(user_vm_id, handle, None, Some(relay)));
            return Ok(message::NewResponse {
                user_vm_id,
                gateway_sockaddr: String::new(),
            });
        }

        // Cross-platform gateway endpoint: a single point at which a
        // host-side consumer (typically the containerd shim) connects to
        // exchange guest application stdio.
        //
        //   - Unix    : Unix-domain socket
        //   - Windows : Named pipe (`\\.\pipe\...`)
        //
        // The same `gateway_bridge_task` runs on both OSes; only the
        // binding primitive differs (see `bind_gateway_endpoint`).
        //
        // If the operator did not configure a path via `-gateway-sockaddr`,
        // we fall back to a per-process auto path so legacy consumers
        // (nanvix-bench / nanvix-terminal / integration tests) keep working
        // without any flag.
        let endpoint_path: String = match state.config.gateway_sockaddr() {
            Some(p) => p.to_string(),
            None => default_gateway_path(),
        };
        let (endpoint, gateway_path): (GatewayEndpoint, GatewayEndpointPath) =
            match bind_gateway_endpoint(&endpoint_path).await {
                Ok(bound) => bound,
                Err(e) => {
                    let reason: String =
                        format!("failed to bind gateway endpoint at {endpoint_path}: {e}");
                    error!("serve_new(): {reason}");
                    handle.abort();
                    anyhow::bail!(reason);
                },
            };
        debug!("serve_new(): gateway endpoint bound at {endpoint_path}");
        let gateway_bridge: JoinHandle<()> = tokio::spawn(gateway_bridge_task(endpoint, io));
        let gateway_sockaddr: String = gateway_path.as_str().to_string();

        let gateway: Gateway = Gateway {
            bridge: gateway_bridge,
            _path: gateway_path,
        };
        *guard = Some(StandaloneVm::supervise(user_vm_id, handle, Some(gateway), None));

        Ok(message::NewResponse {
            user_vm_id,
            gateway_sockaddr,
        })
    }

    ///
    /// # Description
    ///
    /// Handles a WAIT request by waiting for the VM to exit, without stopping it.
    ///
    /// Any number of requests may wait for the VM at the same time, and they all get its exit code.
    /// Once the VM exited, a WAIT request gets its exit code at once, until a NEW request replaces
    /// the VM. If the VM relays the standard streams of its guest with host endpoints, the request
    /// also waits for the relay to write the last output of the guest and to close the endpoints.
    ///
    /// # Parameters
    ///
    /// - `state`: Shared standalone state.
    /// - `message`: WAIT message containing the User VM identifier to wait for.
    ///
    /// # Returns
    ///
    /// On success, returns the VM's exit code. On failure, returns an error if no VM was started,
    /// if the identifier is not the one of the VM, or if the supervisor of the VM stopped without
    /// reporting its exit code.
    ///
    pub(super) async fn serve_wait(
        state: Arc<StandaloneState>,
        message: &message::Wait,
    ) -> Result<message::WaitResponse> {
        let (exit_code, _, _) = Self::vm_of(&state, message.user_vm_id).await?;
        let exit_code: i32 = Self::wait_for_exit(exit_code).await?.code;
        let relay_stopped: Option<watch::Receiver<()>> = match state.vm.lock().await.as_ref() {
            Some(vm) if vm.id == message.user_vm_id => {
                vm.endpoints.as_ref().map(|relay| relay.stopped.clone())
            },
            _ => None,
        };
        if let Some(mut stopped) = relay_stopped {
            // Nothing is sent through the channel, which only closes, once the relay stops.
            let _ = stopped.changed().await;
        }
        debug!("serve_wait(): VM exited (exit_code={exit_code})");
        Ok(message::WaitResponse { exit_code })
    }

    ///
    /// # Description
    ///
    /// Handles a KILL request. A request that names `SIGKILL`, or no signal, stops the VM at once,
    /// through the shutdown path of its orchestrator, waits for the VM to exit, and releases its
    /// gateway endpoint, which removes its gateway socket before the exit code is returned, or its
    /// endpoint relay, which drops the output that its host endpoints did not get yet. A
    /// request that names any other signal delivers it to the initial process of the guest, which
    /// may handle it, and returns once the guest acknowledges it, without an exit code: the guest
    /// keeps running, and so does its gateway endpoint.
    ///
    /// A VM that a KILL request stops exits with 128 + the signal of the request, which every
    /// request that waits for the VM gets. A VM that already exited keeps its own exit code, and a
    /// KILL request for it returns that code and releases its gateway endpoint, whatever its signal.
    /// A VM that does not stop in time is aborted (see [`report_exit_code`]), and KILL requests for
    /// it fail. The exit code of the VM is kept, so that later WAIT and KILL requests get it as
    /// well, until a NEW request replaces the VM.
    ///
    /// # Parameters
    ///
    /// - `state`: Shared standalone state.
    /// - `message`: KILL message containing the User VM identifier to terminate, and the signal.
    ///
    /// # Returns
    ///
    /// On success, returns the VM's exit code, or no exit code once the guest acknowledged a
    /// delivered signal. On failure, returns an error if the signal is not valid, if no VM was
    /// started, if the identifier is not the one of the VM, if the supervisor of the VM stopped
    /// without reporting its exit code, if the VM did not stop in time, or if the guest failed to
    /// deliver the signal or did not acknowledge it in time.
    ///
    pub(super) async fn serve_kill(
        state: Arc<StandaloneState>,
        message: &message::Kill,
    ) -> Result<message::KillResponse> {
        let killed_exit_code: i32 = killed_exit_code(message.signal)
            .ok_or_else(|| anyhow::anyhow!("invalid signal {:?}", message.signal))?;
        let (exit_code_rx, kills, controller) = Self::vm_of(&state, message.user_vm_id).await?;
        let exit_code: i32 = match message
            .signal
            .filter(|signal| *signal != DEFAULT_KILL_SIGNAL)
        {
            Some(signal) => {
                let exited: watch::Receiver<Option<VmExit>> = exit_code_rx.clone();
                if Self::signal_vm(exited, &controller, signal, KILL_SIGNAL_TIMEOUT).await? {
                    debug!("serve_kill(): guest acknowledged signal {signal}");
                    return Ok(message::KillResponse { exit_code: None });
                }
                // The VM exited, or exits, as its initial process terminated.
                Self::exit_within(exit_code_rx.clone(), KILL_STOP_TIMEOUT).await?
            },
            None => {
                Self::kill_vm(exit_code_rx.clone(), kills, killed_exit_code, KILL_STOP_TIMEOUT)
                    .await?
            },
        };

        // Release the gateway endpoint of the VM, unless a NEW request replaced the VM meanwhile,
        // which released it.
        let mut guard = state.vm.lock().await;
        if let Some(vm) = guard.as_mut() {
            if vm.exit_code.same_channel(&exit_code_rx) {
                vm.release_stdio().await;
            }
        }
        drop(guard);

        debug!("serve_kill(): VM exited (exit_code={exit_code})");
        Ok(message::KillResponse {
            exit_code: Some(exit_code),
        })
    }

    ///
    /// # Description
    ///
    /// Delivers a signal to the initial process of the guest of a VM that runs, and waits for the
    /// guest to acknowledge it.
    ///
    /// # Parameters
    ///
    /// - `exit_code`: Channel through which the supervisor of the VM reports its exit.
    /// - `controller`: Controller of the VM.
    /// - `signal`: Signal to deliver.
    /// - `acknowledgment_timeout`: Maximum time to wait for the acknowledgment of the guest.
    ///
    /// # Returns
    ///
    /// On success, returns `true` once the guest acknowledged the signal, or `false` if the VM
    /// exited, or exits, as its initial process terminated, or if the request cannot be sent. On
    /// failure, returns an error if the guest failed to deliver the signal, or did not acknowledge
    /// it in time.
    ///
    async fn signal_vm(
        exit_code: watch::Receiver<Option<VmExit>>,
        controller: &StandaloneVmController,
        signal: u32,
        acknowledgment_timeout: Duration,
    ) -> Result<bool> {
        if exit_code.borrow().is_some() {
            return Ok(false);
        }
        // The request cannot be sent once the guest stopped. A guest whose input is full does not
        // read it either: the caller then waits for its exit in vain, and fails.
        let Some(acknowledged) = controller.deliver_signal(signal) else {
            return Ok(false);
        };
        let acknowledgment: Option<SignalAcknowledgment> =
            match timeout(acknowledgment_timeout, async {
                tokio::select! {
                    // The channel closes without an acknowledgment once the guest stops.
                    acknowledgment = acknowledged => acknowledgment.ok(),
                    _ = Self::wait_for_exit(exit_code) => None,
                }
            })
            .await
            {
                Ok(acknowledgment) => acknowledgment,
                Err(_) => {
                    let reason: String = format!(
                        "guest did not acknowledge signal {signal} within \
                         {acknowledgment_timeout:?}"
                    );
                    error!("signal_vm(): {reason}");
                    return Err(anyhow::anyhow!(reason));
                },
            };
        match acknowledgment {
            Some(SignalAcknowledgment::Delivered) => Ok(true),
            Some(SignalAcknowledgment::NoInitialProcess) | None => Ok(false),
            Some(SignalAcknowledgment::Failed(error)) => {
                let reason: String =
                    format!("guest failed to deliver signal {signal} (error={error:?})");
                error!("signal_vm(): {reason}");
                Err(anyhow::anyhow!(reason))
            },
        }
    }

    ///
    /// # Description
    ///
    /// Waits for a VM that exits on its own, without stopping it.
    ///
    /// # Parameters
    ///
    /// - `exit_code`: Channel through which the supervisor of the VM reports its exit.
    /// - `exit_timeout`: Maximum time to wait for the VM to exit.
    ///
    /// # Returns
    ///
    /// On success, returns the exit code of the VM. On failure, returns an error if the supervisor
    /// of the VM stopped without reporting its exit code, if the VM did not exit in time, or if the
    /// supervisor aborted it, as for [`Self::kill_vm`].
    ///
    async fn exit_within(
        exit_code: watch::Receiver<Option<VmExit>>,
        exit_timeout: Duration,
    ) -> Result<i32> {
        match timeout(exit_timeout, Self::wait_for_exit(exit_code)).await {
            Ok(exit) => {
                let exit: VmExit = exit?;
                if exit.aborted {
                    let reason: &str =
                        "VM did not stop in time after a KILL request, so it was aborted";
                    error!("exit_within(): {reason}");
                    return Err(anyhow::anyhow!(reason));
                }
                Ok(exit.code)
            },
            Err(_) => {
                let reason: String = format!("VM did not exit within {exit_timeout:?}");
                error!("exit_within(): {reason}");
                Err(anyhow::anyhow!(reason))
            },
        }
    }

    ///
    /// # Description
    ///
    /// Asks the supervisor of a VM to stop it, and waits for the VM to exit.
    ///
    /// # Parameters
    ///
    /// - `exit_code`: Channel through which the supervisor of the VM reports its exit.
    /// - `kills`: Queue through which the supervisor of the VM is asked to stop it.
    /// - `killed_exit_code`: Exit code to report if this request stops the VM.
    /// - `stop_timeout`: Maximum time to wait for the VM to exit.
    ///
    /// # Returns
    ///
    /// On success, returns the exit code of the VM. On failure, returns an error if the supervisor
    /// of the VM stopped without reporting its exit code, or if the VM did not exit in time, or was
    /// aborted for that.
    ///
    async fn kill_vm(
        exit_code: watch::Receiver<Option<VmExit>>,
        kills: mpsc::Sender<i32>,
        killed_exit_code: i32,
        stop_timeout: Duration,
    ) -> Result<i32> {
        // The queue of the supervisor is full if another KILL request asked it to stop the VM, and
        // it is closed once the VM exited.
        let _ = kills.try_send(killed_exit_code);
        let exit: Option<VmExit> = timeout(stop_timeout, Self::wait_for_exit(exit_code))
            .await
            .ok()
            .transpose()?;
        match exit {
            Some(exit) if !exit.aborted => Ok(exit.code),
            _ => {
                let reason: String =
                    format!("VM did not stop within {stop_timeout:?}, so it is aborted");
                error!("kill_vm(): {reason}");
                Err(anyhow::anyhow!(reason))
            },
        }
    }

    ///
    /// # Description
    ///
    /// Returns the channel through which the supervisor of the VM reports its exit code, the queue
    /// through which it is asked to stop the VM, and the controller of the VM.
    ///
    /// # Parameters
    ///
    /// - `state`: Shared standalone state.
    /// - `user_vm_id`: Identifier of the VM, as a NEW request returned it.
    ///
    /// # Returns
    ///
    /// On success, returns the channel, queue, and controller of the VM. On failure, returns an
    /// error if no VM was started, or if `user_vm_id` is not the identifier of the VM, as for a VM
    /// that another one replaced.
    ///
    async fn vm_of(
        state: &StandaloneState,
        user_vm_id: UserVmIdentifier,
    ) -> Result<(watch::Receiver<Option<VmExit>>, mpsc::Sender<i32>, StandaloneVmController)> {
        match state.vm.lock().await.as_ref() {
            Some(vm) if vm.id == user_vm_id => {
                Ok((vm.exit_code.clone(), vm.kills.clone(), vm.controller.clone()))
            },
            _ => {
                let reason: String = format!("no VM {user_vm_id} in standalone mode");
                error!("vm_of(): {reason}");
                Err(anyhow::anyhow!(reason))
            },
        }
    }

    ///
    /// # Description
    ///
    /// Waits for the supervisor of a VM to report its exit.
    ///
    /// # Parameters
    ///
    /// - `exit_code`: Channel through which the supervisor of the VM reports its exit.
    ///
    /// # Returns
    ///
    /// On success, returns the exit of the VM. On failure, returns an error if the supervisor
    /// stopped without reporting it.
    ///
    async fn wait_for_exit(mut exit_code: watch::Receiver<Option<VmExit>>) -> Result<VmExit> {
        let reported: Option<VmExit> = match exit_code.wait_for(Option::is_some).await {
            Ok(reported) => *reported,
            Err(_) => None,
        };
        reported.ok_or_else(|| {
            let reason: &str = "the supervisor of the VM stopped without reporting its exit code";
            error!("wait_for_exit(): {reason}");
            anyhow::anyhow!(reason)
        })
    }
}

impl Service<Request<Incoming>> for HttpClient {
    type Response = Response<Full<Bytes>>;
    type Error = hyper::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn call(&self, request: Request<Incoming>) -> Self::Future {
        let state: Arc<StandaloneState> = self.state.clone();
        let future = async move {
            if Self::is_ready_request(&request) {
                return Ok(Self::ready_response());
            }

            // Get the request headers before consuming the body.
            let message_type: MessageType = match request
                .headers()
                .get(HTTP_HEADER_MESSAGE_TYPE)
                .and_then(|val| val.to_str().ok())
                .and_then(|s| s.parse::<MessageType>().ok())
            {
                Some(message_type) => message_type,
                None => {
                    let message: String =
                        format!("{} is a mandatory header", HTTP_HEADER_MESSAGE_TYPE);
                    error!("{message}");
                    return Ok(Self::error_response(
                        StatusCode::BAD_REQUEST,
                        ErrorCode::MissingMessageType,
                        message,
                    ));
                },
            };

            let body: Bytes = match request.collect().await {
                Ok(body) => body.to_bytes(),
                Err(_) => {
                    let reason: String = "failed to read body".to_string();
                    error!("{reason}");
                    return Ok(Self::error_response(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        ErrorCode::BodyReadFailed,
                        reason,
                    ));
                },
            };

            // Deserialize the request body and route to the corresponding function.
            let message_response: message::MessageResponse = match message_type {
                MessageType::New => {
                    debug!("deserializing NEW message with body: {body:?}");
                    let msg: message::New = match serde_json::from_slice(&body) {
                        Ok(msg) => msg,
                        Err(_) => {
                            let reason: String =
                                format!("failed to deserialize NEW message: {body:?}");
                            error!("{reason}");
                            return Ok(Self::error_response(
                                StatusCode::BAD_REQUEST,
                                ErrorCode::InvalidNewPayload,
                                reason,
                            ));
                        },
                    };

                    match Self::serve_new(state, &msg).await {
                        Ok(response) => message::MessageResponse::New(response),
                        Err(error) => {
                            // The reply names the cause of the failure too, such as why an
                            // endpoint did not open.
                            let reason: String =
                                format!("failed to process NEW request: {error:#}");
                            error!("{reason}");
                            return Ok(Self::error_response(
                                StatusCode::INTERNAL_SERVER_ERROR,
                                ErrorCode::NewRequestFailed,
                                reason,
                            ));
                        },
                    }
                },
                MessageType::Wait => {
                    let msg: message::Wait = match serde_json::from_slice(&body) {
                        Ok(msg) => msg,
                        Err(e) => {
                            let reason: String = format!(
                                "failed to deserialize WAIT message (error={e:?}): {body:?}"
                            );
                            error!("{reason}");
                            return Ok(Self::error_response(
                                StatusCode::BAD_REQUEST,
                                ErrorCode::InvalidWaitPayload,
                                reason,
                            ));
                        },
                    };

                    debug!("serving WAIT message:");
                    debug!("- user vm id: {}", msg.user_vm_id);

                    match Self::serve_wait(state, &msg).await {
                        Ok(response) => message::MessageResponse::Wait(response),
                        Err(error) => {
                            let reason: String = format!("failed to process WAIT request: {error}");
                            error!("{reason}");
                            return Ok(Self::error_response(
                                StatusCode::INTERNAL_SERVER_ERROR,
                                ErrorCode::WaitRequestFailed,
                                reason,
                            ));
                        },
                    }
                },
                MessageType::Kill => {
                    let msg: message::Kill = match serde_json::from_slice(&body) {
                        Ok(msg) => msg,
                        Err(e) => {
                            let reason: String = format!(
                                "failed to deserialize KILL message (error={e:?}): {body:?}"
                            );
                            error!("{reason}");
                            return Ok(Self::error_response(
                                StatusCode::BAD_REQUEST,
                                ErrorCode::InvalidKillPayload,
                                reason,
                            ));
                        },
                    };
                    if killed_exit_code(msg.signal).is_none() {
                        let reason: String = format!(
                            "invalid signal in KILL message (signal={:?}, expected 1 to \
                             {MAX_KILL_SIGNAL})",
                            msg.signal
                        );
                        error!("{reason}");
                        return Ok(Self::error_response(
                            StatusCode::BAD_REQUEST,
                            ErrorCode::InvalidKillPayload,
                            reason,
                        ));
                    }

                    debug!("serving KILL message:");
                    debug!("- user vm id: {}", msg.user_vm_id);
                    debug!("- signal: {:?}", msg.signal);

                    match Self::serve_kill(state, &msg).await {
                        Ok(response) => message::MessageResponse::Kill(response),
                        Err(error) => {
                            let reason: String = format!("failed to process KILL request: {error}");
                            error!("{reason}");
                            return Ok(Self::error_response(
                                StatusCode::INTERNAL_SERVER_ERROR,
                                ErrorCode::KillRequestFailed,
                                reason,
                            ));
                        },
                    }
                },
            };

            Ok(Self::json_response(StatusCode::OK, &message_response))
        };
        Box::pin(future)
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Supervises a VM: stops it when a KILL request asks to, waits for it to exit, and then reports
/// its exit code.
///
/// The supervisor asks the VM to stop once at most, for the first KILL request. Its orchestrator
/// acknowledges the request before it stops the VM, and only while the VM runs: a VM that did not
/// acknowledge it exited on its own, so it keeps its own exit code. If the VM does not exit within
/// `stop_timeout` of the first KILL request, the supervisor aborts it, even if no request waits for
/// it anymore.
///
/// # Parameters
///
/// - `wait`: Waits for the VM to exit, and returns the exit status of its guest, which counts even
///   if the VM did not shut down cleanly (see [`UncleanShutdown`]).
/// - `stop`: Asks the VM to stop, and returns the channel of the acknowledgment, if any (see
///   [`StandaloneVmController::request_stop`]).
/// - `abort`: Aborts the VM, which then fails (see [`StandaloneVmController::abort`]).
/// - `stop_timeout`: Time that the VM has to exit once a KILL request asked it to stop.
/// - `kills`: Requests to stop the VM, each with the exit code to report if it stops the VM.
/// - `exit_code`: Channel through which the exit of the VM is reported: the exit code of the KILL
///   request that stopped the VM, the exit status of the guest, or [`VM_FAILURE_EXIT_CODE`] if the
///   VM failed, and whether the supervisor aborted the VM.
///
async fn report_exit_code(
    wait: impl Future<Output = Result<u16>>,
    stop: impl Fn() -> Option<oneshot::Receiver<()>>,
    abort: impl Fn(),
    stop_timeout: Duration,
    mut kills: mpsc::Receiver<i32>,
    exit_code: watch::Sender<Option<VmExit>>,
) {
    ::tokio::pin!(wait);
    // Request to stop the VM, with the exit code to report if the orchestrator acknowledges it.
    let mut stop_request: Option<(i32, oneshot::Receiver<()>)> = None;
    // Time at which the VM is aborted, from the first KILL request on, and whether it was aborted.
    let mut abort_deadline: Option<Instant> = None;
    let mut aborted: bool = false;
    let result: Result<u16> = loop {
        tokio::select! {
            result = &mut wait => break UncleanShutdown::tolerate(result),
            Some(code) = kills.recv(), if stop_request.is_none() => {
                stop_request = stop().map(|acknowledged| (code, acknowledged));
                abort_deadline.get_or_insert_with(|| Instant::now() + stop_timeout);
            },
            () = sleep_until(abort_deadline.unwrap_or_else(Instant::now)),
                if abort_deadline.is_some() && !aborted =>
            {
                warn!("report_exit_code(): VM did not stop within {stop_timeout:?}, aborting it");
                abort();
                aborted = true;
            },
        }
    };
    let killed_exit_code: Option<i32> = stop_request
        .and_then(|(code, mut acknowledged)| acknowledged.try_recv().ok().map(|()| code));
    // An abort that took effect makes the wait fail: a VM that exited meanwhile confirmed it.
    let aborted: bool = aborted && result.is_err();
    let code: i32 = match (killed_exit_code, result) {
        (Some(code), Ok(_)) => {
            info!("report_exit_code(): VM stopped (exit_code={code})");
            code
        },
        (None, Ok(exit_status)) => {
            debug!("report_exit_code(): VM exited (exit_status={exit_status})");
            i32::from(exit_status)
        },
        (_, Err(error)) => {
            error!("report_exit_code(): VM failed (error={error:?})");
            VM_FAILURE_EXIT_CODE
        },
    };
    exit_code.send_replace(Some(VmExit { code, aborted }));
}

///
/// # Description
///
/// Returns the exit code of a VM that a KILL request naming a given signal stops.
///
/// # Parameters
///
/// - `signal`: Signal that the KILL request names, if any.
///
/// # Returns
///
/// 128 + the signal, or 128 + [`DEFAULT_KILL_SIGNAL`] if the request names none, or `None` if the
/// signal is not between 1 and [`MAX_KILL_SIGNAL`].
///
fn killed_exit_code(signal: Option<u32>) -> Option<i32> {
    let signal: u32 = signal.unwrap_or(DEFAULT_KILL_SIGNAL);
    if !(1..=MAX_KILL_SIGNAL).contains(&signal) {
        return None;
    }
    i32::try_from(signal)
        .ok()
        .map(|signal| KILLED_EXIT_CODE_BASE + signal)
}

/// Size of the I/O buffer used by the gateway bridge for reads from the
/// connected consumer on Unix, where the input direction is a raw byte stream.
#[cfg(unix)]
const GATEWAY_BRIDGE_BUFFER_SIZE: usize = 4096;

/// Number of bytes in the length prefix that frames each Windows gateway-input record.
///
/// See [`forward_consumer_input`] for the framing rationale: it emulates the UDS half-close
/// that Windows named pipes lack so the guest still observes an isolated stdin EOF.
#[cfg(windows)]
const GATEWAY_INPUT_FRAME_HEADER_LEN: usize = ::std::mem::size_of::<u32>();

/// Maximum payload size (in bytes) accepted for a single Windows gateway-input record.
///
/// The length prefix is attacker-controlled, so it is capped to bound the per-record allocation
/// and prevent a malformed or malicious consumer from requesting an enormous frame (DoS). A frame
/// exceeding this limit aborts the input relay.
#[cfg(windows)]
const GATEWAY_INPUT_FRAME_MAX_PAYLOAD_LEN: usize = 1 << 20;

///
/// # Description
///
/// Cross-platform listening primitive for the gateway endpoint. The
/// path determines the protocol: a `\\.\pipe\...` path on Windows yields
/// a named pipe server, any other path on Unix yields a UDS listener.
///
/// Wrapped in an enum so [`gateway_bridge_task`] is a single async
/// function on both OSes; only the accept step differs.
///
enum GatewayEndpoint {
    #[cfg(unix)]
    Unix(UnixListener),
    #[cfg(windows)]
    Pipe { server: NamedPipeServer },
}

#[cfg(unix)]
fn default_gateway_path() -> String {
    format!("/tmp/nvx-standalone-gw-{}.sock", std::process::id())
}

#[cfg(windows)]
fn default_gateway_path() -> String {
    format!(r"\\.\pipe\nanvix-standalone-gw-{}", std::process::id())
}

#[cfg(unix)]
async fn bind_gateway_endpoint(
    path: &str,
) -> ::anyhow::Result<(GatewayEndpoint, GatewayEndpointPath)> {
    // Ensure parent directory exists (operator-supplied paths may point
    // into a per-sandbox state dir that we created earlier). Propagate
    // any failure here so the operator sees the real cause instead of a
    // misleading bind error downstream.
    if let Some(parent) = ::std::path::Path::new(path).parent() {
        if !parent.as_os_str().is_empty() {
            ::std::fs::create_dir_all(parent).with_context(|| {
                format!(
                    "failed to create parent directory {} for gateway socket {path}",
                    parent.display()
                )
            })?;
        }
    }
    // Pre-bind cleanup: a stale socket file from a prior run is fine to
    // remove, but any other removal failure (e.g. EACCES, EISDIR) must
    // surface to the caller instead of being masked by the bind error.
    match ::std::fs::remove_file(path) {
        Ok(()) => {},
        Err(e) if e.kind() == ::std::io::ErrorKind::NotFound => {},
        Err(e) => {
            return Err(e)
                .with_context(|| format!("failed to remove stale gateway socket at {path}"));
        },
    }
    let listener = UnixListener::bind(path)?;
    // The socket file exists from now on, so take ownership of it right
    // away: if any of the remaining steps fails, dropping the path removes
    // the file instead of leaking it.
    let gateway_path: GatewayEndpointPath = GatewayEndpointPath::new(path)?;
    // Restrict the gateway socket to the owning user. Without this the socket
    // inherits the process umask (typically 0755 / 0775) and any local user can
    // connect to the guest's stdin/stdout. This is in addition to per-sandbox
    // path isolation provided by the caller.
    {
        use ::std::os::unix::fs::PermissionsExt;
        let mut perms = ::std::fs::metadata(path)?.permissions();
        perms.set_mode(0o600);
        ::std::fs::set_permissions(path, perms)?;
    }
    Ok((GatewayEndpoint::Unix(listener), gateway_path))
}

#[cfg(windows)]
async fn bind_gateway_endpoint(
    path: &str,
) -> ::anyhow::Result<(GatewayEndpoint, GatewayEndpointPath)> {
    let server = ServerOptions::new()
        .first_pipe_instance(true)
        .create(path)?;
    Ok((GatewayEndpoint::Pipe { server }, GatewayEndpointPath::new(path)?))
}

///
/// # Description
///
/// Bridges the gateway endpoint with the guest's IKC-based I/O
/// channels. Accepts exactly one connection (the containerd shim, or a
/// test harness), then runs a bidirectional relay:
/// - Connection reads → guest stdin (via `input_tx`)
/// - Guest stdout/stderr (via `output_rx`) → connection writes
///
/// The task exits when either the connection or the guest I/O channel
/// closes. The implementation is identical on Unix and Windows; only the
/// accept primitive differs (UDS accept vs named pipe connect).
///
async fn gateway_bridge_task(endpoint: GatewayEndpoint, io: StandaloneVmIo) {
    let StandaloneVmIo {
        output_rx,
        input_tx,
        ..
    } = io;

    // Accept exactly one connection. On Unix this is a UDS accept; on
    // Windows we await the client connect on the pre-created pipe server.
    match endpoint {
        #[cfg(unix)]
        GatewayEndpoint::Unix(listener) => {
            let stream = match listener.accept().await {
                Ok((stream, _addr)) => {
                    debug!("gateway_bridge_task(): accepted UDS connection");
                    stream
                },
                Err(e) => {
                    error!("gateway_bridge_task(): failed to accept UDS connection: {e}");
                    return;
                },
            };
            let (reader, writer) = stream.into_split();
            run_bridge(reader, writer, output_rx, input_tx).await;
        },
        #[cfg(windows)]
        GatewayEndpoint::Pipe { server } => {
            if let Err(e) = server.connect().await {
                error!("gateway_bridge_task(): named pipe connect failed: {e}");
                // Drain output_rx so the guest doesn't see write() = -1.
                let mut output_rx = output_rx;
                while output_rx.recv().await.is_some() {}
                drop(input_tx);
                return;
            }
            debug!("gateway_bridge_task(): named pipe client connected");
            let (reader, writer) = tokio::io::split(server);
            run_bridge(reader, writer, output_rx, input_tx).await;
        },
    }

    debug!("gateway_bridge_task(): bridge closed");
}

/// Generic bidirectional pump used by both the Unix and Windows accept
/// paths. Input records from `reader` go to `input_tx` (guest stdin);
/// writes to `writer` come from `output_rx` (guest stdout/stderr).
///
/// The input direction is decoded by [`forward_consumer_input`], whose wire
/// format differs per platform: a raw byte stream on Unix (EOF is the UDS
/// half-close) and a length-prefixed framing on Windows (EOF is an in-band
/// zero-length record, since named pipes have no half-close primitive).
///
/// Both directions run within this future, so that cancelling it, as aborting
/// the gateway bridge does, drops both halves of the connection at once: on
/// Windows, the named pipe is then closed, so that another one can be created
/// at the same path.
async fn run_bridge<R, W>(
    reader: R,
    mut writer: W,
    mut output_rx: ::tokio::sync::mpsc::Receiver<Vec<u8>>,
    input_tx: ::tokio::sync::mpsc::Sender<Vec<u8>>,
) where
    R: ::tokio::io::AsyncRead + Unpin + Send + 'static,
    W: ::tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    // Read from the connection and forward to guest stdin, concurrently with the
    // output direction below.
    let input = forward_consumer_input(reader, input_tx);

    // Forward guest output to the connection. Once the guest output channel
    // closes, shut down the connection write half so the consumer sees EOF.
    let output = async {
        while let Some(data) = output_rx.recv().await {
            if let Err(e) = writer.write_all(&data).await {
                trace!("gateway_bridge_task(): write error: {e}");
                break;
            }
        }
        let _ = writer.shutdown().await;
    };

    // The input direction may end first, once the consumer finished writing
    // stdin, but the output direction goes on until it ends, which unwinds the
    // input relay.
    ::tokio::pin!(input, output);
    ::tokio::select! {
        () = &mut output => {},
        () = &mut input => output.await,
    }
}

/// Forwards consumer input to the guest's stdin channel on Unix, where the
/// gateway input direction is a raw byte stream. A zero-length read is the
/// transport EOF (a UDS `shutdown(SHUT_WR)` half-close); returning from this
/// function drops `input_tx`, which delivers EOF to the guest's stdin.
#[cfg(unix)]
async fn forward_consumer_input<R>(mut reader: R, input_tx: ::tokio::sync::mpsc::Sender<Vec<u8>>)
where
    R: ::tokio::io::AsyncRead + Unpin + Send + 'static,
{
    let mut buffer: [u8; GATEWAY_BRIDGE_BUFFER_SIZE] = [0u8; GATEWAY_BRIDGE_BUFFER_SIZE];
    loop {
        match reader.read(&mut buffer).await {
            Ok(0) => break,
            Ok(n) => {
                if input_tx.send(buffer[..n].to_vec()).await.is_err() {
                    break;
                }
            },
            Err(e) => {
                trace!("gateway_bridge_task(): read error: {e}");
                break;
            },
        }
    }
}

/// Forwards consumer input to the guest's stdin channel on Windows, where the
/// gateway input direction is framed to emulate the UDS half-close that named
/// pipes lack.
///
/// Each record is a little-endian `u32` length followed by that many payload
/// bytes; a zero-length record is the in-band EOF marker. Decoding stops at the
/// EOF record (or when the pipe closes), and returning from this function drops
/// `input_tx`, which delivers EOF to the guest's stdin while the output
/// direction stays open. Because the records share the pipe's FIFO with the
/// preceding data, every stdin byte is guaranteed to reach the guest before the
/// EOF is observed — there is no data/control race.
#[cfg(windows)]
async fn forward_consumer_input<R>(mut reader: R, input_tx: ::tokio::sync::mpsc::Sender<Vec<u8>>)
where
    R: ::tokio::io::AsyncRead + Unpin + Send + 'static,
{
    loop {
        let mut header: [u8; GATEWAY_INPUT_FRAME_HEADER_LEN] =
            [0u8; GATEWAY_INPUT_FRAME_HEADER_LEN];
        if let Err(e) = reader.read_exact(&mut header).await {
            // A clean pipe close before the next record boundary is the consumer going away;
            // anything else is logged for diagnostics. Either way the guest's stdin is closed.
            if e.kind() != ::std::io::ErrorKind::UnexpectedEof {
                trace!("gateway_bridge_task(): input header read error: {e}");
            }
            break;
        }
        let payload_len: usize = u32::from_le_bytes(header) as usize;
        if payload_len == 0 {
            // In-band EOF record: the consumer finished writing stdin.
            break;
        }
        if payload_len > GATEWAY_INPUT_FRAME_MAX_PAYLOAD_LEN {
            // The length prefix is attacker-controlled; reject oversized frames to bound the
            // allocation below and avoid a memory-exhaustion DoS.
            trace!(
                "gateway_bridge_task(): input frame too large ({} > {} bytes), aborting relay",
                payload_len,
                GATEWAY_INPUT_FRAME_MAX_PAYLOAD_LEN
            );
            break;
        }
        let mut payload: Vec<u8> = vec![0u8; payload_len];
        if let Err(e) = reader.read_exact(&mut payload).await {
            trace!("gateway_bridge_task(): input payload read error: {e}");
            break;
        }
        if input_tx.send(payload).await.is_err() {
            break;
        }
    }
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(all(test, unix))]
mod tests;
