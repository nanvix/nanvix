// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! NanvixTaskService — implements the containerd ttrpc Task API.
//!
//! Each method delegates to the workload runtime.

use std::sync::Arc;

use async_trait::async_trait;
use chrono::Utc;
use containerd_shim_protos::{
    api,
    ttrpc,
};
use tokio::sync::{
    Mutex,
    MutexGuard,
    Notify,
};

use nanvix_shim_core::{
    runtime::{
        CancellationToken,
        WorkloadRuntime,
    },
    state::WorkloadState,
};

/// Lifecycle of the task of the shim.
#[derive(Default)]
struct Lifecycle {
    /// Whether a task is left: the runtime started to prepare it, and it was not cleaned up yet
    /// (by `Delete`, or by [`NanvixTaskService::terminate`]).
    has_task: bool,
    /// Identifier of the task that is left, which `State` and `Delete` must name.
    id: String,
    /// Whether `Shutdown` committed the shim to exiting.
    shutting_down: bool,
    /// Standard streams of the task, once the runtime prepared it.
    io: Option<TaskIo>,
}

/// Standard streams of the task, as `Create` names them, which `State` reports, as containerd
/// expects.
#[derive(Clone)]
struct TaskIo {
    /// Bundle of the task.
    bundle: String,
    stdin: String,
    stdout: String,
    stderr: String,
    /// Whether the task has a terminal (`ctr run -t`).
    terminal: bool,
}

pub struct NanvixTaskService {
    runtime: Arc<dyn WorkloadRuntime>,
    /// Lifecycle of the task. `Create`, `Delete`, `Shutdown`, and [`Self::terminate`] hold it until
    /// they complete, so that they never overlap, as in the runc shim of containerd, and `State`
    /// holds it while it reads the task, so that it reports the status and the standard streams of
    /// the same task.
    lifecycle: Mutex<Lifecycle>,
    /// Notified when the ttrpc server of the shim should shut down.
    exit: Arc<Notify>,
    /// Cancelled by [`Self::terminate`], once a signal asks the shim to exit. It cancels the
    /// preparation of a task in progress, and `Create` fails afterwards.
    terminating: CancellationToken,
}

impl NanvixTaskService {
    /// Create a task service that notifies `exit` when the ttrpc server of the shim should shut
    /// down.
    pub fn new(runtime: Arc<dyn WorkloadRuntime>, exit: Arc<Notify>) -> Self {
        Self {
            runtime,
            lifecycle: Mutex::new(Lifecycle::default()),
            exit,
            terminating: CancellationToken::new(),
        }
    }

    /// Commit the shim to exiting, and stop the task that is left, if any, as `Delete` does: the
    /// runtime cleans up after the workload (for example, it stops nanvixd, and with it the VM,
    /// and removes the ramfs image).
    ///
    /// The shim calls this when a signal asks it to exit, and on `ShutdownSandbox`, so that the
    /// task does not outlive it.
    /// It first cancels the preparation of a task in progress (for example, the wait for nanvixd
    /// to start), so that its `Create` fails at once with `CANCELLED`. Then, like `Create`,
    /// `Delete`, and `Shutdown`, it holds the lifecycle of the task until it completes: it cleans
    /// up whatever a cancelled `Create` started, it does not clean up a task that `Delete` already
    /// cleaned up, and `Create` fails afterwards.
    ///
    /// # Errors
    ///
    /// Fails if the runtime fails to clean up after the workload.
    pub async fn terminate(&self) -> anyhow::Result<()> {
        // Cancel before waiting for the lifecycle, which a `Create` in progress holds.
        self.terminating.cancel();

        let mut lifecycle: MutexGuard<'_, Lifecycle> = self.lifecycle.lock().await;
        if !lifecycle.has_task {
            return Ok(());
        }

        log::info!("stopping the task that is left");
        self.runtime.cleanup().await?;
        lifecycle.has_task = false;
        lifecycle.io = None;
        Ok(())
    }
}

#[async_trait]
impl containerd_shim_protos::shim_async::Task for NanvixTaskService {
    async fn state(
        &self,
        _ctx: &ttrpc::r#async::TtrpcContext,
        req: api::StateRequest,
    ) -> ttrpc::Result<api::StateResponse> {
        log::info!("[{}] Task.State", req.id);

        // The shim runs no exec process (it rejects `Exec`), which containerd asks about by name.
        if !req.exec_id.is_empty() {
            return Err(not_found(format!("no exec process {}", req.exec_id)));
        }
        let lifecycle: MutexGuard<'_, Lifecycle> = self.lifecycle.lock().await;
        // As the runc shim, report only the task that `Create` prepared, under its own identifier.
        let Some(io) = lifecycle.io.clone().filter(|_| lifecycle.id == req.id) else {
            return Err(not_found(format!("no task {}", req.id)));
        };
        let ws = self.runtime.state().await.map_err(ttrpc_err)?;
        drop(lifecycle);
        let mut resp = api::StateResponse::new();
        resp.id = req.id;
        resp.bundle = io.bundle;

        match ws {
            nanvix_shim_core::state::WorkloadState::Created => {
                resp.status = containerd_shim_protos::api::Status::CREATED.into();
            },
            nanvix_shim_core::state::WorkloadState::Running { pid } => {
                resp.status = containerd_shim_protos::api::Status::RUNNING.into();
                resp.pid = pid;
            },
            nanvix_shim_core::state::WorkloadState::Stopped {
                exit_code,
                exited_at,
            } => {
                resp.status = containerd_shim_protos::api::Status::STOPPED.into();
                resp.exit_status = exit_code;
                resp.exited_at = Some(to_proto_timestamp(exited_at)).into();
            },
        }
        resp.stdin = io.stdin;
        resp.stdout = io.stdout;
        resp.stderr = io.stderr;
        resp.terminal = io.terminal;

        Ok(resp)
    }

    async fn create(
        &self,
        _ctx: &ttrpc::r#async::TtrpcContext,
        req: api::CreateTaskRequest,
    ) -> ttrpc::Result<api::CreateTaskResponse> {
        log::info!("[{}] Task.Create bundle={}", req.id, req.bundle);

        let mut lifecycle: MutexGuard<'_, Lifecycle> = self.lifecycle.lock().await;
        // Once committed to exiting, reject the creation of a task, which the shim would leave
        // behind.
        if lifecycle.shutting_down || self.terminating.is_cancelled() {
            log::warn!("[{}] Task.Create: the shim is shutting down", req.id);
            return Err(ttrpc::Error::RpcStatus(ttrpc::get_status(
                ttrpc::Code::FAILED_PRECONDITION,
                "the shim is shutting down",
            )));
        }
        // The shim serves one task, until `Delete` cleans up after it: another `Create` would
        // replace its nanvixd, which nothing could stop then, and the streams that `State` reports.
        if lifecycle.has_task {
            log::warn!("[{}] Task.Create: the shim already has a task", req.id);
            return Err(ttrpc::Error::RpcStatus(ttrpc::get_status(
                ttrpc::Code::ALREADY_EXISTS,
                "the shim already has a task",
            )));
        }

        // Parse OCI spec from bundle
        let bundle_path = std::path::PathBuf::from(&req.bundle);
        let spec_path = bundle_path.join("config.json");
        let spec = oci_spec::runtime::Spec::load(&spec_path)
            .map_err(|e| ttrpc::Error::Others(format!("failed to load OCI spec: {}", e)))?;

        let image_config =
            nanvix_oci::NanvixImageConfig::from_oci_spec(&spec).ok_or_else(|| {
                ttrpc::Error::Others("not a Nanvix image (missing com.nanvix.* annotations)".into())
            })?;

        let runtime_config = nanvix_shim_core::config::NanvixRuntimeConfig::load_or_default();

        // Resolve the rootfs path from the OCI spec.
        //
        // containerd unpacks image layers into the bundle's rootfs directory before
        // calling Create. The OCI spec's `root.path` field points to this directory
        // (relative to the bundle, or absolute).
        //
        // containerd also passes `req.rootfs` with mount instructions (typically
        // overlayfs combining all image layers). Both the resolved path and the
        // Mount instructions are forwarded through SandboxConfig so the standalone runtime can
        // mount the overlayfs and pass initrd and ramfs files to the user VM. On Windows, the
        // standalone runtime extracts these files from the image layers of the `lcow-layer` mount
        // of the `windows-lcow` snapshotter, and rejects any other mount.
        let rootfs_path: std::path::PathBuf = {
            let root_path: std::path::PathBuf = match spec.root().as_ref() {
                Some(root) => root.path().clone(),
                None => std::path::PathBuf::from("rootfs"),
            };

            if root_path.is_absolute() {
                root_path
            } else {
                bundle_path.join(root_path)
            }
        };

        // Convert containerd mount information for the runtime.
        let rootfs_mounts: Vec<(String, String, Vec<String>)> = req
            .rootfs
            .iter()
            .map(|m| (m.type_.clone(), m.source.clone(), m.options.clone()))
            .collect();

        let sandbox_config = nanvix_shim_core::runtime::SandboxConfig {
            id: req.id.clone(),
            bundle_path: bundle_path.clone(),
            rootfs_path,
            image_config,
            runtime_config,
            stdin: std::path::PathBuf::from(&req.stdin),
            stdout: std::path::PathBuf::from(&req.stdout),
            stderr: std::path::PathBuf::from(&req.stderr),
            terminal: req.terminal,
            rootfs_mounts,
        };

        // Preparing the task can leave resources behind (such as nanvixd) even if it fails or this
        // request is cancelled, and only `Delete` (or `terminate()`, once the shim is about to
        // exit) releases them. So the task counts from now on, and keeps the shim serving until
        // containerd deletes it.
        lifecycle.has_task = true;
        lifecycle.id = req.id.clone();
        self.runtime
            .prepare(&sandbox_config, &self.terminating)
            .await
            .map_err(|e| {
                if !self.terminating.is_cancelled() {
                    return ttrpc_err(e);
                }
                // The task is left for terminate(), which cleans up after it.
                log::warn!("[{}] Task.Create: cancelled, the shim is exiting: {:#}", req.id, e);
                ttrpc::Error::RpcStatus(ttrpc::get_status(
                    ttrpc::Code::CANCELLED,
                    "the shim is exiting",
                ))
            })?;
        // `State` reports the standard streams of a task once the runtime prepared it: a `Create`
        // that fails leaves those of the task, if any, as they are.
        lifecycle.io = Some(TaskIo {
            bundle: req.bundle,
            stdin: req.stdin,
            stdout: req.stdout,
            stderr: req.stderr,
            terminal: req.terminal,
        });

        let mut resp = api::CreateTaskResponse::new();
        resp.pid = 0; // not started yet
        Ok(resp)
    }

    async fn start(
        &self,
        _ctx: &ttrpc::r#async::TtrpcContext,
        req: api::StartRequest,
    ) -> ttrpc::Result<api::StartResponse> {
        log::info!("[{}] Task.Start", req.id);

        let pid = self.runtime.start().await.map_err(ttrpc_err)?;

        let mut resp = api::StartResponse::new();
        resp.pid = pid;
        Ok(resp)
    }

    async fn delete(
        &self,
        _ctx: &ttrpc::r#async::TtrpcContext,
        req: api::DeleteRequest,
    ) -> ttrpc::Result<api::DeleteResponse> {
        log::info!("[{}] Task.Delete", req.id);

        if !req.exec_id.is_empty() {
            return Err(not_found(format!("no exec process {}", req.exec_id)));
        }
        let mut lifecycle: MutexGuard<'_, Lifecycle> = self.lifecycle.lock().await;
        // Delete only the task that `Create` started, under its identifier, even one whose
        // preparation failed, which `State` does not report, but `Delete` cleans up after.
        if !lifecycle.has_task || lifecycle.id != req.id {
            return Err(not_found(format!("no task {}", req.id)));
        }

        // Report the exit status of the workload, which clients of containerd get back (for
        // example, `ctr task delete` exits with it).
        let (exit_status, exited_at) = match self.runtime.state().await.map_err(ttrpc_err)? {
            WorkloadState::Stopped {
                exit_code,
                exited_at,
            } => (exit_code, exited_at),
            WorkloadState::Created | WorkloadState::Running { .. } => (0, Utc::now()),
        };

        self.runtime.cleanup().await.map_err(ttrpc_err)?;
        lifecycle.has_task = false;
        lifecycle.io = None;

        let mut resp = api::DeleteResponse::new();
        resp.exit_status = exit_status;
        resp.exited_at = Some(to_proto_timestamp(exited_at)).into();
        Ok(resp)
    }

    async fn kill(
        &self,
        _ctx: &ttrpc::r#async::TtrpcContext,
        req: api::KillRequest,
    ) -> ttrpc::Result<api::Empty> {
        log::info!("[{}] Task.Kill signal={}", req.id, req.signal);

        self.runtime.kill(req.signal).await.map_err(ttrpc_err)?;

        Ok(api::Empty::new())
    }

    async fn wait(
        &self,
        _ctx: &ttrpc::r#async::TtrpcContext,
        req: api::WaitRequest,
    ) -> ttrpc::Result<api::WaitResponse> {
        log::info!("[{}] Task.Wait", req.id);

        let (exit_code, exited_at) = self.runtime.wait().await;

        let mut resp = api::WaitResponse::new();
        resp.exit_status = exit_code;
        resp.exited_at = Some(to_proto_timestamp(exited_at)).into();
        Ok(resp)
    }

    async fn pids(
        &self,
        _ctx: &ttrpc::r#async::TtrpcContext,
        req: api::PidsRequest,
    ) -> ttrpc::Result<api::PidsResponse> {
        log::warn!("[{}] Task.Pids not implemented, returning empty", req.id);
        Ok(api::PidsResponse::new())
    }

    async fn pause(
        &self,
        _ctx: &ttrpc::r#async::TtrpcContext,
        req: api::PauseRequest,
    ) -> ttrpc::Result<api::Empty> {
        log::warn!("[{}] Task.Pause not supported", req.id);
        Err(ttrpc::Error::Others("pause not supported".into()))
    }

    async fn resume(
        &self,
        _ctx: &ttrpc::r#async::TtrpcContext,
        req: api::ResumeRequest,
    ) -> ttrpc::Result<api::Empty> {
        log::warn!("[{}] Task.Resume not supported", req.id);
        Err(ttrpc::Error::Others("resume not supported".into()))
    }

    async fn exec(
        &self,
        _ctx: &ttrpc::r#async::TtrpcContext,
        req: api::ExecProcessRequest,
    ) -> ttrpc::Result<api::Empty> {
        log::warn!("[{}] Task.Exec not supported", req.id);
        Err(ttrpc::Error::Others("exec not supported".into()))
    }

    async fn resize_pty(
        &self,
        _ctx: &ttrpc::r#async::TtrpcContext,
        req: api::ResizePtyRequest,
    ) -> ttrpc::Result<api::Empty> {
        log::warn!("[{}] Task.ResizePty not supported", req.id);
        Err(ttrpc::Error::Others("resize_pty not supported".into()))
    }

    async fn close_io(
        &self,
        _ctx: &ttrpc::r#async::TtrpcContext,
        req: api::CloseIORequest,
    ) -> ttrpc::Result<api::Empty> {
        log::debug!("[{}] Task.CloseIO (no-op)", req.id);
        Ok(api::Empty::new())
    }

    async fn update(
        &self,
        _ctx: &ttrpc::r#async::TtrpcContext,
        req: api::UpdateTaskRequest,
    ) -> ttrpc::Result<api::Empty> {
        log::debug!("[{}] Task.Update (no-op)", req.id);
        Ok(api::Empty::new())
    }

    async fn connect(
        &self,
        _ctx: &ttrpc::r#async::TtrpcContext,
        _req: api::ConnectRequest,
    ) -> ttrpc::Result<api::ConnectResponse> {
        let mut resp = api::ConnectResponse::new();
        resp.version = "nanvix-shim-v0.1.0".to_string();
        resp.shim_pid = std::process::id();
        Ok(resp)
    }

    async fn shutdown(
        &self,
        _ctx: &ttrpc::r#async::TtrpcContext,
        _req: api::ShutdownRequest,
    ) -> ttrpc::Result<api::Empty> {
        let mut lifecycle: MutexGuard<'_, Lifecycle> = self.lifecycle.lock().await;

        // containerd asks the shim to exit after it deletes the task. As the runc shim does, keep
        // serving while a task is left.
        if lifecycle.has_task {
            log::info!("Task.Shutdown: a task is left, not shutting down");
            return Ok(api::Empty::new());
        }

        log::info!("Task.Shutdown");
        // From now on, reject the creation of a task, which the shim would leave behind.
        lifecycle.shutting_down = true;
        self.exit.notify_one();
        Ok(api::Empty::new())
    }

    async fn stats(
        &self,
        _ctx: &ttrpc::r#async::TtrpcContext,
        req: api::StatsRequest,
    ) -> ttrpc::Result<api::StatsResponse> {
        log::debug!("[{}] Task.Stats not implemented, returning empty", req.id);
        Ok(api::StatsResponse::new())
    }
}

fn ttrpc_err(e: anyhow::Error) -> ttrpc::Error {
    ttrpc::Error::Others(format!("{:#}", e))
}

/// Fails a request that names a task or an exec process that the shim does not run.
fn not_found(message: String) -> ttrpc::Error {
    log::warn!("{message}");
    ttrpc::Error::RpcStatus(ttrpc::get_status(ttrpc::Code::NOT_FOUND, message))
}

fn to_proto_timestamp(
    dt: chrono::DateTime<Utc>,
) -> protobuf::well_known_types::timestamp::Timestamp {
    let mut ts = protobuf::well_known_types::timestamp::Timestamp::new();
    ts.seconds = dt.timestamp();
    ts.nanos = dt.timestamp_subsec_nanos() as i32;
    ts
}

#[cfg(test)]
mod tests;
