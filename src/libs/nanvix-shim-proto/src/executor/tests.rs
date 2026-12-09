// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::{
    info,
    start_response,
};
use containerd_shim_protos::types::introspection::RuntimeInfo;
use protobuf::{
    well_known_types::any::Any,
    Message,
};

#[cfg(unix)]
use super::{
    ShimExecutor,
    TERMINATE_TIMEOUT,
};
#[cfg(unix)]
use crate::args::ShimArgs;
#[cfg(unix)]
use chrono::{
    DateTime,
    Utc,
};
#[cfg(unix)]
use containerd_shim_protos::{
    api,
    shim_async::{
        Client,
        TaskClient,
    },
    ttrpc,
};
#[cfg(unix)]
use nanvix_shim_core::{
    runtime::{
        CancellationToken,
        SandboxConfig,
        WorkloadRuntime,
    },
    state::WorkloadState,
};
#[cfg(unix)]
use std::{
    sync::{
        atomic::{
            AtomicUsize,
            Ordering,
        },
        Arc,
    },
    time::Duration,
};
#[cfg(unix)]
use tokio::{
    sync::{
        oneshot,
        Notify,
    },
    task::JoinHandle,
};

/// The reply to `start` announces the version of the task API that the shim serves, without which
/// containerd calls `containerd.task.v2.Task`. Windows named pipe addresses hold backslashes,
/// which must be escaped.
#[test]
fn start_response_announces_task_api_version() {
    for address in [
        "unix:///run/containerd/s/0123",
        r"\\.\pipe\containerd-shim-0123-pipe",
    ] {
        let response: serde_json::Value = serde_json::from_str(&start_response(address)).unwrap();
        assert_eq!(response["version"], containerd_shim_protos::TASK_API_VERSION);
        assert_eq!(response["address"], address);
        assert_eq!(response["protocol"], "ttrpc");
    }
}

/// `-info` writes a `RuntimeInfo` that names the runtime as containerd does, and echoes the
/// runtime options that containerd passes, if any.
#[test]
fn info_writes_runtime_info() {
    let mut options: Any = Any::new();
    options.type_url = "containerd.runc.v1.Options".to_string();
    options.value = b"options".to_vec();
    let encoded: Vec<u8> = options
        .write_to_bytes()
        .expect("failed to encode the options");

    for (input, expected) in [(Vec::new(), None), (encoded, Some(options))] {
        let mut output: Vec<u8> = Vec::new();
        info(&mut input.as_slice(), &mut output).expect("info failed");

        let runtime_info: RuntimeInfo =
            RuntimeInfo::parse_from_bytes(&output).expect("output is not a RuntimeInfo");
        assert_eq!(runtime_info.name, "io.containerd.nanvix.v1");
        assert_eq!(runtime_info.version.version, env!("CARGO_PKG_VERSION"));
        assert_eq!(runtime_info.options.into_option(), expected);
    }
}

/// `-info` fails on runtime options that are not a protobuf `Any`.
#[test]
fn info_rejects_malformed_options() {
    let mut output: Vec<u8> = Vec::new();
    assert!(info(&mut [0xff_u8].as_slice(), &mut output).is_err());
}

/// Exit status of the workload of [`ExitedRuntime`].
#[cfg(unix)]
const EXIT_STATUS: u32 = 255;

/// Workload runtime whose workload has exited with [`EXIT_STATUS`].
#[cfg(unix)]
struct ExitedRuntime;

#[cfg(unix)]
#[async_trait::async_trait]
impl WorkloadRuntime for ExitedRuntime {
    async fn prepare(
        &self,
        _config: &SandboxConfig,
        _cancel: &CancellationToken,
    ) -> anyhow::Result<()> {
        Ok(())
    }

    async fn start(&self) -> anyhow::Result<u32> {
        Ok(0)
    }

    async fn kill(&self, _signal: u32) -> anyhow::Result<()> {
        Ok(())
    }

    async fn wait(&self) -> (u32, DateTime<Utc>) {
        (EXIT_STATUS, Utc::now())
    }

    async fn cleanup(&self) -> anyhow::Result<()> {
        Ok(())
    }

    async fn state(&self) -> anyhow::Result<WorkloadState> {
        Ok(WorkloadState::Stopped {
            exit_code: EXIT_STATUS,
            exited_at: Utc::now(),
        })
    }
}

/// Restores the standard output of the test process when dropped: `run()` redirects it to the
/// standard error, to tell the process that started the shim that the server is ready.
#[cfg(unix)]
struct StdoutGuard(libc::c_int);

#[cfg(unix)]
impl StdoutGuard {
    fn new() -> Self {
        let fd: libc::c_int = unsafe { libc::dup(libc::STDOUT_FILENO) };
        assert!(fd >= 0, "failed to duplicate the standard output");
        Self(fd)
    }
}

#[cfg(unix)]
impl Drop for StdoutGuard {
    fn drop(&mut self) {
        unsafe {
            libc::dup2(self.0, libc::STDOUT_FILENO);
            libc::close(self.0);
        }
    }
}

/// Returns the context of a ttrpc request to the shim.
#[cfg(unix)]
fn context() -> ttrpc::context::Context {
    ttrpc::context::with_duration(Duration::from_secs(10))
}

/// Connects to the ttrpc server of the shim, once it listens.
#[cfg(unix)]
async fn connect(socket: &str) -> Client {
    for _ in 0..1000 {
        if let Ok(client) = Client::connect(socket).await {
            return client;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("failed to connect to {socket}");
}

/// `run()` serves until a `Shutdown` request finds no task left, and then removes its socket.
/// `Delete` reports the exit status of the workload.
#[cfg(unix)]
#[tokio::test]
async fn run_returns_after_shutdown_once_no_task_is_left() {
    let dir: tempfile::TempDir = tempfile::tempdir().expect("failed to create a directory");
    std::fs::write(
        dir.path().join("config.json"),
        r#"{"annotations":{"com.nanvix.os":"nanvix","com.nanvix.initrd.path":"/app.elf"}}"#,
    )
    .expect("failed to write the OCI spec");
    let socket_path: std::path::PathBuf = dir.path().join("shim.sock");
    let socket: String = format!("unix://{}", socket_path.display());

    let args: ShimArgs = ShimArgs {
        id: "test".to_string(),
        socket: socket.clone(),
        ..Default::default()
    };
    let mut executor: ShimExecutor = ShimExecutor::new(args, Arc::new(ExitedRuntime));
    let _stdout: StdoutGuard = StdoutGuard::new();
    let mut server = tokio::spawn(async move { executor.run().await });

    let client: TaskClient = TaskClient::new(connect(&socket).await);
    let mut create: api::CreateTaskRequest = api::CreateTaskRequest::new();
    create.id = "test".to_string();
    create.bundle = dir.path().display().to_string();
    client
        .create(context(), &create)
        .await
        .expect("Create failed");

    client
        .shutdown(context(), &api::ShutdownRequest::new())
        .await
        .expect("Shutdown failed");
    assert!(
        tokio::time::timeout(Duration::from_millis(500), &mut server)
            .await
            .is_err(),
        "run() returned while a task was left"
    );

    let deleted: api::DeleteResponse = client
        .delete(context(), &api::DeleteRequest::new())
        .await
        .expect("Delete failed");
    assert_eq!(deleted.exit_status, EXIT_STATUS);

    client
        .shutdown(context(), &api::ShutdownRequest::new())
        .await
        .expect("Shutdown failed");
    tokio::time::timeout(Duration::from_secs(10), server)
        .await
        .expect("run() did not return")
        .expect("run() panicked")
        .expect("run() failed");
    assert!(!socket_path.exists(), "run() did not remove its socket");
}

/// Workload runtime that counts the calls to `cleanup()`. If it is wedged, as when it waits for a
/// nanvixd that hangs, `prepare()` completes only once it is cancelled, or `cleanup()` never
/// completes.
#[cfg(unix)]
#[derive(Default)]
struct CleanupRuntime {
    /// Whether `prepare()` waits until it is cancelled, as when nanvixd never becomes ready.
    wedged_start: bool,
    /// Whether `cleanup()` never completes.
    wedged_cleanup: bool,
    /// Notified once `prepare()` is in progress.
    preparing: Notify,
    /// Number of calls to `cleanup()`.
    cleanups: AtomicUsize,
}

#[cfg(unix)]
#[async_trait::async_trait]
impl WorkloadRuntime for CleanupRuntime {
    async fn prepare(
        &self,
        _config: &SandboxConfig,
        cancel: &CancellationToken,
    ) -> anyhow::Result<()> {
        self.preparing.notify_one();
        if self.wedged_start {
            cancel.cancelled().await;
            anyhow::bail!("cancelled while nanvixd was starting");
        }
        Ok(())
    }

    async fn start(&self) -> anyhow::Result<u32> {
        Ok(0)
    }

    async fn kill(&self, _signal: u32) -> anyhow::Result<()> {
        Ok(())
    }

    async fn wait(&self) -> (u32, DateTime<Utc>) {
        (0, Utc::now())
    }

    async fn cleanup(&self) -> anyhow::Result<()> {
        self.cleanups.fetch_add(1, Ordering::SeqCst);
        if self.wedged_cleanup {
            std::future::pending::<()>().await;
        }
        Ok(())
    }

    async fn state(&self) -> anyhow::Result<WorkloadState> {
        Ok(WorkloadState::Created)
    }
}

/// Shim that `serve()` serves in a test, until the test sends it an exit signal.
#[cfg(unix)]
struct TestShim {
    /// Bundle of the task, which also holds the socket of the shim.
    bundle: tempfile::TempDir,
    /// Path of the socket of the shim.
    socket_path: std::path::PathBuf,
    /// Client of the Task service of the shim.
    client: TaskClient,
    /// Sends the exit signal to the shim.
    signal: oneshot::Sender<()>,
    /// Task that runs `serve()`.
    server: JoinHandle<anyhow::Result<()>>,
}

#[cfg(unix)]
impl TestShim {
    /// Serves the shim with `runtime`, giving `serve()` `terminate_timeout` to stop the task that
    /// is left on an exit signal.
    async fn serve(runtime: Arc<dyn WorkloadRuntime>, terminate_timeout: Duration) -> Self {
        let bundle: tempfile::TempDir = tempfile::tempdir().expect("failed to create a directory");
        std::fs::write(
            bundle.path().join("config.json"),
            r#"{"annotations":{"com.nanvix.os":"nanvix","com.nanvix.initrd.path":"/app.elf"}}"#,
        )
        .expect("failed to write the OCI spec");
        let socket_path: std::path::PathBuf = bundle.path().join("shim.sock");
        let socket: String = format!("unix://{}", socket_path.display());

        let args: ShimArgs = ShimArgs {
            id: "test".to_string(),
            socket: socket.clone(),
            ..Default::default()
        };
        let executor: ShimExecutor = ShimExecutor::new(args, runtime);
        let (signal, signal_received): (oneshot::Sender<()>, oneshot::Receiver<()>) =
            oneshot::channel();
        let server: JoinHandle<anyhow::Result<()>> = tokio::spawn(async move {
            let exit_signal = async {
                // The sender is dropped without sending if the test fails.
                let _ = signal_received.await;
                "SIGTERM"
            };
            // Unlike run(), do not redirect the standard output of the test process.
            executor.serve(|| {}, exit_signal, terminate_timeout).await
        });

        let client: TaskClient = TaskClient::new(connect(&socket).await);
        Self {
            bundle,
            socket_path,
            client,
            signal,
            server,
        }
    }

    /// Sends the shim a `Create` request for the bundle, in the background.
    fn create(&self) -> JoinHandle<ttrpc::Result<api::CreateTaskResponse>> {
        let client: TaskClient = self.client.clone();
        let mut request: api::CreateTaskRequest = api::CreateTaskRequest::new();
        request.id = "test".to_string();
        request.bundle = self.bundle.path().display().to_string();
        tokio::spawn(async move { client.create(context(), &request).await })
    }

    /// Sends the exit signal to the shim. Checks that `serve()` then returns within `limit`, and
    /// removes its socket.
    async fn exit(self, limit: Duration) {
        self.signal
            .send(())
            .expect("serve() returned before the exit signal");
        tokio::time::timeout(limit, self.server)
            .await
            .expect("serve() did not return in time")
            .expect("serve() panicked")
            .expect("serve() failed");
        assert!(!self.socket_path.exists(), "serve() did not remove its socket");
    }
}

/// An exit signal makes `serve()` stop the task that is left, as `Delete` does, before it shuts the
/// server down. Otherwise, the task (nanvixd and its VM) would outlive the shim.
#[cfg(unix)]
#[tokio::test]
async fn exit_signal_stops_task_left() {
    let runtime: Arc<CleanupRuntime> = Arc::new(CleanupRuntime::default());
    let shim: TestShim = TestShim::serve(runtime.clone(), TERMINATE_TIMEOUT).await;

    shim.create()
        .await
        .expect("Create panicked")
        .expect("Create failed");
    shim.exit(Duration::from_secs(10)).await;
    assert_eq!(
        runtime.cleanups.load(Ordering::SeqCst),
        1,
        "the task was not cleaned up exactly once"
    );
}

/// On an exit signal, `serve()` gives up stopping the task once its timeout expires, so that a
/// wedged runtime cannot keep the shim alive.
#[cfg(unix)]
#[tokio::test]
async fn exit_signal_gives_up_on_wedged_runtime() {
    let runtime: Arc<CleanupRuntime> = Arc::new(CleanupRuntime {
        wedged_cleanup: true,
        ..Default::default()
    });
    let shim: TestShim = TestShim::serve(runtime.clone(), Duration::from_millis(100)).await;

    shim.create()
        .await
        .expect("Create panicked")
        .expect("Create failed");
    shim.exit(Duration::from_secs(10)).await;
    assert_eq!(runtime.cleanups.load(Ordering::SeqCst), 1, "serve() did not try to stop the task");
}

/// An exit signal that arrives while a `Create` waits for nanvixd to start cancels it. `serve()`
/// then cleans up after the task, and returns at once: it neither waits for its timeout, nor
/// leaves the task behind.
#[cfg(unix)]
#[tokio::test]
async fn exit_signal_cancels_create_in_progress() {
    let runtime: Arc<CleanupRuntime> = Arc::new(CleanupRuntime {
        wedged_start: true,
        ..Default::default()
    });
    let shim: TestShim = TestShim::serve(runtime.clone(), TERMINATE_TIMEOUT).await;

    let create: JoinHandle<ttrpc::Result<api::CreateTaskResponse>> = shim.create();
    runtime.preparing.notified().await;
    shim.exit(TERMINATE_TIMEOUT / 2).await;
    // The `Create` request fails: it is cancelled, or the server shuts down before it replies.
    create
        .await
        .expect("Create panicked")
        .expect_err("Create succeeded");
    assert_eq!(
        runtime.cleanups.load(Ordering::SeqCst),
        1,
        "serve() did not clean up after the cancelled Create"
    );
}
