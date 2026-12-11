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
    path::{
        Path,
        PathBuf,
    },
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
    ttrpc,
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

    /// Handle the `start` command: fork a child shim process, reply with its bootstrap parameters.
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

        let mut child = cmd.spawn()?;
        let pid: u32 = child.id();

        // Wait for the child to signal readiness by closing its stdout pipe.
        // The shimv2 protocol: the child calls signal_server_started() once the
        // ttrpc server is listening, which closes the write end of this pipe.
        if let Some(mut stdout) = child.stdout.take() {
            use std::io::Read;
            let mut buf: Vec<u8> = Vec::new();
            stdout.read_to_end(&mut buf)?;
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

        // Remove the socket/pipe file.
        let address: String = self.socket_address(&self.args.id);
        let socket_path: &str = sys::parse_sockaddr(&address);
        if Path::new(socket_path).exists() {
            std::fs::remove_file(socket_path).ok();
        }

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

        self.serve(sys::signal_server_started, signals.recv(), TERMINATE_TIMEOUT)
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
            let socket_path: &str = sys::parse_sockaddr(&self.args.socket);
            if Path::new(socket_path).exists() {
                std::fs::remove_file(socket_path).ok();
            }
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

        // Create a platform-specific listener (Unix socket or Windows named pipe), and build the
        // ttrpc server from it.
        #[cfg(unix)]
        let server = {
            let fd: i32 = sys::create_listener(&self.args.socket)?;
            unsafe { ttrpc::asynchronous::Server::new().add_unix_listener(fd)? }
        };
        #[cfg(windows)]
        let server = {
            sys::create_listener(&self.args.socket)?;
            // On Windows, ttrpc creates the named pipe during start().
            // Pass the pipe address for the server to bind.
            ttrpc::asynchronous::Server::new()
        };

        // Register Task service.
        let task_svc: Arc<dyn shim_async::Task + Send + Sync> = task_service;
        let server = server.register_service(shim_async::create_task(task_svc));

        // Register Sandbox service.
        let sandbox_svc: Arc<dyn sandbox_async::Sandbox + Send + Sync> =
            Arc::new(NanvixSandboxService::new(runtime));
        let server = server.register_service(sandbox_async::create_sandbox(sandbox_svc));

        Ok(server)
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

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
