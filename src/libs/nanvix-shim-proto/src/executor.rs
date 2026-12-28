// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Configuration
//==================================================================================================

#![allow(clippy::needless_return)]

//==================================================================================================
// Imports
//==================================================================================================

use std::{
    future::Future,
    io::{
        Read,
        Write,
    },
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

use crate::{
    args::ShimArgs,
    sandbox_service::NanvixSandboxService,
    sys,
    task_service::NanvixTaskService,
};
use containerd_shim_protos::{
    sandbox_async,
    shim_async,
    ttrpc::{
        self,
        asynchronous::transport::Listener,
    },
    types::introspection::{
        RuntimeInfo,
        RuntimeVersion,
    },
};
use nanvix_shim_core::runtime::WorkloadRuntime;
use protobuf::{
    well_known_types::any::Any,
    Message,
};
use tokio::sync::Notify;

//==================================================================================================
// Constants
//==================================================================================================

/// Name under which containerd knows the runtime of the shim (`ctr run --runtime`).
const RUNTIME_NAME: &str = "io.containerd.nanvix.v1";

/// Time for which the shim, once a signal asks it to exit, waits for the task that is left to be
/// stopped (see [`NanvixTaskService::terminate`], which cancels the preparation of a task in
/// progress first). The shim then exits anyway, so that a wedged runtime (for example, one whose
/// cleanup hangs) cannot keep it alive.
const TERMINATE_TIMEOUT: Duration = Duration::from_secs(10);

/// What the server that the `start` action spawns writes to its standard output once it listens,
/// before it closes it. `start` reads that output to its end, and tells from it whether the server
/// listens or exited.
const SERVER_READY: &[u8] = b"ready\n";

//==================================================================================================
// Types
//==================================================================================================

/// The shim executor handles the shimv2 binary protocol commands.
pub struct ShimExecutor {
    /// Command-line arguments passed to the shim.
    pub args: ShimArgs,
    /// Standalone workload execution implementation.
    pub runtime: Arc<dyn WorkloadRuntime>,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl ShimExecutor {
    /// Create a new shim executor.
    pub fn new(args: ShimArgs, runtime: Arc<dyn WorkloadRuntime>) -> Self {
        Self { args, runtime }
    }

    /// Compute a deterministic socket/pipe address from namespace + id.
    fn socket_address(&self, id: &str) -> String {
        sys::socket_address(&self.args.address, &self.args.namespace, id)
    }

    /// Handle the `start` command: spawn the shim server (this executable, with the `run` action),
    /// and once it listens, reply with its bootstrap parameters.
    ///
    /// # Errors
    ///
    /// Fails if the server cannot be spawned, or if it exits before it listens.
    pub fn start(&mut self) -> anyhow::Result<()> {
        log::info!("[{}] shim start", self.args.id);

        let address: String = self.socket_address(&self.args.id);

        // Fork: re-exec ourselves with the "run" action.
        // The child will create the socket/pipe and start the ttrpc server.
        let self_exe: PathBuf = std::env::current_exe()?;
        let cwd: PathBuf = std::env::current_dir()?;

        let mut cmd = std::process::Command::new(&self_exe);
        cmd.current_dir(&cwd)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .arg("-namespace")
            .arg(&self.args.namespace)
            .arg("-id")
            .arg(&self.args.id)
            .arg("-address")
            .arg(&self.args.address)
            .arg("-publish-binary")
            .arg(&self.args.publish_binary)
            .arg("-socket")
            .arg(&address);

        if self.args.debug {
            cmd.arg("-debug");
        }

        // The child outlives this process, so it must not hold open the output of this process,
        // which containerd reads to its end.
        sys::disinherit_stdio();
        let mut child = cmd.spawn()?;
        let pid: u32 = child.id();

        // Wait for the child to listen: it then writes SERVER_READY to its standard output, and
        // closes it (see signal_ready()).
        let mut ready: Vec<u8> = Vec::new();
        if let Some(mut stdout) = child.stdout.take() {
            stdout.read_to_end(&mut ready)?;
        }

        // The pipe also closes when the child exits before it listens. Report why, instead of an
        // address on which nothing listens.
        if ready != SERVER_READY {
            let status: std::process::ExitStatus = child.wait()?;
            let mut errors: String = String::new();
            if let Some(mut stderr) = child.stderr.take() {
                stderr.read_to_string(&mut errors).ok();
            }
            anyhow::bail!("shim server exited ({status}) before listening: {}", errors.trim());
        }

        // Write PID file and address file in the bundle directory.
        let bundle: PathBuf = if self.args.bundle.is_empty() {
            cwd.clone()
        } else {
            PathBuf::from(&self.args.bundle)
        };
        std::fs::write(bundle.join("shim.pid"), pid.to_string())?;
        std::fs::write(bundle.join("address"), &address)?;

        // Reply to containerd with the bootstrap parameters.
        std::io::stdout().write_all(start_response(&address).as_bytes())?;
        std::io::stdout().flush()?;

        Ok(())
    }

    /// Handle the `delete` command: clean up resources, write exit info to stdout.
    pub async fn delete(&mut self) -> anyhow::Result<()> {
        log::info!("[{}] shim delete", self.args.id);

        // Remove the socket of the server, if it left it behind.
        sys::remove_socket(&self.socket_address(&self.args.id));

        // Build and write a DeleteResponse protobuf to stdout.
        let mut resp = containerd_shim_protos::api::DeleteResponse::new();
        resp.exit_status = 128 + 9; // SIGKILL
        let mut ts = protobuf::well_known_types::timestamp::Timestamp::new();
        ts.seconds = chrono::Utc::now().timestamp();
        resp.exited_at = Some(ts).into();

        let bytes: Vec<u8> = resp.write_to_bytes()?;
        std::io::stdout().write_all(&bytes)?;
        std::io::stdout().flush()?;

        Ok(())
    }

    /// Handle the `run` command: serve the Task and Sandbox services over ttrpc until a `Shutdown`
    /// request finds no task left, or until SIGINT or SIGTERM (Ctrl+C on Windows). Then shut the
    /// server down and remove its socket.
    ///
    /// On a signal, the shim first stops the task that is left, if any, as `Delete` does (see
    /// [`NanvixTaskService::terminate`]), waiting for at most `TERMINATE_TIMEOUT`.
    pub async fn run(&mut self) -> anyhow::Result<()> {
        log::info!("[{}] shim run — starting ttrpc server", self.args.id);

        // Listen for signals before serving, so that a signal cannot kill the shim before it
        // removes its socket.
        let mut signals: sys::ExitSignals = sys::ExitSignals::new()?;

        self.serve(signal_ready, signals.recv(), TERMINATE_TIMEOUT)
            .await
    }

    /// Serve the Task and Sandbox services over ttrpc, and call `ready` once the server is
    /// started. Serve until a `Shutdown` request finds no task left, or until `exit_signal` yields
    /// the name of a signal that asks the shim to exit. On a signal, first stop the task that is
    /// left, if any, waiting for at most `terminate_timeout`. Then shut the server down and remove
    /// its socket.
    async fn serve(
        &self,
        ready: impl FnOnce(),
        exit_signal: impl Future<Output = &'static str>,
        terminate_timeout: Duration,
    ) -> anyhow::Result<()> {
        let exit: Arc<Notify> = Arc::new(Notify::new());

        let runtime: Arc<dyn WorkloadRuntime> = self.runtime.clone();
        let task_service: Arc<NanvixTaskService> =
            Arc::new(NanvixTaskService::new(runtime.clone(), exit.clone()));

        // Set up ttrpc server.
        let mut server = self
            .create_ttrpc_server(runtime, task_service.clone())
            .await?;

        server.start().await?;

        log::info!("[{}] ttrpc server started, signalling parent", self.args.id);

        // Signal parent that we're ready (platform-specific).
        ready();

        log::info!("[{}] waiting for shutdown signal", self.args.id);

        tokio::select! {
            _ = exit.notified() => log::info!("[{}] shutdown requested", self.args.id),
            signal = exit_signal => {
                log::info!("[{}] received {}", self.args.id, signal);
                self.terminate_task(&task_service, terminate_timeout).await;
            },
        }

        log::info!("[{}] shutting down", self.args.id);
        server.shutdown().await?;

        // Clean up socket/pipe file.
        if !self.args.socket.is_empty() {
            sys::remove_socket(&self.args.socket);
        }

        Ok(())
    }

    /// Stop the task that is left, if any (see [`NanvixTaskService::terminate`]), so that it does
    /// not outlive the shim. Give up after `timeout`, so that a wedged runtime cannot keep the shim
    /// alive.
    async fn terminate_task(&self, task_service: &NanvixTaskService, timeout: Duration) {
        match tokio::time::timeout(timeout, task_service.terminate()).await {
            Ok(Ok(())) => {},
            Ok(Err(e)) => log::error!("[{}] failed to stop the task: {:#}", self.args.id, e),
            Err(_) => log::error!(
                "[{}] failed to stop the task within {:?}, leaving it behind",
                self.args.id,
                timeout
            ),
        }
    }

    /// Create the ttrpc server with the Task service and the Sandbox service registered.
    async fn create_ttrpc_server(
        &self,
        runtime: Arc<dyn WorkloadRuntime>,
        task_service: Arc<NanvixTaskService>,
    ) -> anyhow::Result<ttrpc::asynchronous::Server> {
        if self.args.socket.is_empty() {
            anyhow::bail!("no socket address provided");
        }

        // Listen on a Unix socket, or on a named pipe on Windows.
        let listener: Listener = sys::create_listener(&self.args.socket)?;
        let server = ttrpc::asynchronous::Server::new().add_listener(listener);

        // Register Task service.
        let task_svc: Arc<dyn shim_async::Task + Send + Sync> = task_service.clone();
        let server = server.register_service(shim_async::create_task(task_svc));

        // Register Sandbox service.
        let sandbox_svc: Arc<dyn sandbox_async::Sandbox + Send + Sync> =
            Arc::new(NanvixSandboxService::new(runtime, task_service));
        let server = server.register_service(sandbox_async::create_sandbox(sandbox_svc));

        Ok(server)
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Tell the `start` action, which spawned this process, that the server listens: write
/// [`SERVER_READY`] to the standard output, which `start` reads to its end, and close it (see
/// [`sys::signal_server_started`]).
fn signal_ready() {
    let mut stdout: std::io::Stdout = std::io::stdout();
    if let Err(e) = stdout.write_all(SERVER_READY).and_then(|()| stdout.flush()) {
        log::error!("failed to tell the start action that the server listens: {e}");
    }
    sys::signal_server_started();
}

/// Handle the `-info` command: read the runtime options that containerd passes (a protobuf `Any`,
/// or nothing) from `input`, and write the information of the runtime (a protobuf
/// `containerd.types.RuntimeInfo`) to `output`.
///
/// The information names the runtime and its version, and echoes the runtime options back, as the
/// runc shim does.
///
/// # Errors
///
/// Fails if the runtime options cannot be read or decoded, or if the information cannot be written.
pub fn info(input: &mut impl Read, output: &mut impl Write) -> anyhow::Result<()> {
    let mut options: Vec<u8> = Vec::new();
    input.read_to_end(&mut options)?;

    let mut version: RuntimeVersion = RuntimeVersion::new();
    version.version = env!("CARGO_PKG_VERSION").to_string();

    let mut info: RuntimeInfo = RuntimeInfo::new();
    info.name = RUNTIME_NAME.to_string();
    info.version = Some(version).into();
    if !options.is_empty() {
        let options: Any = Any::parse_from_bytes(&options)
            .map_err(|e| anyhow::anyhow!("failed to decode runtime options: {e}"))?;
        info.options = Some(options).into();
    }

    output.write_all(&info.write_to_bytes()?)?;
    output.flush()?;

    Ok(())
}

/// Build the reply to the `start` command: the bootstrap parameters (in JSON) with which containerd
/// connects to the shim.
///
/// The version tells containerd which task API the ttrpc server serves: the one that
/// `containerd-shim-protos` generates (`containerd.task.v3.Task`, introduced by containerd 2.0).
/// containerd takes a bare address for a shim that serves `containerd.task.v2.Task` instead.
fn start_response(address: &str) -> String {
    serde_json::json!({
        "version": containerd_shim_protos::TASK_API_VERSION,
        "address": address,
        "protocol": "ttrpc",
    })
    .to_string()
}

//==================================================================================================
// Unit tests
//==================================================================================================

#[cfg(test)]
mod tests;
