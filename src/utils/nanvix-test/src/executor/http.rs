// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Modules
//==================================================================================================

mod stdio;

//==================================================================================================
// Imports
//==================================================================================================

use self::stdio::run_with_endpoints;
use super::snapshot_restore::{
    BIN_DIR,
    KERNEL_ELF_FILENAME,
    SNAPSHOT_AGE_DURATION_MS,
    SNAPSHOT_WORKLOAD_FLAG,
    SNAPSHOTS_DIR,
};
use crate::{
    DEFAULT_TENANT_ID,
    config::RunnerConfig,
    executor::WorkloadSpec,
    log_layout::{
        GuestLogTracker,
        RunnerLogPaths,
        TestLogLayout,
    },
    nanvixd::{
        NanvixdHttp,
        NanvixdHttpArgs,
    },
    port::resolve_http_port,
    uservm::{
        UserVm,
        UserVmArgs,
    },
};
use ::anyhow::Result;
use ::log::{
    error,
    trace,
    warn,
};
use ::std::{
    fs,
    io::ErrorKind,
    path::{
        Path,
        PathBuf,
    },
    time::{
        Duration,
        SystemTime,
        UNIX_EPOCH,
    },
};
use ::tokio::{
    task::JoinHandle,
    time::{
        sleep,
        timeout,
    },
};
use ::tokio_util::sync::CancellationToken;

//==================================================================================================
// Constants
//==================================================================================================

/// Maximum time for a KILL request to stop a workload, and for a pending WAIT request to complete
/// after that: far more than nanvixd needs, which stops the workload at once, to absorb slow hosts.
const KILL_TIMEOUT: Duration = Duration::from_secs(30);

/// Time that a workload has to exit once it acknowledged the signal of a KILL request, before it is
/// stopped with `SIGKILL`, as containerd does once the grace period of a stop expires.
const KILL_GRACE_PERIOD: Duration = Duration::from_secs(5);

/// Number of `SIGKILL`, the only signal of a KILL request that stops a workload at once.
const SIGKILL: u32 = 9;

/// Snapshot artifacts that the VMM writes under the snapshots directory: the memory of the VM, and
/// the state of the VM on KVM or on WHP.
const SNAPSHOT_ARTIFACTS: [&str; 3] = ["kernel.vmem", "kernel.kvm.json", "kernel.whp.cbor"];

//==================================================================================================
// Traits
//==================================================================================================

/// Stream of the gateway of a workload, which the unit tests replace with one of their own.
trait GatewaySource {
    /// Reads the next byte of the stream, or fails with the error that ends it.
    async fn read_byte(&mut self) -> ::std::io::Result<u8>;
}

//==================================================================================================
// Trait Implementations
//==================================================================================================

impl GatewaySource for UserVm {
    async fn read_byte(&mut self) -> ::std::io::Result<u8> {
        let mut byte: [u8; 1] = [0u8; 1];
        self.gateway_stream()
            .map_err(::std::io::Error::other)?
            .read_exact(&mut byte)
            .await?;
        Ok(byte[0])
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Tests a program in Nanvix using the HTTP executor.
///
/// # Parameters
///
/// - `runner_config`: Configuration required to spawn the Nanvix Daemon and User VMs.
/// - `iterations`: Number of times the start/run/stop cycle should execute.
/// - `workload`: Metadata that describes the workload path, arguments, and expectations.
/// - `kill_signal`: Signal of the KILL request that stops the workload once it produced its
///   expected output, if the workload is stopped instead of awaited (see [`kill_workload`]).
/// - `log_layout`: Layout that controls how runner/program logs are timestamped and stored.
/// - `extra_nanvixd_args`: Command-line arguments passed directly to nanvixd.
///
/// # Return Value
///
/// Returns `Ok(())` after each iteration successfully spawns the Nanvix Daemon, launches the User
/// VM, optionally injects the custom payload, validates the received bytes, and persists the
/// sanitized stdout capture; returns an error when any lifecycle step fails.
///
pub(crate) async fn test_with_http_executor(
    runner_config: &RunnerConfig,
    iterations: usize,
    workload: WorkloadSpec<'_>,
    kill_signal: Option<u32>,
    log_layout: &TestLogLayout,
    extra_nanvixd_args: &[String],
    cancellation_token: CancellationToken,
) -> Result<()> {
    tokio::select! {
        result = async {
            let program_path: String = workload.program_path().to_string();
            let request_payload: Option<Vec<u8>> = workload.input().map(|value| value.as_bytes().to_vec());
            let response_timeout: Duration =
                Duration::from_millis(runner_config.stream_collection_timeout_ms);
            let log_root: &Path = Path::new(runner_config.log_directory.as_str());
            let guest_log_tracker: GuestLogTracker = GuestLogTracker::capture(log_root)?;
            let execution_epoch_ms: u128 = match SystemTime::now().duration_since(UNIX_EPOCH) {
                Ok(duration) => duration.as_millis(),
                Err(error) => {
                    let reason: String = format!(
                        "failed to compute execution timestamp (program_path={}, error={error})",
                        program_path
                    );
                    error!("test_with_http_executor(): {reason}");
                    return Err(::anyhow::anyhow!(reason));
                },
            };

            let RunnerLogPaths {
                stdout: stdout_file_path,
                stderr: stderr_file_path,
            } = log_layout.allocate_runner_logs(None);

            // The Nanvix Daemon of a snapshot test restores the snapshot of the workload (see
            // `save_snapshot`), whose run logs as the iteration after the last one.
            let extra_nanvixd_args: Vec<String> = if workload.snapshot() {
                save_snapshot(
                    runner_config,
                    &workload,
                    log_layout,
                    &guest_log_tracker,
                    extra_nanvixd_args,
                    iterations,
                    response_timeout,
                )
                .await?
            } else {
                extra_nanvixd_args.to_vec()
            };

            // Resolve an available port, searching for alternatives if the configured port is in use.
            // Run in a blocking task to avoid stalling the Tokio runtime with synchronous bind calls.
            let ipv4_addr_clone: String = runner_config.ipv4_addr.clone();
            let port_num: u16 = runner_config.port_num;
            let resolved_port: u16 = ::tokio::task::spawn_blocking(move || {
                resolve_http_port(ipv4_addr_clone.as_str(), port_num)
            })
            .await
            .map_err(|e| {
                let reason: String = format!("port resolution task failed (error={e})");
                error!("test_with_http_executor(): {reason}");
                ::anyhow::anyhow!(reason)
            })??;

            // Propagate the resolved port so that the control-plane endpoint used by `UserVm::spawn`
            // matches the port `nanvixd` actually binds to when a fallback port is selected.
            let mut runner_config: RunnerConfig = runner_config.clone();
            runner_config.port_num = resolved_port;
            let runner_config: &RunnerConfig = &runner_config;

            let nanvixd_args: NanvixdHttpArgs = NanvixdHttpArgs::new(
                (stdout_file_path.as_path(), stderr_file_path.as_path()),
                (runner_config.ipv4_addr.as_str(), resolved_port),
                log_layout.test_directory(),
                &extra_nanvixd_args,
            )?;

            // Run tests within a scoped block to ensure logs are captured before moving them.
            {
                let _nanvixd_handle: NanvixdHttp = NanvixdHttp::spawn(runner_config, &nanvixd_args).await?;

                for iteration in 0..iterations {
                    let app_name: String = format!("{execution_epoch_ms}-{iteration}");
                    let uservm_args: UserVmArgs = UserVmArgs::new(
                        DEFAULT_TENANT_ID,
                        app_name.as_str(),
                        program_path.as_str(),
                        workload.program_args(),
                        workload.program_env(),
                    )?
                    .with_terminal(workload.terminal());

                    // A workload whose standard streams go through host endpoints has no gateway.
                    if let Some(expected_error) = workload.expected_error() {
                        let output: Vec<u8> = run_with_endpoints(
                            runner_config,
                            uservm_args,
                            &workload,
                            expected_error,
                            app_name.as_str(),
                            response_timeout,
                        ).await?;
                        log_layout.persist_program_output(iteration, output.as_slice())?;
                        continue;
                    }

                    let mut user_vm: UserVm = UserVm::spawn(runner_config, &uservm_args).await?;

                    if let Some(payload) = request_payload.as_ref() {
                        send_payload(&mut user_vm, payload.as_slice()).await?;
                    }

                    // A workload that is stopped keeps its input open, so that a workload that reads
                    // its input until the end keeps running.
                    if kill_signal.is_none() {
                        close_gateway_input(&mut user_vm).await?;
                    }

                    let expected_pattern: Option<&[u8]> = workload.expected_output().and_then(|value| {
                        if value.is_empty() {
                            None
                        } else {
                            Some(value.as_bytes())
                        }
                    });

                    let payload: Vec<u8> = receive_payload(
                            &mut user_vm,
                            expected_pattern,
                            workload.exact_output(),
                            response_timeout,
                            workload.expect_empty_output(),
                        ).await?;
                    if workload.expect_empty_output() && !payload.is_empty() {
                        let reason: String = format!(
                            "uservm produced unexpected stdout (bytes={:?}, len={})",
                            payload,
                            payload.len()
                        );
                        error!("test_with_http_executor(): {reason}");
                        return Err(::anyhow::anyhow!(reason));
                    }
                    log_layout.persist_program_output(iteration, payload.as_slice())?;

                    // Stop the User VM, or wait for it to exit, to get the exit code.
                    let exit_code: i32 = match kill_signal {
                        Some(signal) => kill_workload(&mut user_vm, signal).await?,
                        None => user_vm.wait().await?,
                    };

                    // Validate exit code.
                    if exit_code != workload.expected_exit_code() {
                        let expected: i32 = workload.expected_exit_code();
                        let reason: String = format!(
                            "exit code mismatch (expected={}, actual={}, program={}, iteration={})",
                            expected, exit_code, program_path, iteration
                        );
                        error!("test_with_http_executor(): {reason}");
                        return Err(::anyhow::anyhow!(reason));
                    }
                }
            }

            let last_iteration: usize = iterations.saturating_sub(1);
            guest_log_tracker.move_new_logs(log_layout.test_directory())?;
            log_layout.normalize_component_logs(last_iteration)?;

            Ok(())
        } => result,
        _ = cancellation_token.cancelled() => {
            error!("test_with_http_executor(): cancellation requested");
            Err(::anyhow::anyhow!("cancelled"))
        }
    }
}

///
/// # Description
///
/// Runs the workload of a snapshot test with `--snapshot`, under a Nanvix Daemon whose kernel takes
/// the snapshot that the workload requests, as the `snapshot-restore` executor does, until the
/// snapshot ends the User VM. The input of the workload stays open meanwhile, so that the snapshot
/// does not hold its end, and the snapshot then ages as in that executor.
///
/// # Parameters
///
/// - `runner_config`: Configuration required to spawn the Nanvix Daemon and the User VM.
/// - `workload`: Workload of the test.
/// - `log_layout`: Layout of the logs of the test.
/// - `guest_log_tracker`: Tracker of the component logs that the Nanvix Daemon writes.
/// - `extra_nanvixd_args`: Command-line arguments passed directly to nanvixd.
/// - `log_iteration`: Iteration whose logs are those of this run.
/// - `response_timeout`: Maximum time for the User VM to end.
///
/// # Return Value
///
/// Returns the command-line arguments of the Nanvix Daemon that restores the snapshot; returns an
/// error when a step fails, or when the User VM does not exit with status 0.
///
async fn save_snapshot(
    runner_config: &RunnerConfig,
    workload: &WorkloadSpec<'_>,
    log_layout: &TestLogLayout,
    guest_log_tracker: &GuestLogTracker,
    extra_nanvixd_args: &[String],
    log_iteration: usize,
    response_timeout: Duration,
) -> Result<Vec<String>> {
    // The Nanvix Daemon writes the snapshot under its working directory, where no snapshot of an
    // earlier run may stand in for the one of this run.
    let working_directory: &Path = Path::new(runner_config.working_directory.as_str());
    let snapshots_directory: PathBuf = working_directory.join(SNAPSHOTS_DIR);
    let mut prepared: ::std::io::Result<()> = fs::create_dir_all(&snapshots_directory);
    for artifact in SNAPSHOT_ARTIFACTS {
        if let Err(error) = fs::remove_file(snapshots_directory.join(artifact))
            && error.kind() != ErrorKind::NotFound
        {
            prepared = Err(error);
        }
    }
    if let Err(error) = prepared {
        let reason: String = format!(
            "failed to prepare snapshots directory (path={}, error={error})",
            snapshots_directory.display()
        );
        error!("save_snapshot(): {reason}");
        return Err(::anyhow::anyhow!(reason));
    }

    let mut runner_config: RunnerConfig = runner_config.clone();
    let (ipv4_addr, port_num): (String, u16) =
        (runner_config.ipv4_addr.clone(), runner_config.port_num);
    runner_config.port_num =
        ::tokio::task::spawn_blocking(move || resolve_http_port(ipv4_addr.as_str(), port_num))
            .await
            .map_err(|error| {
                let reason: String = format!("port resolution task failed (error={error})");
                error!("save_snapshot(): {reason}");
                ::anyhow::anyhow!(reason)
            })??;
    let mut save_args: Vec<String> = extra_nanvixd_args.to_vec();
    save_args.extend([
        "-kernel-args".to_string(),
        ::koptions::SNAPSHOT_TOKEN.to_string(),
    ]);
    let RunnerLogPaths { stdout, stderr } = log_layout.allocate_runner_logs(Some(log_iteration));
    let nanvixd_args: NanvixdHttpArgs = NanvixdHttpArgs::new(
        (stdout.as_path(), stderr.as_path()),
        (runner_config.ipv4_addr.as_str(), runner_config.port_num),
        log_layout.test_directory(),
        &save_args,
    )?;
    let nanvixd: NanvixdHttp = NanvixdHttp::spawn(&runner_config, &nanvixd_args).await?;

    let program_args: String = match workload.program_args() {
        Some(args) if !args.is_empty() => format!("{args} {SNAPSHOT_WORKLOAD_FLAG}"),
        _ => SNAPSHOT_WORKLOAD_FLAG.to_string(),
    };
    let uservm_args: UserVmArgs = UserVmArgs::new(
        DEFAULT_TENANT_ID,
        "snapshot",
        workload.program_path(),
        Some(program_args.as_str()),
        workload.program_env(),
    )?;
    let mut user_vm: UserVm = UserVm::spawn(&runner_config, &uservm_args).await?;
    let output: Vec<u8> =
        receive_payload(&mut user_vm, None, false, response_timeout, false).await?;
    let exit_code: i32 = user_vm.wait().await?;
    drop(user_vm);
    drop(nanvixd);
    log_layout.persist_program_output(log_iteration, output.as_slice())?;
    guest_log_tracker.move_new_logs(log_layout.test_directory())?;
    log_layout.normalize_component_logs(log_iteration)?;
    // The run must end by the snapshot, which holds the memory of the VM and its state.
    let saved: bool = snapshots_directory.join(SNAPSHOT_ARTIFACTS[0]).is_file()
        && SNAPSHOT_ARTIFACTS[1..]
            .iter()
            .any(|artifact| snapshots_directory.join(artifact).is_file());
    if exit_code != 0 || !saved {
        let reason: String =
            format!("snapshot save run exited with status {exit_code} (snapshot saved: {saved})");
        error!("save_snapshot(): {reason}");
        return Err(::anyhow::anyhow!(reason));
    }
    sleep(Duration::from_millis(SNAPSHOT_AGE_DURATION_MS)).await;

    let kernel: PathBuf = working_directory.join(BIN_DIR).join(KERNEL_ELF_FILENAME);
    let mut restore_args: Vec<String> = extra_nanvixd_args.to_vec();
    restore_args.extend([
        "-snapshot".to_string(),
        kernel.to_string_lossy().into_owned(),
    ]);
    Ok(restore_args)
}

///
/// # Description
///
/// Stops a workload with a KILL request, while a WAIT request waits for it, as the containerd shim
/// does to learn the exit code of the workload. The Nanvix Daemon delivers any signal but `SIGKILL`
/// to the workload, which may handle it, or ignore it: as containerd does, the workload then gets
/// [`KILL_GRACE_PERIOD`] to exit, after which it is stopped with `SIGKILL`.
///
/// # Parameters
///
/// - `user_vm`: Handle to the User VM that runs the workload.
/// - `signal`: Signal that the KILL request names.
///
/// # Return Value
///
/// Returns the exit code that the workload chose, or that both the last KILL request and the WAIT
/// request report; returns an error when a request fails, does not complete within
/// [`KILL_TIMEOUT`], or when the requests report different exit codes.
///
async fn kill_workload(user_vm: &mut UserVm, signal: u32) -> Result<i32> {
    // Dropping the handle would send another KILL request, which may never get a reply either, if
    // a request fails or the run is cancelled: leave the User VM to the Nanvix Daemon, which tears
    // it down when it exits.
    user_vm.disown();
    let mut wait_task: JoinHandle<Result<i32>> = user_vm.spawn_wait();
    let mut stop_signal: u32 = signal;
    if signal != SIGKILL {
        match timeout(KILL_TIMEOUT, user_vm.signal(signal)).await {
            Ok(Ok(None)) => {
                if let Ok(waited) = timeout(KILL_GRACE_PERIOD, &mut wait_task).await {
                    return waited.map_err(|error| {
                        ::anyhow::anyhow!("WAIT request failed (signal={signal}, error={error})")
                    })?;
                }
                stop_signal = SIGKILL;
            },
            // The workload exited before it got the signal: the next request reports its exit code.
            Ok(Ok(Some(_))) => {},
            delivered => {
                let reason: String = format!(
                    "KILL request did not deliver the signal within {KILL_TIMEOUT:?} \
                     (signal={signal}, result={delivered:?})"
                );
                error!("kill_workload(): {reason}");
                return Err(::anyhow::anyhow!(reason));
            },
        }
    }
    let killed: Result<Result<i32>, _> =
        timeout(KILL_TIMEOUT, user_vm.terminate(Some(stop_signal))).await;
    let waited: Result<Result<Result<i32>, _>, _> = timeout(KILL_TIMEOUT, wait_task).await;
    match (killed, waited) {
        (Ok(Ok(exit_code)), Ok(Ok(Ok(wait_exit_code)))) if exit_code == wait_exit_code => {
            Ok(exit_code)
        },
        (killed, waited) => {
            let reason: String = format!(
                "KILL request did not stop the workload, or the WAIT request did not report the \
                 same exit code, within {KILL_TIMEOUT:?} (signal={stop_signal}, kill={killed:?}, \
                 wait={waited:?})"
            );
            error!("kill_workload(): {reason}");
            Err(::anyhow::anyhow!(reason))
        },
    }
}

///
/// # Description
///
/// Writes the provided payload to the User VM gateway stream.
///
/// # Parameters
///
/// - `user_vm`: Handle to the running User VM gateway stream.
/// - `payload`: Bytes forwarded to the workload over the gateway stream.
///
/// # Return Value
///
/// Returns `Ok(())` after the bytes are written successfully. A `BrokenPipe` or `ConnectionReset`
/// error is treated as success because it means the guest closed the gateway before consuming its
/// input (for example, a workload that exits or faults before reading stdin); the workload's real
/// expectations are validated later via the collected output and exit code. Any other write
/// failure is returned as an error.
///
pub(super) async fn send_payload(user_vm: &mut UserVm, payload: &[u8]) -> Result<()> {
    trace!("send_payload(): payload_len={}, payload={:?}", payload.len(), payload);
    if let Err(error) = user_vm.gateway_stream()?.write_all(payload).await {
        match error.kind() {
            // The guest closed the gateway before consuming its input. Mirror the read path
            // (collect_payload) and the terminal executor (send_interactive_input),
            // which also tolerate a peer that closes early.
            ErrorKind::BrokenPipe | ErrorKind::ConnectionReset => {
                warn!(
                    "send_payload(): gateway closed before payload was sent (error_kind={:?}, \
                     error={error})",
                    error.kind()
                );
            },
            _ => {
                error!("send_payload(): failed to send payload (error={error})");
                return Err(error.into());
            },
        }
    }

    Ok(())
}

///
/// # Description
///
/// Signals end-of-input to the running User VM by shutting down the gateway write half.
///
/// # Return Value
///
/// Returns `Ok(())` when the shutdown succeeds. A `BrokenPipe` or `ConnectionReset` error is
/// treated as success because the guest already closed the gateway (for example, a workload that
/// exits or faults before reading stdin). Any other shutdown failure is returned as an error.
///
async fn close_gateway_input(user_vm: &mut UserVm) -> Result<()> {
    if let Err(error) = user_vm.gateway_stream()?.shutdown_write().await {
        match error.kind() {
            // The guest already closed the gateway, so shutting down the write half is a no-op
            // from the test's perspective. Tolerate it like send_payload and the read path.
            ErrorKind::BrokenPipe | ErrorKind::ConnectionReset => {
                warn!(
                    "close_gateway_input(): gateway already closed (error_kind={:?}, \
                     error={error})",
                    error.kind()
                );
            },
            _ => {
                let reason: String =
                    format!("failed to shutdown uservm gateway write half (error={error})");
                error!("close_gateway_input(): {reason}");
                return Err(::anyhow::anyhow!(reason));
            },
        }
    }

    Ok(())
}

///
/// # Description
///
/// Reads a payload from the User VM gateway stream and returns the captured bytes.
///
/// # Parameters
///
/// - `user_vm`: Handle to the running User VM gateway stream.
/// - `expected_pattern`: Byte pattern that must appear in the payload.
/// - `exact_output`: Whether the payload, read until the gateway closes, must be the pattern.
/// - `timeout_duration`: Maximum time allowed while waiting for the expected payload.
/// - `expect_empty_output`: Indicates whether EOF/connection reset should map to an empty payload.
///
/// # Return Value
///
/// Returns the captured bytes when the read succeeds; returns an error on socket read failures,
/// pattern mismatches, or timeout expiration.
///
pub(super) async fn receive_payload(
    user_vm: &mut UserVm,
    expected_pattern: Option<&[u8]>,
    exact_output: bool,
    timeout_duration: Duration,
    expect_empty_output: bool,
) -> Result<Vec<u8>> {
    match timeout(
        timeout_duration,
        collect_payload(user_vm, expected_pattern, exact_output, expect_empty_output),
    )
    .await
    {
        Ok(result) => result,
        Err(_elapsed) => {
            let reason: String = match expected_pattern {
                Some(pattern) => format!(
                    "uservm payload timed out (timeout_ms={}, expected_pattern={:?})",
                    timeout_duration.as_millis(),
                    pattern
                ),
                None => format!(
                    "uservm payload timed out (timeout_ms={}, expectation=none)",
                    timeout_duration.as_millis()
                ),
            };
            error!("receive_payload(): {reason}");
            Err(::anyhow::anyhow!(reason))
        },
    }
}

///
/// # Description
///
/// Collects bytes from the User VM gateway stream until the expected pattern is observed, or,
/// for an exact output, until the stream closes.
///
/// # Parameters
///
/// - `source`: Stream of the User VM gateway.
/// - `expected_pattern`: Byte sequence that must appear in the collected payload.
/// - `exact_output`: Whether the payload, read until the stream closes, must be the pattern.
/// - `expect_empty_output`: Allows EOF/connection-reset to be treated as empty output when set.
///
/// # Return Value
///
/// Returns the captured bytes when the expected pattern is found or the stream closes; returns an
/// error on socket failures, when the pattern never appears, or when an exact output differs.
///
async fn collect_payload(
    source: &mut impl GatewaySource,
    expected_pattern: Option<&[u8]>,
    exact_output: bool,
    expect_empty_output: bool,
) -> Result<Vec<u8>> {
    trace!(
        "collect_payload(): expected_len={}, expected_pattern={:?}, exact_output={exact_output}",
        expected_pattern.map_or(0, |pattern| pattern.len()),
        expected_pattern
    );
    // An exact output is the whole stream, which closes as the workload exits: it is read to its
    // end, instead of up to the first copy of the pattern.
    let expected: &[u8] = expected_pattern.unwrap_or_default();
    let expected_pattern: Option<&[u8]> = expected_pattern.filter(|_| !exact_output);
    let mut response_payload: Vec<u8> = Vec::new();
    let mut pattern_found: bool = expected_pattern.is_none();

    loop {
        match source.read_byte().await {
            Ok(byte) => {
                response_payload.push(byte);
            },
            Err(error) => match error.kind() {
                ErrorKind::UnexpectedEof | ErrorKind::ConnectionReset | ErrorKind::BrokenPipe => {
                    if expect_empty_output {
                        if response_payload.is_empty() && expected_pattern.is_none() {
                            trace!(
                                "collect_payload(): gateway closed with expected empty payload \
                                 (error_kind={:?})",
                                error.kind()
                            );
                        } else if !response_payload.is_empty() {
                            warn!(
                                "collect_payload(): gateway closed after emitting unexpected \
                                 payload (error_kind={:?}, response_len={})",
                                error.kind(),
                                response_payload.len()
                            );
                        }
                    }
                    break;
                },
                _ => {
                    error!("collect_payload(): failed to read payload (error={error})");
                    return Err(error.into());
                },
            },
        }

        if let Some(pattern) = expected_pattern
            && response_payload.ends_with(pattern)
        {
            pattern_found = true;
            break;
        }
    }

    if let Some(pattern) = expected_pattern
        && !pattern_found
    {
        let reason: String = format!(
            "echo payload mismatch (expected_pattern={:?}, received={:?})",
            pattern, response_payload
        );
        error!("collect_payload(): {reason}");
        return Err(::anyhow::anyhow!(reason));
    }

    if exact_output && response_payload != expected {
        let reason: String = format!(
            "uservm payload is not exactly the expected output (expected={:?}, received={:?})",
            String::from_utf8_lossy(expected),
            String::from_utf8_lossy(&response_payload)
        );
        error!("collect_payload(): {reason}");
        return Err(::anyhow::anyhow!(reason));
    }

    trace!(
        "collect_payload(): response_len={}, response={:?}",
        response_payload.len(),
        response_payload
    );

    Ok(response_payload)
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(test)]
mod tests;
