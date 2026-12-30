// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Workload runtime interface and supporting types.

use std::path::PathBuf;

use async_trait::async_trait;
use chrono::{
    DateTime,
    Utc,
};

use crate::config::NanvixRuntimeConfig;
use nanvix_oci::NanvixImageConfig;

/// Token with which the shim cancels the preparation of a sandbox (see
/// [`WorkloadRuntime::prepare`]).
pub use tokio_util::sync::CancellationToken;

/// Configuration for preparing a sandbox, assembled by the protocol layer from the OCI bundle and
/// runtime configuration.
#[derive(Debug, Clone)]
pub struct SandboxConfig {
    /// Unique identifier for this sandbox/container.
    pub id: String,
    /// Path to the OCI bundle directory.
    pub bundle_path: PathBuf,
    /// Path to the unpacked rootfs.
    pub rootfs_path: PathBuf,
    /// Parsed Nanvix image configuration from OCI annotations.
    pub image_config: NanvixImageConfig,
    /// Host-level runtime configuration.
    pub runtime_config: NanvixRuntimeConfig,
    /// Path to stdin pipe/file.
    pub stdin: PathBuf,
    /// Path to stdout pipe/file.
    pub stdout: PathBuf,
    /// Path to stderr pipe/file.
    pub stderr: PathBuf,
    /// Whether containerd asks for a terminal for the task (`ctr run -t`), whose console then
    /// echoes its input, as a terminal does, instead of behaving as a pipe.
    pub terminal: bool,
    /// Rootfs mount instructions from containerd.
    ///
    /// On Linux, this is typically an overlayfs mount combining all OCI image layers. The runtime
    /// mounts these to make rootfs contents accessible. Each entry contains
    /// `(mount_type, source, options)`. On Windows, the runtime takes only the `lcow-layer` mount
    /// of the `windows-lcow` snapshotter, from whose image layers it extracts the files of the
    /// task, or no mount, for a rootfs that `rootfs_path` names (`ctr run --config`).
    pub rootfs_mounts: Vec<(String, String, Vec<String>)>,
}

/// Runtime interface for standalone Nanvix workloads.
///
/// The protocol layer delegates sandbox preparation and lifecycle operations to this interface.
#[async_trait]
pub trait WorkloadRuntime: Send + Sync + 'static {
    /// Prepare the sandbox from an OCI bundle.
    ///
    /// Preparing may wait for a while, for example for nanvixd to start. Once `cancel` is
    /// cancelled, because the shim is about to exit, the runtime stops waiting and fails. Like any
    /// failed preparation, a cancelled one may leave resources behind (for example, a nanvixd
    /// process), which [`WorkloadRuntime::cleanup`] releases.
    async fn prepare(
        &self,
        config: &SandboxConfig,
        cancel: &CancellationToken,
    ) -> anyhow::Result<()>;

    /// Start the Nanvix workload and return its task identifier.
    async fn start(&self) -> anyhow::Result<u32>;

    /// Send a signal to the running workload.
    async fn kill(&self, signal: u32) -> anyhow::Result<()>;

    /// Wait for the workload to exit and return its exit code and timestamp.
    async fn wait(&self) -> (u32, DateTime<Utc>);

    /// Clean up temporary files, processes, and state directories.
    async fn cleanup(&self) -> anyhow::Result<()>;

    /// Return the current workload state.
    async fn state(&self) -> anyhow::Result<crate::state::WorkloadState>;
}
