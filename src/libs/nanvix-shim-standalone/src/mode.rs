// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Configuration
//==================================================================================================

//! Standalone workload runtime implementation.
//!
//! In standalone mode, `nanvixd` runs in HTTP mode as a long-lived server.
//! The shim spawns `nanvixd -http-addr <addr>` during `prepare()`, then uses the
//! HTTP API to spawn (`NEW`) applications and wait for them (`WAIT`) during `start()`,
//! and to kill (`KILL`) them during `kill()` and `cleanup()`.
//!
//! ## Architecture
//!
//! ```text
//! containerd ──ttrpc──▶ shim ──HTTP──▶ nanvixd (HTTP mode)
//!                        │                 │
//!                        │   POST NEW      │  spawns VM with initrd + ramfs
//!                        │   POST WAIT     │  waits for VM to exit
//!                        │   POST KILL     │  kills VM
//!                        │                 │
//! ```
//!
//! ## TODO
//!
//! Currently, `nanvixd` is started per-task in `prepare()` because the `-ramfs` flag is
//! passed at daemon startup time. Ideally, `nanvixd` should be started once per sandbox
//! (in the Sandbox API's `CreateSandbox`), and ramfs should be passed per-application via
//! the `NEW` HTTP request. This requires a nanvixd API change to accept ramfs per-NEW
//! request rather than as a global daemon flag.

//==================================================================================================
// Imports
//==================================================================================================

use std::{
    collections::VecDeque,
    path::{
        Component,
        Path,
        PathBuf,
    },
    process::Stdio,
    time::Duration,
};

use async_trait::async_trait;
use chrono::{
    DateTime,
    Utc,
};
use tokio::sync::{
    watch,
    Mutex,
};

use nanvix_oci::NanvixImageConfig;
use nanvix_shim_core::{
    config::NanvixRuntimeConfig,
    runtime::{
        CancellationToken,
        SandboxConfig,
        WorkloadRuntime,
    },
    state::WorkloadState,
};

use crate::{
    lcow::{
        self,
        Layers,
    },
    process::NanvixProcess,
};

//==================================================================================================
// Constants
//==================================================================================================

/// Default HTTP address for the nanvixd server.
#[allow(dead_code)]
const DEFAULT_HTTP_ADDR: &str = "127.0.0.1:0";

/// Time within which an exchange with nanvixd must complete: connecting to it, sending the request,
/// and receiving the reply. As nanvixd replies to the WAIT request only once the VM exits, it bounds
/// only connecting and sending for WAIT and KILL requests, whose replies may take arbitrarily long,
/// and `kill()` stops waiting for the reply to its KILL request after it (see [`HttpTimeout`] and
/// [`KillRequest::send_within()`]).
const HTTP_TIMEOUT: Duration = Duration::from_secs(60);

/// Time within which nanvixd must reply to the KILL request with which `cleanup()` releases the
/// gateway endpoint of the VM, before it kills nanvixd.
const CLEANUP_KILL_TIMEOUT: Duration = Duration::from_secs(5);

/// Signal that the KILL request of `cleanup()` names (`SIGKILL`), as `cleanup()` then kills nanvixd.
const CLEANUP_KILL_SIGNAL: u32 = 9;

/// Timeout for waiting for nanvixd HTTP server to become ready (in seconds).
const SERVER_READY_TIMEOUT_SECS: u64 = 30;

/// Number of the last lines of the standard error of nanvixd that the shim keeps, to report them
/// once nanvixd fails (see [`log_daemon_output()`]).
const DAEMON_STDERR_TAIL: usize = 64;

/// Size of the longest line of the output of nanvixd that the shim reads at once: it logs a longer
/// line in pieces of this size (see [`log_daemon_output()`]).
const DAEMON_OUTPUT_LINE_SIZE: u64 = 4096;

/// Exit status reported for a workload whose exit status is unknown: the VM failed, or the exit
/// status of the guest is lost (see [`ExitState`]). containerd reports the same value for a process
/// whose exit status it cannot determine (`UnknownExitStatus`).
const UNKNOWN_EXIT_STATUS: u32 = 255;

/// Null device of the host, which gets the standard streams of a task whose streams containerd does
/// not name (see [`StdioPaths::of()`]).
#[cfg(unix)]
const NULL_DEVICE: &str = "/dev/null";

/// Null device of the host, which gets the standard streams of a task whose streams containerd does
/// not name (see [`StdioPaths::of()`]).
#[cfg(windows)]
const NULL_DEVICE: &str = "NUL";

/// Length of the shortest URI scheme that the shim recognizes (see [`is_uri()`]): a one-letter
/// scheme would be the drive of a Windows path (`C://x`).
const MIN_URI_SCHEME_LEN: usize = 2;

/// Directory of the bundle of a task, which no other task shares, for its files from `lcow-layer`.
const LCOW_ROOTFS: &str = "lcow-rootfs";

//==================================================================================================
// Types
//==================================================================================================

/// Standalone workload runtime.
///
/// Runs `nanvixd` in HTTP mode and manages applications via its REST API.
///
/// # TODO
///
/// Currently, `nanvixd` is started per-task in `prepare()` because the `-ramfs` flag
/// must be passed at daemon startup. Ideally, `nanvixd` should be started once per
/// sandbox (via `CreateSandbox`), and ramfs should be attached per-application in the
/// `NEW` request. This requires changes to the nanvixd HTTP API.
pub struct StandaloneRuntime {
    id: String,
    config: NanvixRuntimeConfig,
    sandbox: Mutex<Option<PreparedSandbox>>,
    /// The nanvixd daemon process.
    daemon: Mutex<Option<NanvixProcess>>,
    /// The HTTP address nanvixd is listening on.
    http_addr: Mutex<Option<String>>,
    /// The user_vm_id returned by nanvixd's NEW response.
    user_vm_id: Mutex<Option<u64>>,
    ramfs_image: Mutex<Option<PathBuf>>,
    /// Directory to which `prepare()` extracts the files of the task from an `lcow-layer` mount.
    rootfs_directory: Mutex<Option<PathBuf>>,
    /// Exit status of the workload of the task. Its lock also binds the endpoint of nanvixd and the
    /// VM of the task to it: `cleanup()` marks the task deleted under it, and `start()` and
    /// `kill()` take them under it, together with the sender of the exit status (see
    /// [`TaskExit`]).
    exit: Mutex<TaskExit>,
}

/// Internal state after prepare() — everything needed to launch an application.
#[derive(Debug, Clone)]
struct PreparedSandbox {
    initrd_path: PathBuf,
    initrd_args: Vec<String>,
    _ramfs_image: Option<PathBuf>,
    /// Host endpoints of the standard streams of the application.
    stdio: StdioPaths,
    /// Whether the console of the application is a terminal, rather than a pipe.
    terminal: bool,
}

/// Paths of the host endpoints of the standard streams of a task, as containerd names them in its
/// `CreateTaskRequest`: FIFOs on Linux, named pipes (`\\.\pipe\...`) on Windows, or files. An empty
/// path names no stream, which nanvixd then discards, or ends at once for stdin.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct StdioPaths {
    stdin: String,
    stdout: String,
    stderr: String,
}

/// Exit status of the workload, as the shim collects it from nanvixd.
///
/// nanvixd replies to the WAIT request of `start()` once the VM exits, with its exit status: the
/// exit status of the guest, or 128 + the signal of the KILL request that stopped it. It replies to
/// the KILL request of `kill()` with that exit status as well if the request stops the VM, which a
/// `SIGKILL` does, or if the VM already exited. It delivers any other signal to the guest, and
/// replies once the guest acknowledges it, without an exit status. The exit status of the workload
/// is thus known once nanvixd replies with it, or once it is lost: a request was rejected or failed,
/// or nanvixd exited, and no request is in flight that could still get it. It is then
/// [`UNKNOWN_EXIT_STATUS`]. Requests end once the VM or nanvixd exits, so the exit status is then
/// known, and it never changes afterwards.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct ExitState {
    /// Exit status of the workload, once known.
    exit_status: Option<u32>,
    /// Number of WAIT and KILL requests in flight (see [`KillRequest`]).
    pending: usize,
    /// Whether a request was rejected or failed, or nanvixd exited.
    failed: bool,
}

/// Exit status of the workload of a task (see [`ExitState`]), on a channel of its own: once
/// `cleanup()` completes, it gives the next task a new one, so that the jobs of the deleted task,
/// which may still end (the watcher of nanvixd, and WAIT and KILL requests in flight), cannot
/// change the exit status of the next. Until then, the task keeps its exit status, for a
/// `cleanup()` that fails and is retried.
struct TaskExit {
    /// Sender of the exit status, which the jobs of the task hold.
    tx: watch::Sender<ExitState>,
    /// Receiver of the exit status, which `wait()` and `state()` read.
    rx: watch::Receiver<ExitState>,
    /// Whether `cleanup()` deleted the task: `start()` and `kill()` then no longer reach it.
    deleted: bool,
}

/// How a WAIT or KILL request ended (see [`ExitState`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RequestEnd {
    /// nanvixd replied with the exit status of the guest.
    ExitStatus(u32),
    /// nanvixd replied to a KILL request once the guest acknowledged its signal, without an exit
    /// status, as the guest still ran.
    Delivered,
    /// nanvixd rejected the request, or could not be reached, so the request got no exit status.
    Failed,
}

/// WAIT or KILL request in flight, which may get the exit status of the guest (see [`ExitState`]).
///
/// It is in flight from its creation until it is dropped: once it gets the reply of nanvixd, or once
/// it fails or the task that sends it is cancelled, which count as failures.
struct KillRequest {
    exit_state: watch::Sender<ExitState>,
    /// How the request ended, once nanvixd replied.
    end: RequestEnd,
}

/// Request for the exit status of the guest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExitRequest {
    /// WAIT request, which waits for the VM to exit.
    Wait,
    /// KILL request, naming a signal, which stops the VM at once for `SIGKILL`, and which nanvixd
    /// delivers to the guest otherwise.
    Kill(u32),
}

/// Bound on an exchange with nanvixd (see [`http_request()`]).
#[derive(Debug, Clone, Copy)]
enum HttpTimeout {
    /// Connecting to nanvixd, sending the request, and receiving the reply must complete within the
    /// duration.
    Exchange(Duration),
    /// Connecting to nanvixd and sending the request must complete within the duration, but the
    /// reply may take arbitrarily long: nanvixd replies to a WAIT request only once the VM exits.
    Request(Duration),
}

//==================================================================================================
// Implementations
//==================================================================================================

impl StandaloneRuntime {
    /// Create a new standalone workload runtime.
    pub fn new(id: String, config: NanvixRuntimeConfig) -> Self {
        Self {
            id,
            config,
            sandbox: Mutex::new(None),
            daemon: Mutex::new(None),
            http_addr: Mutex::new(None),
            user_vm_id: Mutex::new(None),
            ramfs_image: Mutex::new(None),
            rootfs_directory: Mutex::new(None),
            exit: Mutex::new(TaskExit::new()),
        }
    }

    /// Build the ramfs FAT32 image from a directory using mkramfs.elf.
    async fn build_ramfs(&self, ramfs_dir: &PathBuf, output: &PathBuf) -> anyhow::Result<()> {
        log::info!("[{}] building ramfs: {:?} -> {:?}", self.id, ramfs_dir, output);

        let result = tokio::process::Command::new(&self.config.mkramfs_path)
            .arg("-o")
            .arg(output)
            .arg(ramfs_dir)
            .output()
            .await?;

        if !result.status.success() {
            let stderr = String::from_utf8_lossy(&result.stderr);
            let stdout = String::from_utf8_lossy(&result.stdout);
            anyhow::bail!(
                "mkramfs failed (exit code {})\nstdout: {}\nstderr: {}",
                result.status.code().unwrap_or(-1),
                stdout.trim(),
                stderr.trim()
            );
        }

        Ok(())
    }

    /// Extracts the initrd binary and the ramfs directory of the task from the `lcow-layer` mount
    /// of containerd on Windows to a directory of its bundle that `cleanup()` removes, and returns
    /// the directories in which they are (see [`extract_lcow_rootfs()`]). It runs in place, as
    /// nothing may write there once `prepare()` returns or is dropped. Fails for any other mount.
    async fn extract_rootfs(&self, config: &SandboxConfig) -> anyhow::Result<(PathBuf, PathBuf)> {
        let [(mount_type, source, options)] = config.rootfs_mounts.as_slice() else {
            return Err(unsupported_rootfs_mounts(&config.rootfs_mounts));
        };
        if mount_type != lcow::MOUNT_TYPE {
            return Err(unsupported_rootfs_mounts(&config.rootfs_mounts));
        }

        let directory: PathBuf = config.bundle_path.join(LCOW_ROOTFS);
        log::info!("[{}] extracting the rootfs to {:?}", self.id, directory);
        // Record the directory before extracting to it, so that cleanup() removes it in any case.
        *self.rootfs_directory.lock().await = Some(directory.clone());
        extract_lcow_rootfs(source, options, &config.image_config, &directory)
    }

    /// Send an HTTP POST request to nanvixd and return the body of its reply.
    ///
    /// # Errors
    ///
    /// Fails if nanvixd cannot be reached, if the exchange does not complete within
    /// [`HTTP_TIMEOUT`], or if nanvixd replies with an error status.
    async fn http_post(
        &self,
        addr: &str,
        message_type: &str,
        body: &str,
    ) -> anyhow::Result<String> {
        let timeout: HttpTimeout = HttpTimeout::Exchange(HTTP_TIMEOUT);
        let response: String = http_request(addr, message_type, body, timeout).await?;
        let (ok, response_body) = parse_http_response(&response);

        // Check for HTTP error status.
        if !ok {
            let status_line: &str = response.lines().next().unwrap_or("unknown");
            anyhow::bail!("nanvixd HTTP error: {} body: {}", status_line, response_body.trim());
        }

        Ok(response_body.to_string())
    }

    /// Wait for nanvixd HTTP server to become ready.
    ///
    /// Races the TCP readiness probe against the daemon exit channel so that
    /// an early daemon crash is reported immediately instead of waiting for the
    /// full timeout.
    async fn wait_for_server(&self, addr: &str) -> anyhow::Result<()> {
        let deadline =
            tokio::time::Instant::now() + std::time::Duration::from_secs(SERVER_READY_TIMEOUT_SECS);

        let mut exit_rx = self.exit.lock().await.rx.clone();

        loop {
            if tokio::time::Instant::now() > deadline {
                anyhow::bail!(
                    "nanvixd HTTP server not ready after {}s at {}",
                    SERVER_READY_TIMEOUT_SECS,
                    addr
                );
            }

            tokio::select! {
                result = tokio::net::TcpStream::connect(addr) => {
                    match result {
                        Ok(_) => {
                            log::info!("[{}] nanvixd HTTP server is ready at {}", self.id, addr);
                            return Ok(());
                        },
                        Err(_) => {
                            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                        },
                    }
                },
                changed = exit_rx.changed() => {
                    if changed.is_ok() {
                        // The watcher of nanvixd recorded its exit.
                        if exit_rx.borrow().exit_status().is_some() {
                            anyhow::bail!(
                                "nanvixd daemon exited before HTTP server became ready at {}",
                                addr
                            );
                        }
                    } else {
                        anyhow::bail!(
                            "nanvixd exit channel closed before HTTP server became ready at {}",
                            addr
                        );
                    }
                },
            }
        }
    }
}

impl StdioPaths {
    /// Returns the paths that containerd names for the standard streams of a task. If it names none
    /// (null IO, as `ctr run --null-io` asks for), every stream gets the null device, as runc gives
    /// such a process, so that nanvixd discards the output instead of queueing it for a gateway that
    /// the shim never reads. A terminal is a single stream: the standard error of a task with a
    /// terminal goes to its standard output, as on a terminal, or nowhere without one, whatever
    /// containerd names for the standard error, which it never reads then, and which is left
    /// unchecked (`ctr run -t` names none, and the CRI of containerd a FIFO).
    ///
    /// # Errors
    ///
    /// Fails for a path that is not valid UTF-8, which the NEW request cannot carry, or that is a
    /// URI, such as the `file://` and `binary://` log URIs of containerd, which the shim does not
    /// support.
    fn of(config: &SandboxConfig) -> anyhow::Result<Self> {
        let path = |stream: &str, path: &Path| -> anyhow::Result<String> {
            let path: &str = path
                .to_str()
                .ok_or_else(|| anyhow::anyhow!("{stream} path is not valid UTF-8: {path:?}"))?;
            if is_uri(path) {
                anyhow::bail!(
                    "unsupported {stream} URI {path}: the shim supports FIFOs, named pipes, and \
                     files"
                );
            }
            Ok(path.to_string())
        };
        let stdin: String = path("stdin", &config.stdin)?;
        let stdout: String = path("stdout", &config.stdout)?;
        let stderr: String = if config.terminal {
            stdout.clone()
        } else {
            path("stderr", &config.stderr)?
        };
        let paths: Self = Self {
            stdin,
            stdout,
            stderr,
        };
        if paths == Self::default() {
            return Ok(Self {
                stdin: NULL_DEVICE.to_string(),
                stdout: NULL_DEVICE.to_string(),
                stderr: NULL_DEVICE.to_string(),
            });
        }
        Ok(paths)
    }
}

/// Returns whether `path` is a URI, such as the `file://` and `binary://` log URIs of containerd,
/// rather than a path: whether it starts with a scheme, as RFC 3986 defines it (a letter, and then
/// letters, digits, `+`, `-`, or `.`), of [`MIN_URI_SCHEME_LEN`] characters at least, and `://`. A
/// path that holds `://` further on (`/tmp/task://stdout`) is not a URI, and neither is a Windows
/// path that starts with its drive (`C:\x`, `C:/x`, or `C://x`).
fn is_uri(path: &str) -> bool {
    let Some((scheme, _)) = path.split_once("://") else {
        return false;
    };
    let mut chars: ::std::str::Chars<'_> = scheme.chars();
    scheme.len() >= MIN_URI_SCHEME_LEN
        && chars.next().is_some_and(|c: char| c.is_ascii_alphabetic())
        && chars.all(|c: char| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

#[async_trait]
impl WorkloadRuntime for StandaloneRuntime {
    async fn prepare(
        &self,
        config: &SandboxConfig,
        cancel: &CancellationToken,
    ) -> anyhow::Result<()> {
        log::info!("[{}] preparing standalone sandbox", self.id);

        // The standard streams of the task go to the endpoints that containerd names, which the
        // NEW request of start() passes to nanvixd.
        let stdio: StdioPaths = StdioPaths::of(config)?;

        // 0. Mount rootfs if containerd provided mount instructions. Nothing on Windows mounts the
        // image layers that an lcow-layer mount names: extract the files of the task instead.
        let (mut initrd_rootfs, mut ramfs_rootfs): (PathBuf, PathBuf) =
            (config.rootfs_path.clone(), config.rootfs_path.clone());
        if !config.rootfs_mounts.is_empty() && cfg!(windows) {
            (initrd_rootfs, ramfs_rootfs) = self.extract_rootfs(config).await?;
        } else if !config.rootfs_mounts.is_empty() {
            std::fs::create_dir_all(&config.rootfs_path)?;
            for (mount_type, source, options) in &config.rootfs_mounts {
                log::info!(
                    "[{}] mounting rootfs: type={} source={} options={:?}",
                    self.id,
                    mount_type,
                    source,
                    options,
                );
                #[cfg(unix)]
                {
                    use nix::mount::MsFlags;
                    nix::mount::mount(
                        Some(source.as_str()),
                        &config.rootfs_path,
                        Some(mount_type.as_str()),
                        MsFlags::empty(),
                        Some(options.join(",").as_str()),
                    )?;
                }
            }
        }

        // 1. Resolve initrd path against rootfs.
        let initrd_path: PathBuf =
            initrd_rootfs.join(config.image_config.initrd_path.trim_start_matches('/'));

        if !initrd_path.exists() {
            anyhow::bail!("initrd binary not found: {:?}", initrd_path);
        }

        // 2. If ramfs_root is set, build the FAT32 image.
        let ramfs_image: Option<PathBuf> =
            if let Some(ref ramfs_root) = config.image_config.ramfs_root {
                let ramfs_dir: PathBuf = ramfs_rootfs.join(ramfs_root.trim_start_matches('/'));

                if !ramfs_dir.exists() {
                    anyhow::bail!("ramfs directory not found: {:?}", ramfs_dir);
                }

                let img_path: PathBuf = config
                    .runtime_config
                    .temp_dir
                    .join(format!("{}.img", config.id));

                self.build_ramfs(&ramfs_dir, &img_path).await?;
                *self.ramfs_image.lock().await = Some(img_path.clone());
                Some(img_path)
            } else {
                None
            };

        // 3. Start nanvixd in HTTP mode.
        //
        // TODO: nanvixd should be started once per sandbox (in CreateSandbox), not per task.
        // Currently, the -ramfs flag is a global daemon argument, so we must start a new
        // nanvixd instance per task to pass the correct ramfs image. When the nanvixd HTTP
        // API supports per-application ramfs (e.g., via the NEW request body), move this
        // to the Sandbox API layer and reuse a single nanvixd instance across tasks.
        let http_addr: String = format!(
            "127.0.0.1:{}",
            portpicker::pick_unused_port()
                .ok_or_else(|| anyhow::anyhow!("no free TCP port available"))?
        );

        let mut cmd = tokio::process::Command::new(&self.config.kernel_path);
        cmd.arg("-http-addr").arg(&http_addr);

        // Derive the binary directory from the kernel_path so nanvixd can locate
        // kernel.elf regardless of the working directory.
        if let Some(bin_dir) = binary_directory(&self.config.kernel_path) {
            cmd.arg("-bin-dir").arg(bin_dir);
        }

        if let Some(ref ramfs) = ramfs_image {
            cmd.arg("-ramfs").arg(ramfs);
        }

        // The output of the application reaches containerd through the NEW request, so the guest
        // console goes wherever `extra_args` sends it (`-console-file`), or else to the standard
        // error of nanvixd, which the shim logs as it comes (see `log_daemon_output()`).
        cmd.args(&self.config.extra_args);

        cmd.stdin(Stdio::null());
        cmd.stdout(Stdio::piped());
        cmd.stderr(Stdio::piped());

        let mut child = cmd.spawn()?;
        let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
        // Record nanvixd at once, so that cleanup() can stop it. Without its identity, nothing
        // could stop it later, so stop it now.
        let daemon: NanvixProcess = match NanvixProcess::new(&child) {
            Ok(daemon) => daemon,
            Err(e) => {
                let _ = child.start_kill();
                return Err(e.context("failed to record nanvixd"));
            },
        };
        let daemon_pid: u32 = daemon.pid();
        log::info!(
            "[{}] nanvixd HTTP server started: pid={} addr={}",
            self.id,
            daemon_pid,
            http_addr
        );

        *self.daemon.lock().await = Some(daemon);
        *self.http_addr.lock().await = Some(http_addr.clone());

        // Spawn background task to detect daemon crash.
        let exit_tx = self.exit.lock().await.tx.clone();
        let id_clone = self.id.clone();
        tokio::spawn(async move {
            let (status, _, stderr) = tokio::join!(
                child.wait(),
                log_daemon_output(stdout, &id_clone, "stdout", 0),
                log_daemon_output(stderr, &id_clone, "stderr", DAEMON_STDERR_TAIL),
            );
            match status {
                Ok(status) if status.success() => {
                    log::info!("[{}] nanvixd daemon exited", id_clone);
                },
                Ok(status) => {
                    log::error!(
                        "[{}] nanvixd daemon exited unexpectedly ({}): {}",
                        id_clone,
                        status,
                        stderr.join(" | ")
                    );
                },
                Err(e) => {
                    log::error!("[{}] failed to wait for nanvixd daemon: {}", id_clone, e);
                },
            }
            // The exit status of nanvixd is not the one of the guest: for example, nanvixd exits 0
            // when a signal shuts it down.
            exit_tx.send_modify(ExitState::daemon_exited);
        });

        // Wait for the HTTP server to be ready, unless the shim is about to exit. nanvixd stays
        // recorded, so that cleanup() stops it.
        tokio::select! {
            ready = self.wait_for_server(&http_addr) => ready?,
            () = cancel.cancelled() => {
                log::warn!("[{}] cancelled while nanvixd starts", self.id);
                anyhow::bail!("cancelled while nanvixd was starting at {}", http_addr);
            },
        }

        // 4. Store prepared state.
        *self.sandbox.lock().await = Some(PreparedSandbox {
            initrd_path,
            initrd_args: config.image_config.initrd_args.clone(),
            _ramfs_image: ramfs_image,
            stdio,
            terminal: config.terminal,
        });

        log::info!("[{}] standalone sandbox prepared", self.id);
        Ok(())
    }

    async fn start(&self) -> anyhow::Result<u32> {
        // The task to start, which a cleanup() meanwhile deletes (see `exit`).
        let (exit_tx, http_addr): (watch::Sender<ExitState>, Option<String>) = {
            let exit = self.exit.lock().await;
            anyhow::ensure!(!exit.deleted, "task deleted");
            (exit.tx.clone(), self.http_addr.lock().await.clone())
        };

        let sandbox: PreparedSandbox = self
            .sandbox
            .lock()
            .await
            .clone()
            .ok_or_else(|| anyhow::anyhow!("sandbox not prepared — call prepare() first"))?;

        let http_addr: String =
            http_addr.ok_or_else(|| anyhow::anyhow!("nanvixd HTTP server not started"))?;

        log::info!("[{}] spawning application via nanvixd HTTP API", self.id);

        // Pack initrd_args into the program_args format expected by nanvixd.
        // Format: "arg1 arg2;ENV1=val1 ENV2=val2" (semicolon separates args from env).
        let program_args: String = sandbox.initrd_args.join(" ");

        let new_body: String = new_request_body(
            &self.id,
            &sandbox.initrd_path.to_string_lossy(),
            &program_args,
            &sandbox.stdio,
            sandbox.terminal,
        );

        let response: String = self.http_post(&http_addr, "NEW", &new_body).await?;

        // Parse the response to get user_vm_id.
        let parsed: serde_json::Value = serde_json::from_str(&response).map_err(|e| {
            anyhow::anyhow!("failed to parse NEW response: {} body: {}", e, response)
        })?;

        // user_vm_id can be either a plain integer or a nested object {"value": N}.
        let vm_id: u64 = parsed["user_vm_id"]
            .as_u64()
            .or_else(|| parsed["user_vm_id"]["value"].as_u64())
            .ok_or_else(|| anyhow::anyhow!("missing user_vm_id in NEW response: {}", response))?;

        log::info!("[{}] application spawned: user_vm_id={}", self.id, vm_id);

        // Spawn a background task that waits for the application to exit.
        //
        // nanvixd replies to the WAIT request once the application exits, with its exit status,
        // even if the KILL request of kill() stopped it. This request is in flight before kill()
        // can send its own, so that the failure of either leaves the exit status unknown while the
        // other is still in flight (see ExitState). As the application may run arbitrarily long,
        // no timeout bounds the reply. The VM belongs to the task only if cleanup() did not delete
        // the task while nanvixd created it: cleanup() then stopped nanvixd, and with it the VM.
        let collector: KillRequest = {
            let exit = self.exit.lock().await;
            if exit.deleted || !exit.tx.same_channel(&exit_tx) {
                log::warn!("[{}] task deleted while it started (user_vm_id={})", self.id, vm_id);
                anyhow::bail!("task deleted while it started");
            }
            *self.user_vm_id.lock().await = Some(vm_id);
            KillRequest::new(&exit_tx)
        };

        let id_clone = self.id.clone();
        let addr_clone = http_addr.clone();
        tokio::spawn(async move {
            // A failure is logged, and recorded when the request is dropped (see ExitState).
            let _ = collector
                .send(&id_clone, &addr_clone, vm_id, ExitRequest::Wait)
                .await;
        });

        // Return the daemon PID as the task PID.
        let pid: u32 = self
            .daemon
            .lock()
            .await
            .as_ref()
            .map(|p| p.pid())
            .unwrap_or(0);

        Ok(pid)
    }

    async fn kill(&self, signal: u32) -> anyhow::Result<()> {
        log::info!("[{}] killing standalone workload (signal={})", self.id, signal);

        // The VM of the task to kill, whose exit status the KILL request may get, or its daemon, if
        // it has no VM yet, which a cleanup() of the task could otherwise hand to the next task
        // meanwhile: hold the lock of the exit status until the daemon is signaled (see `exit`).
        let exit = self.exit.lock().await;
        anyhow::ensure!(!exit.deleted, "task deleted");
        let http_addr: Option<String> = self.http_addr.lock().await.clone();
        let Some((addr, id)) = http_addr.zip(*self.user_vm_id.lock().await) else {
            let mut proc_guard = self.daemon.lock().await;
            if let Some(ref mut proc) = *proc_guard {
                proc.kill(signal).await?;
            }
            return Ok(());
        };
        let request: KillRequest = KillRequest::new(&exit.tx);
        drop(exit);

        // nanvixd stops the VM at once for SIGKILL, and replies with exit status 128 + the signal
        // once the VM stopped. It delivers any other signal to the guest, which may handle it, and
        // replies once the guest acknowledges it, as kill(2) returns: the WAIT request of start()
        // then gets the exit status of the guest, and containerd escalates to SIGKILL if the guest
        // does not exit in time. Fail if nanvixd does not reply in time, instead of waiting for it.
        // The request itself keeps waiting, as it may still get the exit status of the guest.
        request
            .send_within(&self.id, &addr, id, signal, HTTP_TIMEOUT)
            .await?;

        Ok(())
    }

    async fn wait(&self) -> (u32, DateTime<Utc>) {
        log::info!("[{}] waiting for standalone workload", self.id);

        let mut rx = self.exit.lock().await.rx.clone();
        loop {
            if let Some(exit_code) = rx.borrow().exit_status() {
                return (exit_code, Utc::now());
            }
            if rx.changed().await.is_err() {
                return (1, Utc::now());
            }
        }
    }

    async fn cleanup(&self) -> anyhow::Result<()> {
        log::info!("[{}] cleaning up standalone sandbox", self.id);

        // Mark the task deleted first, so that a start() or kill() of the task in progress no
        // longer reaches it (see `exit`), but keep its exit status until the cleanup completes.
        let (http_addr, vm_id): (Option<String>, Option<u64>) = {
            let mut exit = self.exit.lock().await;
            exit.deleted = true;
            (self.http_addr.lock().await.clone(), *self.user_vm_id.lock().await)
        };

        // Release the gateway endpoint of the VM, which the WAIT request of start() leaves in
        // place, before killing nanvixd, which then could not remove its socket file.
        if let (Some(addr), Some(id)) = (http_addr, vm_id) {
            let (message_type, body): (&str, String) =
                exit_request(id, ExitRequest::Kill(CLEANUP_KILL_SIGNAL));
            let timeout: HttpTimeout = HttpTimeout::Exchange(CLEANUP_KILL_TIMEOUT);
            if let Err(e) = http_request(&addr, message_type, &body, timeout).await {
                log::warn!("[{}] failed to release the gateway of the VM: {:#}", self.id, e);
            }
        }

        // Kill daemon if still running.
        {
            let mut proc_guard = self.daemon.lock().await;
            if let Some(ref mut proc) = *proc_guard {
                if let Err(e) = proc.kill(9).await {
                    log::warn!("[{}] failed to stop nanvixd: {:#}", self.id, e);
                }
            }
            *proc_guard = None;
        }

        *self.http_addr.lock().await = None;
        *self.user_vm_id.lock().await = None;

        // Remove ramfs image.
        if let Some(path) = self.ramfs_image.lock().await.take() {
            if path.exists() {
                std::fs::remove_file(&path)?;
                log::info!("[{}] removed ramfs image: {:?}", self.id, path);
            }
        }

        // Remove the files that prepare() extracted, and forget them only then, for a retry.
        let rootfs_directory: Option<PathBuf> = self.rootfs_directory.lock().await.clone();
        if let Some(path) = rootfs_directory {
            if path.exists() {
                std::fs::remove_dir_all(&path)?;
                log::info!("[{}] removed extracted rootfs: {:?}", self.id, path);
            }
            *self.rootfs_directory.lock().await = None;
        }

        *self.sandbox.lock().await = None;
        *self.exit.lock().await = TaskExit::new();

        Ok(())
    }

    async fn state(&self) -> anyhow::Result<WorkloadState> {
        // Check if the exit status of the workload is known (see ExitState).
        let exit_code: Option<u32> = self.exit.lock().await.rx.borrow().exit_status();
        if let Some(code) = exit_code {
            return Ok(WorkloadState::Stopped {
                exit_code: code,
                exited_at: Utc::now(),
            });
        }

        // The application is running only after start() has assigned a user_vm_id.
        // The daemon being alive (after prepare) does not mean the app is running.
        if self.user_vm_id.lock().await.is_some() {
            let pid: u32 = self
                .daemon
                .lock()
                .await
                .as_ref()
                .map(|p| p.pid())
                .unwrap_or(0);
            Ok(WorkloadState::Running { pid })
        } else if self.sandbox.lock().await.is_some() {
            Ok(WorkloadState::Created)
        } else {
            Ok(WorkloadState::Stopped {
                exit_code: 0,
                exited_at: Utc::now(),
            })
        }
    }
}

impl TaskExit {
    /// Return the exit status of a new task, which is unknown.
    fn new() -> Self {
        let (tx, rx): (watch::Sender<ExitState>, watch::Receiver<ExitState>) =
            watch::channel(ExitState::default());
        Self {
            tx,
            rx,
            deleted: false,
        }
    }
}

impl ExitState {
    /// Return the exit status of the workload, once known.
    fn exit_status(&self) -> Option<u32> {
        self.exit_status
    }

    /// Record that a WAIT or KILL request is in flight.
    fn kill_started(&mut self) {
        self.pending += 1;
    }

    /// Record that a WAIT or KILL request ended, with the exit status of the guest if nanvixd
    /// replied with it, without it if nanvixd delivered the signal of a KILL request, or as a
    /// failure if nanvixd rejected it or could not be reached.
    fn kill_ended(&mut self, end: RequestEnd) {
        self.pending = self.pending.saturating_sub(1);
        match end {
            RequestEnd::ExitStatus(exit_status) => {
                self.exit_status = self.exit_status.or(Some(exit_status))
            },
            RequestEnd::Delivered => {},
            RequestEnd::Failed => self.failed = true,
        }
        self.settle();
    }

    /// Record that nanvixd exited.
    fn daemon_exited(&mut self) {
        self.failed = true;
        self.settle();
    }

    /// Make the exit status [`UNKNOWN_EXIT_STATUS`] if the exit status of the guest is lost.
    fn settle(&mut self) {
        if self.failed && self.pending == 0 {
            self.exit_status = self.exit_status.or(Some(UNKNOWN_EXIT_STATUS));
        }
    }
}

impl KillRequest {
    /// Record a WAIT or KILL request in flight.
    fn new(exit_state: &watch::Sender<ExitState>) -> Self {
        exit_state.send_modify(ExitState::kill_started);
        Self {
            exit_state: exit_state.clone(),
            end: RequestEnd::Failed,
        }
    }

    /// Send the WAIT or KILL request for a User VM to nanvixd, and wait for its reply, which may take
    /// arbitrarily long (see [`request_exit_status()`]). Dropping the request then records how it
    /// ended.
    ///
    /// # Errors
    ///
    /// Fails if nanvixd cannot be reached, if the connection fails, or if nanvixd closes the
    /// connection without replying, or if nanvixd rejects a KILL request, which then did not stop
    /// the VM. nanvixd rejecting a WAIT request is not a failure.
    async fn send(
        mut self,
        id: &str,
        addr: &str,
        vm_id: u64,
        request: ExitRequest,
    ) -> anyhow::Result<()> {
        self.end = request_exit_status(id, addr, vm_id, request).await?;
        Ok(())
    }

    /// Send the KILL request for a User VM to nanvixd, naming `signal`, from a background task, and
    /// wait at most `timeout` for it to end (see [`KillRequest::send()`]).
    ///
    /// The request outlives the wait, as it may still get the exit status of the guest, once the VM
    /// exits (see [`ExitState`]).
    ///
    /// # Errors
    ///
    /// Fails if the request fails, or if it does not end within `timeout`.
    async fn send_within(
        self,
        id: &str,
        addr: &str,
        vm_id: u64,
        signal: u32,
        timeout: Duration,
    ) -> anyhow::Result<()> {
        let (task_id, task_addr): (String, String) = (id.to_string(), addr.to_string());
        let kill: ExitRequest = ExitRequest::Kill(signal);
        let request: tokio::task::JoinHandle<anyhow::Result<()>> =
            tokio::spawn(async move { self.send(&task_id, &task_addr, vm_id, kill).await });

        match tokio::time::timeout(timeout, request).await {
            Ok(Ok(result)) => result,
            Ok(Err(e)) => {
                log::warn!("[{}] KILL request task failed: {}", id, e);
                Err(anyhow::anyhow!("KILL request to nanvixd at {} failed: {}", addr, e))
            },
            Err(_) => {
                log::warn!(
                    "[{}] no reply to KILL request from nanvixd at {} within {:?}, still waiting",
                    id,
                    addr,
                    timeout
                );
                Err(anyhow::anyhow!(
                    "timeout waiting for the reply to KILL request from nanvixd at {}",
                    addr
                ))
            },
        }
    }
}

impl Drop for KillRequest {
    fn drop(&mut self) {
        let end: RequestEnd = self.end;
        self.exit_state
            .send_modify(|state: &mut ExitState| state.kill_ended(end));
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Return the directory of the nanvixd executable that `kernel_path` names, if any.
///
/// A bare name, which the search path resolves, names no directory: nanvixd then looks for its
/// binaries in its own directory. Naming an empty one instead would make it look for them in its
/// working directory, which is the bundle of the task.
fn binary_directory(kernel_path: &Path) -> Option<&Path> {
    kernel_path
        .parent()
        .filter(|directory: &&Path| !directory.as_os_str().is_empty())
}

/// Log what nanvixd writes to its output `stream`, named `name`, for the task `id`, line by line as
/// it comes, and return the last `tail` lines of it once nanvixd closes it. nanvixd writes its log
/// there, and the guest console unless `extra_args` sends it elsewhere, for as long as the task
/// runs, so none of it may pile up in the shim: a line longer than [`DAEMON_OUTPUT_LINE_SIZE`] is
/// logged in pieces.
async fn log_daemon_output<R: tokio::io::AsyncRead + Unpin>(
    stream: Option<R>,
    id: &str,
    name: &str,
    tail: usize,
) -> Vec<String> {
    use tokio::io::{
        AsyncBufReadExt,
        AsyncReadExt,
        BufReader,
        Take,
    };

    let Some(stream) = stream else {
        return Vec::new();
    };
    let mut reader: BufReader<R> = BufReader::new(stream);
    let mut lines: VecDeque<String> = VecDeque::new();
    let mut line: Vec<u8> = Vec::new();
    loop {
        line.clear();
        let mut piece: Take<&mut BufReader<R>> = (&mut reader).take(DAEMON_OUTPUT_LINE_SIZE);
        match piece.read_until(b'\n', &mut line).await {
            Ok(0) => break,
            Ok(_) => {
                let text: String = String::from_utf8_lossy(&line).trim_end().to_string();
                log::debug!("[{}] nanvixd {}: {}", id, name, text);
                if tail > 0 {
                    if lines.len() == tail {
                        lines.pop_front();
                    }
                    lines.push_back(text);
                }
            },
            Err(e) => {
                log::warn!("[{}] failed to read the {} of nanvixd: {}", id, name, e);
                break;
            },
        }
    }
    lines.into()
}

/// Return the error with which `prepare()` rejects the rootfs `mounts` that containerd passes on
/// Windows, but for the single `lcow-layer` mount of the `windows-lcow` snapshotter: it names the
/// type of each mount, and the supported ways to run a task.
fn unsupported_rootfs_mounts(mounts: &[(String, String, Vec<String>)]) -> anyhow::Error {
    let types: Vec<String> = mounts
        .iter()
        .map(|(mount_type, _, _)| format!("{mount_type:?}"))
        .collect();
    let label: &str = if types.len() == 1 { "type" } else { "types" };
    anyhow::anyhow!(
        "rootfs mounts are not supported on Windows ({label}: {}), but for the single {:?} mount \
         of the windows-lcow snapshotter: run the task with it, or from an OCI spec whose \
         root.path names an unpacked Nanvix image, which needs no mounts (ctr run --config \
         <spec>; see doc/run-windows.md)",
        types.join(", "),
        lcow::MOUNT_TYPE
    )
}

/// Extract the initrd binary and the ramfs directory of `image` from the layers of the `lcow-layer`
/// mount of `source` with `options`, at their paths in the image, to the `initrd` and `ramfs`
/// directories of `directory` (created anew), and return these. Apart, a path of one cannot name a
/// file of the other on a case-insensitive file system; the paths must stay in them once joined.
fn extract_lcow_rootfs(
    source: &str,
    options: &[String],
    image: &NanvixImageConfig,
    directory: &Path,
) -> anyhow::Result<(PathBuf, PathBuf)> {
    for path in std::iter::once(&image.initrd_path).chain(&image.ramfs_root) {
        let relative: &Path = Path::new(path.trim_start_matches('/'));
        let valid: bool = relative
            .components()
            .all(|name: Component<'_>| matches!(name, Component::Normal(_) | Component::CurDir));
        anyhow::ensure!(valid, "invalid path in the image: {path}");
    }
    if directory.exists() {
        std::fs::remove_dir_all(directory)?;
    }
    let (initrd, ramfs): (PathBuf, PathBuf) = (directory.join("initrd"), directory.join("ramfs"));
    std::fs::create_dir_all(&initrd)?;
    std::fs::create_dir(&ramfs)?;
    let mut layers: Layers = Layers::from_mount(source, options)?;
    layers.extract(&image.initrd_path, &initrd)?;
    if let Some(ref ramfs_root) = image.ramfs_root {
        layers.extract(ramfs_root, &ramfs)?;
    }
    Ok((initrd, ramfs))
}

/// Build the body of the NEW request, which asks nanvixd to spawn `program` with `program_args` in a
/// User VM for the task `id`, with the host endpoints of `stdio` for its standard streams, each of
/// which the body names only if `stdio` has one, as `StdioPaths::of()` derives it, and with a
/// terminal for its console if `terminal` is set. The body escapes the characters that JSON strings
/// cannot hold as they are, such as backslashes of Windows paths and double quotes of arguments.
fn new_request_body(
    id: &str,
    program: &str,
    program_args: &str,
    stdio: &StdioPaths,
    terminal: bool,
) -> String {
    let mut body: serde_json::Value = serde_json::json!({
        "tenant_id": id,
        "app_name": id,
        "program": program,
        "program_args": program_args,
    });
    for (stream, path) in [
        ("stdin", &stdio.stdin),
        ("stdout", &stdio.stdout),
        ("stderr", &stdio.stderr),
    ] {
        if !path.is_empty() {
            body[stream] = serde_json::Value::from(path.as_str());
        }
    }
    if terminal {
        body["terminal"] = serde_json::Value::from(true);
    }
    body.to_string()
}

/// Send an HTTP POST request to nanvixd and return its raw reply: status line, headers, and body.
///
/// # Errors
///
/// Fails if nanvixd cannot be reached, if the connection fails, or if the exchange does not complete
/// within `timeout`. The error names the step that failed: connecting, sending the request, or
/// receiving the reply.
async fn http_request(
    addr: &str,
    message_type: &str,
    body: &str,
    timeout: HttpTimeout,
) -> anyhow::Result<String> {
    use tokio::{
        io::{
            AsyncReadExt,
            AsyncWriteExt,
        },
        net::TcpStream,
        time::Instant,
    };

    let (HttpTimeout::Exchange(duration) | HttpTimeout::Request(duration)) = timeout;
    let deadline: Instant = Instant::now() + duration;

    let mut stream: TcpStream = tokio::time::timeout_at(deadline, TcpStream::connect(addr))
        .await
        .map_err(|_| anyhow::anyhow!("timeout connecting to nanvixd at {}", addr))?
        .map_err(|e| anyhow::anyhow!("failed to connect to nanvixd at {}: {}", addr, e))?;

    let request: String = format!(
        "POST / HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\nX-NVX-Message-Type: \
         {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        addr,
        message_type,
        body.len(),
        body
    );

    tokio::time::timeout_at(deadline, stream.write_all(request.as_bytes()))
        .await
        .map_err(|_| {
            anyhow::anyhow!("timeout sending {} request to nanvixd at {}", message_type, addr)
        })?
        .map_err(|e| {
            anyhow::anyhow!("failed to send {} request to nanvixd at {}: {}", message_type, addr, e)
        })?;

    let mut response: Vec<u8> = Vec::new();
    let received: std::io::Result<usize> = match timeout {
        HttpTimeout::Exchange(_) => {
            tokio::time::timeout_at(deadline, stream.read_to_end(&mut response))
                .await
                .map_err(|_| {
                    anyhow::anyhow!(
                        "timeout waiting for the reply to {} request from nanvixd at {}",
                        message_type,
                        addr
                    )
                })?
        },
        HttpTimeout::Request(_) => stream.read_to_end(&mut response).await,
    };
    received.map_err(|e| {
        anyhow::anyhow!(
            "failed to receive the reply to {} request from nanvixd at {}: {}",
            message_type,
            addr,
            e
        )
    })?;

    Ok(String::from_utf8_lossy(&response).to_string())
}

/// Split the raw reply of nanvixd to an HTTP request into whether its status is 200 (OK) and its
/// body.
fn parse_http_response(response: &str) -> (bool, &str) {
    let ok: bool = response.starts_with("HTTP/1.1 200") || response.starts_with("HTTP/1.0 200");

    // Extract the body (after the blank line separating headers from body).
    let body_start: usize = response.find("\r\n\r\n").map(|i| i + 4).unwrap_or(0);

    (ok, &response[body_start..])
}

/// Send a WAIT or KILL request for a User VM to nanvixd, which replies once the VM exits, or once the
/// guest acknowledges the signal of a KILL request that nanvixd delivers, and return how the request
/// ended: with the exit status of the guest from its reply (see [`kill_exit_status`]), or without
/// one for a delivered signal (see [`delivered_signal`]). Connecting and sending the request must
/// complete within [`HTTP_TIMEOUT`], but the reply may take arbitrarily long.
///
/// # Errors
///
/// Fails if nanvixd cannot be reached, if the connection fails (see [`http_request()`]), if nanvixd
/// closes the connection without replying, or if nanvixd rejects a KILL request, which then neither
/// stopped the VM nor delivered its signal. nanvixd rejecting a WAIT request is not a failure.
async fn request_exit_status(
    id: &str,
    addr: &str,
    vm_id: u64,
    request: ExitRequest,
) -> anyhow::Result<RequestEnd> {
    let (message_type, body): (&str, String) = exit_request(vm_id, request);
    let timeout: HttpTimeout = HttpTimeout::Request(HTTP_TIMEOUT);
    let response: String = match http_request(addr, message_type, &body, timeout).await {
        Ok(response) => response,
        Err(e) => {
            log::warn!("[{}] {} request failed: {}", id, message_type, e);
            return Err(e);
        },
    };
    if response.is_empty() {
        let reason: String =
            format!("nanvixd at {} closed the {} request without replying", addr, message_type);
        log::warn!("[{}] {}", id, reason);
        anyhow::bail!(reason);
    }

    if matches!(request, ExitRequest::Kill(_)) && delivered_signal(&response) {
        log::info!("[{}] {} response: the guest acknowledged the signal", id, message_type);
        return Ok(RequestEnd::Delivered);
    }

    let guest_exit_status: Option<u32> = kill_exit_status(&response);
    let (ok, response_body) = parse_http_response(&response);
    log::info!(
        "[{}] {} response: {} (exit status of the guest: {:?})",
        id,
        message_type,
        response_body.trim(),
        guest_exit_status
    );
    if !ok && matches!(request, ExitRequest::Kill(_)) {
        anyhow::bail!("nanvixd at {} rejected the KILL request: {}", addr, response_body.trim());
    }

    Ok(match guest_exit_status {
        Some(exit_status) => RequestEnd::ExitStatus(exit_status),
        None => RequestEnd::Failed,
    })
}

/// Return the message type and the body of a WAIT or KILL request for a User VM.
fn exit_request(vm_id: u64, request: ExitRequest) -> (&'static str, String) {
    let mut body: serde_json::Value = serde_json::json!({ "user_vm_id": { "value": vm_id } });
    match request {
        ExitRequest::Wait => ("WAIT", body.to_string()),
        ExitRequest::Kill(signal) => {
            body["signal"] = serde_json::json!(signal);
            ("KILL", body.to_string())
        },
    }
}

/// Return whether the raw reply of nanvixd to a KILL request reports that the guest acknowledged the
/// signal of the request, which nanvixd delivered without stopping the VM: nanvixd accepted the
/// request, and its reply carries no exit code.
fn delivered_signal(response: &str) -> bool {
    let (ok, body) = parse_http_response(response);
    ok && serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .is_some_and(|reply| reply.is_object() && reply.get("exit_code").is_none())
}

/// Return the exit status of the guest from the raw reply of nanvixd to a WAIT or KILL request, or
/// `None` if nanvixd rejected the request or did not reply.
///
/// nanvixd replies to these requests once the VM exits, with the exit status of the guest, 128 + the
/// signal of the KILL request that stopped it, or a negative exit code if the VM failed, and it
/// rejects them with an error status, for example when no VM was started.
/// A failed VM, a body that is not JSON, and a body without an exit code leave the exit status of
/// the guest unknown: they yield [`UNKNOWN_EXIT_STATUS`], so that a failure is never reported as a
/// success.
fn kill_exit_status(response: &str) -> Option<u32> {
    let (ok, body) = parse_http_response(response);
    if !ok {
        return None;
    }

    Some(
        serde_json::from_str::<serde_json::Value>(body)
            .ok()
            .and_then(|reply| reply.get("exit_code")?.as_i64())
            .and_then(|exit_code| u32::try_from(exit_code).ok())
            .unwrap_or(UNKNOWN_EXIT_STATUS),
    )
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(test)]
mod tests;
