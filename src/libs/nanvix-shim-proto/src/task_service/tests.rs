// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::NanvixTaskService;
use crate::sandbox_service::NanvixSandboxService;
use chrono::{
    DateTime,
    Utc,
};
use containerd_shim_protos::{
    api,
    sandbox_api,
    sandbox_async::Sandbox,
    shim_async::Task,
    ttrpc::{
        self,
        r#async::TtrpcContext,
    },
};
use nanvix_shim_core::{
    runtime::{
        CancellationToken,
        SandboxConfig,
        WorkloadRuntime,
    },
    state::WorkloadState,
};
use std::{
    sync::{
        atomic::{
            AtomicBool,
            AtomicUsize,
            Ordering,
        },
        Arc,
    },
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
    async fn prepare(
        &self,
        _config: &SandboxConfig,
        _cancel: &CancellationToken,
    ) -> anyhow::Result<()> {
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

/// Workload runtime that counts the calls to `cleanup()`, which waits until the test releases it.
#[derive(Default)]
struct GatedCleanupRuntime {
    /// Whether `prepare()` waits until it is cancelled, as when nanvixd never becomes ready.
    wedged_start: bool,
    /// Notified once `prepare()` is in progress.
    preparing: Notify,
    /// Number of calls to `cleanup()`.
    cleanups: AtomicUsize,
    /// Whether the next call to `cleanup()` fails, as when the runtime cannot remove the directory
    /// of the sandbox.
    failing_cleanup: AtomicBool,
    /// Notified once `cleanup()` is in progress.
    cleaning: Notify,
    /// Notified by the test to let `cleanup()` complete.
    release: Notify,
}

#[async_trait::async_trait]
impl WorkloadRuntime for GatedCleanupRuntime {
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
        self.cleaning.notify_one();
        self.release.notified().await;
        if self.failing_cleanup.swap(false, Ordering::SeqCst) {
            anyhow::bail!("failed to remove the sandbox directory");
        }
        Ok(())
    }

    async fn state(&self) -> anyhow::Result<WorkloadState> {
        Ok(WorkloadState::Created)
    }
}

/// `terminate()` waits for a `Delete` in progress, and then does not clean up the task again.
#[tokio::test]
async fn terminate_does_not_clean_up_deleted_task() {
    let runtime: Arc<GatedCleanupRuntime> = Arc::new(GatedCleanupRuntime::default());
    let service: Arc<NanvixTaskService> =
        Arc::new(NanvixTaskService::new(runtime.clone(), Arc::new(Notify::new())));
    let dir: tempfile::TempDir = tempfile::tempdir().expect("failed to create a directory");
    service
        .create(&TtrpcContext::default(), create_request(&dir))
        .await
        .expect("Create failed");

    let delete: JoinHandle<ttrpc::Result<api::DeleteResponse>> = tokio::spawn({
        let service: Arc<NanvixTaskService> = service.clone();
        async move {
            service
                .delete(&TtrpcContext::default(), api::DeleteRequest::new())
                .await
        }
    });
    runtime.cleaning.notified().await;

    let mut terminate: JoinHandle<anyhow::Result<()>> = tokio::spawn({
        let service: Arc<NanvixTaskService> = service.clone();
        async move { service.terminate().await }
    });
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut terminate)
            .await
            .is_err(),
        "terminate() completed while Delete was in progress"
    );

    runtime.release.notify_one();
    delete
        .await
        .expect("Delete panicked")
        .expect("Delete failed");
    // Let a second cleanup complete at once, so that the test fails instead of hanging on it.
    runtime.release.notify_one();
    terminate
        .await
        .expect("terminate() panicked")
        .expect("terminate() failed");
    assert_eq!(
        runtime.cleanups.load(Ordering::SeqCst),
        1,
        "terminate() cleaned up the deleted task again"
    );
}

/// `terminate()` cancels a `Create` that waits for nanvixd to start, which then fails with
/// `CANCELLED`, and cleans up after it. No task is left afterwards.
#[tokio::test]
async fn terminate_cancels_create_in_progress() {
    let runtime: Arc<GatedCleanupRuntime> = Arc::new(GatedCleanupRuntime {
        wedged_start: true,
        ..Default::default()
    });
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

    // Let the cleanup complete at once.
    runtime.release.notify_one();
    tokio::time::timeout(Duration::from_secs(5), service.terminate())
        .await
        .expect("terminate() waited for the Create in progress")
        .expect("terminate() failed");
    let error: ttrpc::Error = create
        .await
        .expect("Create panicked")
        .expect_err("Create succeeded");
    assert!(
        matches!(
            &error,
            ttrpc::Error::RpcStatus(status) if status.code() == ttrpc::Code::CANCELLED
        ),
        "Create failed with an unexpected error: {error:?}"
    );
    assert_eq!(
        runtime.cleanups.load(Ordering::SeqCst),
        1,
        "terminate() did not clean up after the cancelled Create"
    );

    // No task is left, so that `Shutdown` lets the shim exit.
    service
        .shutdown(&TtrpcContext::default(), api::ShutdownRequest::new())
        .await
        .expect("Shutdown failed");
    tokio::time::timeout(Duration::from_secs(1), exit.notified())
        .await
        .expect("a task is left after terminate()");
}

/// `ShutdownSandbox` stops the task that is left through the lifecycle of the task service, as a
/// signal does, so that no task is left afterwards, and `Shutdown` lets the shim exit.
#[tokio::test]
async fn shutdown_sandbox_stops_the_task_that_is_left() {
    let runtime: Arc<GatedCleanupRuntime> = Arc::new(GatedCleanupRuntime::default());
    let exit: Arc<Notify> = Arc::new(Notify::new());
    let service: Arc<NanvixTaskService> =
        Arc::new(NanvixTaskService::new(runtime.clone(), exit.clone()));
    let sandbox: NanvixSandboxService = NanvixSandboxService::new(runtime.clone(), service.clone());
    let dir: tempfile::TempDir = tempfile::tempdir().expect("failed to create a directory");
    service
        .create(&TtrpcContext::default(), create_request(&dir))
        .await
        .expect("Create failed");

    // Let the cleanup complete at once.
    runtime.release.notify_one();
    sandbox
        .shutdown_sandbox(&TtrpcContext::default(), sandbox_api::ShutdownSandboxRequest::new())
        .await
        .expect("ShutdownSandbox failed");
    assert_eq!(
        runtime.cleanups.load(Ordering::SeqCst),
        1,
        "ShutdownSandbox did not clean up the task"
    );

    service
        .shutdown(&TtrpcContext::default(), api::ShutdownRequest::new())
        .await
        .expect("Shutdown failed");
    tokio::time::timeout(Duration::from_secs(1), exit.notified())
        .await
        .expect("a task is left after ShutdownSandbox");
}

/// A `ShutdownSandbox` whose cleanup fails reports the failure, so that containerd keeps the shim
/// rather than deleting it, and leaves the task counted, so that `Shutdown` keeps the shim serving
/// until a later `ShutdownSandbox` cleans up after the task.
#[tokio::test]
async fn failed_shutdown_sandbox_reports_the_failure() {
    let runtime: Arc<GatedCleanupRuntime> = Arc::new(GatedCleanupRuntime {
        failing_cleanup: AtomicBool::new(true),
        ..Default::default()
    });
    let exit: Arc<Notify> = Arc::new(Notify::new());
    let service: Arc<NanvixTaskService> =
        Arc::new(NanvixTaskService::new(runtime.clone(), exit.clone()));
    let sandbox: NanvixSandboxService = NanvixSandboxService::new(runtime.clone(), service.clone());
    let dir: tempfile::TempDir = tempfile::tempdir().expect("failed to create a directory");
    service
        .create(&TtrpcContext::default(), create_request(&dir))
        .await
        .expect("Create failed");

    // Let each cleanup complete at once.
    runtime.release.notify_one();
    sandbox
        .shutdown_sandbox(&TtrpcContext::default(), sandbox_api::ShutdownSandboxRequest::new())
        .await
        .expect_err("ShutdownSandbox hid the failed cleanup");
    service
        .shutdown(&TtrpcContext::default(), api::ShutdownRequest::new())
        .await
        .expect("Shutdown failed");
    assert!(
        tokio::time::timeout(Duration::from_millis(100), exit.notified())
            .await
            .is_err(),
        "Shutdown asked the shim to exit while the task was left"
    );

    runtime.release.notify_one();
    sandbox
        .shutdown_sandbox(&TtrpcContext::default(), sandbox_api::ShutdownSandboxRequest::new())
        .await
        .expect("ShutdownSandbox failed");
    assert_eq!(runtime.cleanups.load(Ordering::SeqCst), 2, "the cleanup was not retried");
    service
        .shutdown(&TtrpcContext::default(), api::ShutdownRequest::new())
        .await
        .expect("Shutdown failed");
    tokio::time::timeout(Duration::from_secs(1), exit.notified())
        .await
        .expect("a task is left after ShutdownSandbox");
}

/// Once `terminate()` committed the shim to exiting, `Create` fails before it prepares a task,
/// which the shim would leave behind.
#[tokio::test]
async fn create_fails_once_terminated() {
    let runtime: Arc<GatedRuntime> = Arc::new(GatedRuntime::default());
    let service: NanvixTaskService =
        NanvixTaskService::new(runtime.clone(), Arc::new(Notify::new()));
    let dir: tempfile::TempDir = tempfile::tempdir().expect("failed to create a directory");

    service.terminate().await.expect("terminate() failed");

    // Let `prepare()` complete at once, so that a `Create` that is not rejected succeeds.
    runtime.release.notify_one();
    let error: ttrpc::Error = service
        .create(&TtrpcContext::default(), create_request(&dir))
        .await
        .expect_err("Create succeeded after terminate()");
    assert!(
        matches!(
            &error,
            ttrpc::Error::RpcStatus(status) if status.code() == ttrpc::Code::FAILED_PRECONDITION
        ),
        "Create failed with an unexpected error: {error:?}"
    );
}
