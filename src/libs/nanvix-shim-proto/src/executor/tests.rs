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
use super::ShimExecutor;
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
        SandboxConfig,
        WorkloadRuntime,
    },
    state::WorkloadState,
};
#[cfg(unix)]
use std::{
    sync::Arc,
    time::Duration,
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
    async fn prepare(&self, _config: &SandboxConfig) -> anyhow::Result<()> {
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
