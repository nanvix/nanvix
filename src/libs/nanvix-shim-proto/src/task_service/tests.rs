// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::NanvixTaskService;
use chrono::{
    DateTime,
    Utc,
};
use containerd_shim_protos::{
    api,
    shim_async::Task,
    ttrpc::{
        self,
        r#async::TtrpcContext,
    },
};
use nanvix_shim_core::{
    runtime::{
        SandboxConfig,
        WorkloadRuntime,
    },
    state::WorkloadState,
};
use std::{
    sync::Arc,
    time::Duration,
};
use tokio::{
    sync::Notify,
    task::JoinHandle,
};

/// Workload runtime whose `prepare()` waits until the test releases it.
#[derive(Default)]
struct GatedRuntime {
    /// Notified once `prepare()` is in progress.
    preparing: Notify,
    /// Notified by the test to let `prepare()` complete.
    release: Notify,
}

#[async_trait::async_trait]
impl WorkloadRuntime for GatedRuntime {
    async fn prepare(&self, _config: &SandboxConfig) -> anyhow::Result<()> {
        self.preparing.notify_one();
        self.release.notified().await;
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
        Ok(())
    }

    async fn state(&self) -> anyhow::Result<WorkloadState> {
        Ok(WorkloadState::Created)
    }
}

/// Writes the OCI spec of a Nanvix image to the bundle in `dir`, and returns a request to create a
/// task from that bundle.
fn create_request(dir: &tempfile::TempDir) -> api::CreateTaskRequest {
    std::fs::write(
        dir.path().join("config.json"),
        r#"{"annotations":{"com.nanvix.os":"nanvix","com.nanvix.initrd.path":"/app.elf"}}"#,
    )
    .expect("failed to write the OCI spec");

    let mut request: api::CreateTaskRequest = api::CreateTaskRequest::new();
    request.id = "test".to_string();
    request.bundle = dir.path().display().to_string();
    request
}

/// A `Shutdown` that arrives while a `Create` is in progress waits for it, and then keeps the shim
/// serving the new task: it does not ask `run()` to shut the server down.
#[tokio::test]
async fn shutdown_waits_for_create_in_progress() {
    let runtime: Arc<GatedRuntime> = Arc::new(GatedRuntime::default());
    let exit: Arc<Notify> = Arc::new(Notify::new());
    let service: Arc<NanvixTaskService> =
        Arc::new(NanvixTaskService::new(runtime.clone(), exit.clone()));
    let dir: tempfile::TempDir = tempfile::tempdir().expect("failed to create a directory");

    let request: api::CreateTaskRequest = create_request(&dir);
    let create: JoinHandle<ttrpc::Result<api::CreateTaskResponse>> = tokio::spawn({
        let service: Arc<NanvixTaskService> = service.clone();
        async move { service.create(&TtrpcContext::default(), request).await }
    });
    runtime.preparing.notified().await;

    let mut shutdown: JoinHandle<ttrpc::Result<api::Empty>> = tokio::spawn({
        let service: Arc<NanvixTaskService> = service.clone();
        async move {
            service
                .shutdown(&TtrpcContext::default(), api::ShutdownRequest::new())
                .await
        }
    });
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut shutdown)
            .await
            .is_err(),
        "Shutdown completed while Create was in progress"
    );

    runtime.release.notify_one();
    create
        .await
        .expect("Create panicked")
        .expect("Create failed");
    shutdown
        .await
        .expect("Shutdown panicked")
        .expect("Shutdown failed");
    assert!(
        tokio::time::timeout(Duration::from_millis(100), exit.notified())
            .await
            .is_err(),
        "Shutdown asked the shim to exit while a task was left"
    );
}

/// Once `Shutdown` committed the shim to exiting, `Create` fails before it prepares a task, which
/// the shim would leave behind.
#[tokio::test]
async fn create_fails_once_shutdown_is_committed() {
    let runtime: Arc<GatedRuntime> = Arc::new(GatedRuntime::default());
    let exit: Arc<Notify> = Arc::new(Notify::new());
    let service: NanvixTaskService = NanvixTaskService::new(runtime.clone(), exit.clone());
    let dir: tempfile::TempDir = tempfile::tempdir().expect("failed to create a directory");

    service
        .shutdown(&TtrpcContext::default(), api::ShutdownRequest::new())
        .await
        .expect("Shutdown failed");
    tokio::time::timeout(Duration::from_secs(1), exit.notified())
        .await
        .expect("Shutdown did not ask the shim to exit");

    // Let `prepare()` complete at once, so that a `Create` that is not rejected succeeds.
    runtime.release.notify_one();
    let error: ttrpc::Error = service
        .create(&TtrpcContext::default(), create_request(&dir))
        .await
        .expect_err("Create succeeded after Shutdown");
    assert!(
        matches!(
            &error,
            ttrpc::Error::RpcStatus(status) if status.code() == ttrpc::Code::FAILED_PRECONDITION
        ),
        "Create failed with an unexpected error: {error:?}"
    );
}
