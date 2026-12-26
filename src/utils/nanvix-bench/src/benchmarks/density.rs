// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Density benchmark.
//!
//! The standalone deployment hosts each user VM in a `nanvixd` process of its own, so the host
//! memory that a VM takes is the resident set size (RSS) of its `nanvixd` process: its working set
//! on Windows, and the `VmRSS` field of `/proc/<pid>/status` on Linux.
//!
//! Each iteration starts a batch of VMs at once, each in a `nanvixd` process of its own that runs
//! the echo program, and waits until every VM echoes a first request. The VMs are then idle: the
//! echo program waits for more input, which never comes. Once the VMs have stayed idle for
//! [`SETTLE_DELAY`], the RSS of every `nanvixd` process is sampled every [`RSS_SAMPLE_INTERVAL`],
//! until the RSS of no VM changes by more than [`STEADY_STATE_TOLERANCE_PERCENT`] percent from one
//! sample to the next. The last sample is the steady-state RSS of each VM. Closing the input of
//! every VM then shuts the batch down.

//==================================================================================================
// Imports
//==================================================================================================

use super::{
    CLEANUP_SLEEP_DURATION,
    print_latency_table,
};
use crate::{
    benchmark::Benchmark,
    counters::Recorder,
};
use ::anyhow::Result;
use ::indicatif::{
    ProgressBar,
    ProgressStyle,
};
use ::log::error;
use ::std::{
    path::{
        Path,
        PathBuf,
    },
    process::{
        ExitStatus,
        Stdio,
    },
    time::Instant,
};
use ::tokio::{
    io::{
        AsyncReadExt,
        AsyncWriteExt,
    },
    process::{
        Child,
        ChildStdin,
        ChildStdout,
        Command,
    },
    task::{
        JoinError,
        JoinSet,
    },
    time::{
        Duration,
        sleep,
        timeout,
        timeout_at,
    },
};
#[cfg(windows)]
use ::windows::Win32::{
    Foundation::HANDLE,
    System::ProcessStatus::{
        GetProcessMemoryInfo,
        PROCESS_MEMORY_COUNTERS,
    },
};

//==================================================================================================
// Constants
//==================================================================================================

/// Request that every VM echoes once it has booted, which shows that it is ready.
const READY_REQUEST: &[u8] = b"hello\n";

/// Maximum time from the start of a VM to the echo of its first request.
const READY_TIMEOUT: Duration = Duration::from_secs(120);

/// Time for which the VMs of a batch stay idle before their RSS is first sampled.
const SETTLE_DELAY: Duration = Duration::from_secs(1);

/// Time between two samples of the RSS of the VMs of a batch.
const RSS_SAMPLE_INTERVAL: Duration = Duration::from_millis(250);

/// Largest change, in percent, of the RSS of a VM from one sample to the next in a steady state.
const STEADY_STATE_TOLERANCE_PERCENT: u64 = 1;

/// Maximum time for the RSS of the VMs of a batch to reach a steady state, once they settled.
const STEADY_STATE_TIMEOUT: Duration = Duration::from_secs(30);

/// Maximum time for the `nanvixd` processes of a batch to exit once the inputs of their VMs are
/// closed.
const TEARDOWN_TIMEOUT: Duration = Duration::from_secs(30);

/// Number of bytes in a KiB.
#[cfg(windows)]
const BYTES_PER_KIB: u64 = 1024;

//==================================================================================================
// Structures
//==================================================================================================

/// Idle VM, hosted by a `nanvixd` process of its own.
struct IdleVm {
    /// `nanvixd` process that hosts the VM.
    nanvixd: Child,
    /// Input of the VM, which stays open so that the echo program waits for more input.
    stdin: ChildStdin,
    /// Output of the VM, which stays open so that `nanvixd` never writes to a closed pipe.
    stdout: ChildStdout,
}

/// Samples of the density benchmark.
#[derive(Default)]
struct DensitySamples {
    /// Steady-state RSS of each VM, in KiB.
    rss_kib: Vec<u128>,
    /// Sum of the steady-state RSS of the VMs of each batch, in KiB.
    total_rss_kib: Vec<u128>,
    /// Time from the start of each VM to the echo of its first request, in microseconds.
    vm_ready_us: Vec<u128>,
    /// Time from the start of each batch to the echo of the first request of its last VM, in
    /// microseconds.
    batch_ready_us: Vec<u128>,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl Benchmark {
    ///
    /// # Description
    ///
    /// Runs the density benchmark. Each iteration starts a batch of `vm_count` VMs at once,
    /// measures the steady-state RSS of each one, and shuts them down.
    ///
    /// # Parameters
    ///
    /// - `vm_count`: Number of VMs in each batch.
    /// - `recorder`: Recorder of the performance counters of each VM, from the start of its
    ///   `nanvixd` process to the echo of its first request.
    ///
    /// # Returns
    ///
    /// On success, returns empty, once it printed the results. On failure, returns an error: a
    /// binary is missing, or a VM failed to start, to reach a steady state, or to exit cleanly.
    ///
    pub async fn run_density(&mut self, vm_count: usize, mut recorder: Recorder) -> Result<()> {
        let nanvixd_bin: PathBuf = self.standalone_nanvixd_path();
        if !nanvixd_bin.exists() {
            let reason: String = format!("nanvixd binary not found at {}", nanvixd_bin.display());
            return Err(logged_error(reason));
        }
        let program: String = self.flavour.get_program(&self.binary_directory);
        if !Path::new(&program).exists() {
            return Err(logged_error(format!("benchmark program not found at {program}")));
        }

        let progress: ProgressBar = ProgressBar::new(
            u64::try_from(self.iterations)
                .map_err(|error| anyhow::anyhow!("iteration count exceeds u64: {error}"))?,
        );
        progress.set_style(
            ProgressStyle::default_bar()
                .template("{msg} [{bar:40.cyan/blue}] {pos}/{len} ({percent}%)")
                .map_err(|error| anyhow::anyhow!("error creating progress bar: {error}"))?
                .progress_chars("#>-"),
        );
        progress.set_message("Benchmark progress:");

        let mut samples: DensitySamples = DensitySamples::default();
        for _ in 0..self.iterations {
            self.run_density_batch(&nanvixd_bin, &program, vm_count, &mut samples, &mut recorder)
                .await?;
            progress.inc(1);
            sleep(Duration::from_millis(CLEANUP_SLEEP_DURATION)).await;
        }
        progress.finish();

        samples.print(vm_count);
        recorder.print("the nanvixd of each VM, from its start to its first echo")?;

        Ok(())
    }

    /// Runs a batch of `vm_count` VMs that run `program` in `nanvixd_bin`, and adds its samples to
    /// `samples`, and the counters of each VM to `recorder`. Every VM of the batch is shut down,
    /// even on failure.
    async fn run_density_batch(
        &self,
        nanvixd_bin: &Path,
        program: &str,
        vm_count: usize,
        samples: &mut DensitySamples,
        recorder: &mut Recorder,
    ) -> Result<()> {
        let start: Instant = Instant::now();
        let mut starting: JoinSet<Result<(IdleVm, u128, Instant, Recorder)>> = JoinSet::new();
        for _ in 0..vm_count {
            starting.spawn(start_vm(
                nanvixd_bin.to_path_buf(),
                program.to_string(),
                self.working_directory().to_path_buf(),
                recorder.fork(),
            ));
        }

        // On failure, dropping the set aborts the VMs that are still starting, and dropping a VM
        // kills its nanvixd process.
        let mut vms: Vec<IdleVm> = Vec::with_capacity(vm_count);
        let mut vm_ready_us: Vec<u128> = Vec::with_capacity(vm_count);
        let mut last_echo: Instant = start;
        while let Some(started) = starting.join_next().await {
            let (vm, ready_us, echoed, counters): (IdleVm, u128, Instant, Recorder) = started
                .map_err(|error: JoinError| {
                    logged_error(format!("failed to join the start of a VM: {error}"))
                })??;
            vms.push(vm);
            vm_ready_us.push(ready_us);
            last_echo = last_echo.max(echoed);
            recorder.merge(counters);
        }
        // The batch is ready at the echo of its last VM, before its counters are read and merged.
        let batch_ready_us: u128 = last_echo.duration_since(start).as_micros();

        let rss_result: Result<Vec<u64>> = sample_steady_state_rss(&mut vms).await;
        let teardown_result: Result<()> = stop_vms(vms).await;
        let rss_kib: Vec<u64> = match (rss_result, teardown_result) {
            (Ok(rss_kib), Ok(())) => rss_kib,
            (Err(error), Ok(())) | (Ok(_), Err(error)) => return Err(error),
            (Err(error), Err(teardown_error)) => {
                anyhow::bail!("{error}; additionally failed to shut the VMs down: {teardown_error}")
            },
        };

        samples.record(&rss_kib, vm_ready_us, batch_ready_us);

        Ok(())
    }
}

impl DensitySamples {
    /// Adds the samples of a batch: the steady-state RSS of each VM (in KiB), the time that each VM
    /// took to echo its first request, and the time that the whole batch took to echo them (both
    /// in microseconds).
    fn record(&mut self, rss_kib: &[u64], vm_ready_us: Vec<u128>, batch_ready_us: u128) {
        self.rss_kib
            .extend(rss_kib.iter().map(|&rss| u128::from(rss)));
        self.total_rss_kib
            .push(rss_kib.iter().map(|&rss| u128::from(rss)).sum());
        self.vm_ready_us.extend(vm_ready_us);
        self.batch_ready_us.push(batch_ready_us);
    }

    /// Prints the number of VMs in each batch and the mean RSS of a VM and of a batch, followed by
    /// percentile tables of the RSS and of the time that the VMs take to start.
    fn print(self, vm_count: usize) {
        println!("\nVMs per iteration: {vm_count}");
        println!("Mean RSS per VM: {} KiB", mean(&self.rss_kib));
        println!("Mean total RSS: {} KiB", mean(&self.total_rss_kib));

        print_latency_table(
            "Memory",
            "KiB",
            &mut [
                ("rss-per-vm", self.rss_kib),
                ("rss-total", self.total_rss_kib),
            ],
        );
        print_latency_table(
            "Spin-up",
            "us",
            &mut [
                ("vm-ready", self.vm_ready_us),
                ("batch-ready", self.batch_ready_us),
            ],
        );
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Starts a VM that runs `program` in a `nanvixd` process of its own, and waits until it echoes a
/// first request. Returns the idle VM, the time from the start of `nanvixd` to the echo, in
/// microseconds, the instant of the echo, and the `counters` of that process over the same span.
/// On failure, the `nanvixd` process is killed.
async fn start_vm(
    nanvixd_bin: PathBuf,
    program: String,
    working_directory: PathBuf,
    mut counters: Recorder,
) -> Result<(IdleVm, u128, Instant, Recorder)> {
    let start: Instant = Instant::now();
    let mut command: Command = Command::new(&nanvixd_bin);
    command
        .arg(::nanvixd::args::Args::OPT_SEPARATOR)
        .arg(&program)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .current_dir(&working_directory)
        .kill_on_drop(true);
    let mut nanvixd: Child = counters.spawn(&mut command).map_err(|error| {
        logged_error(format!("failed to start {}: {error}", nanvixd_bin.display()))
    })?;
    let mut stdin: ChildStdin = nanvixd
        .stdin
        .take()
        .ok_or_else(|| anyhow::anyhow!("failed to take nanvixd stdin"))?;
    let mut stdout: ChildStdout = nanvixd
        .stdout
        .take()
        .ok_or_else(|| anyhow::anyhow!("failed to take nanvixd stdout"))?;

    // The echo shows that the VM booted and that the echo program runs. Unlike in the cold-start
    // benchmark, the input stays open, so the echo program then waits for more input.
    let mut echo: Vec<u8> = vec![0u8; READY_REQUEST.len()];
    timeout(READY_TIMEOUT, async {
        stdin.write_all(READY_REQUEST).await?;
        stdin.flush().await?;
        stdout.read_exact(&mut echo).await
    })
    .await
    .map_err(|_| {
        logged_error(format!(
            "VM did not echo its first request within {}s",
            READY_TIMEOUT.as_secs()
        ))
    })?
    .map_err(|error| logged_error(format!("failed to echo the first request of a VM: {error}")))?;
    let echoed: Instant = Instant::now();
    let ready_us: u128 = echoed.duration_since(start).as_micros();
    counters.stop();
    if echo != READY_REQUEST {
        return Err(logged_error(format!("VM echoed {echo:?} instead of {READY_REQUEST:?}")));
    }

    Ok((
        IdleVm {
            nanvixd,
            stdin,
            stdout,
        },
        ready_us,
        echoed,
        counters,
    ))
}

/// Waits for the VMs of a batch to stay idle for [`SETTLE_DELAY`], and then samples their RSS
/// every [`RSS_SAMPLE_INTERVAL`] until it is steady (see [`is_steady()`]). Returns the last sample
/// (the RSS of each VM, in KiB, in the order of `vms`), or an error if a VM exits, if its RSS
/// cannot be read, or if the RSS is not steady within [`STEADY_STATE_TIMEOUT`].
async fn sample_steady_state_rss(vms: &mut [IdleVm]) -> Result<Vec<u64>> {
    sleep(SETTLE_DELAY).await;

    let deadline: Instant = Instant::now() + STEADY_STATE_TIMEOUT;
    let mut previous: Vec<u64> = sample_rss(vms)?;
    loop {
        sleep(RSS_SAMPLE_INTERVAL).await;
        let current: Vec<u64> = sample_rss(vms)?;
        if is_steady(&previous, &current) {
            return Ok(current);
        }
        if Instant::now() >= deadline {
            return Err(logged_error(format!(
                "the RSS of the VMs did not reach a steady state within {}s",
                STEADY_STATE_TIMEOUT.as_secs()
            )));
        }
        previous = current;
    }
}

/// Samples the RSS of each VM of a batch, in KiB, in the order of `vms`. Fails if a VM exited.
fn sample_rss(vms: &mut [IdleVm]) -> Result<Vec<u64>> {
    vms.iter_mut()
        .map(|vm: &mut IdleVm| {
            if let Some(status) = vm.nanvixd.try_wait()? {
                return Err(logged_error(format!(
                    "nanvixd exited while its VM was idle ({status})"
                )));
            }
            resident_set_size_kib(&vm.nanvixd)
        })
        .collect()
}

/// Tells whether the RSS of every VM changed by at most [`STEADY_STATE_TOLERANCE_PERCENT`] percent
/// from the `previous` sample to the `current` one, which cover the same VMs in the same order.
fn is_steady(previous: &[u64], current: &[u64]) -> bool {
    previous.len() == current.len()
        && previous
            .iter()
            .zip(current)
            .all(|(&before, &after): (&u64, &u64)| {
                u128::from(before.abs_diff(after)) * 100
                    <= u128::from(before) * u128::from(STEADY_STATE_TOLERANCE_PERCENT)
            })
}

/// Shuts the VMs of a batch down: closes the input of every VM, which makes its echo program and
/// then its `nanvixd` process exit, and waits for every `nanvixd` process. Returns the error of the
/// first one that does not exit cleanly within [`TEARDOWN_TIMEOUT`] of closing the inputs, and
/// kills the ones that still run then.
async fn stop_vms(vms: Vec<IdleVm>) -> Result<()> {
    // Close the input of every VM first, so that they all shut down at once, by a shared deadline.
    let stopping: Vec<(Child, ChildStdout)> = vms
        .into_iter()
        .map(|vm: IdleVm| {
            drop(vm.stdin);
            (vm.nanvixd, vm.stdout)
        })
        .collect();
    let deadline: ::tokio::time::Instant = ::tokio::time::Instant::now() + TEARDOWN_TIMEOUT;

    let mut result: Result<()> = Ok(());
    for (mut nanvixd, mut stdout) in stopping {
        let status: Result<ExitStatus> = timeout_at(deadline, async {
            // Drain the output, so that nanvixd never blocks on a full pipe while it exits.
            let mut output: Vec<u8> = Vec::new();
            stdout.read_to_end(&mut output).await?;
            nanvixd.wait().await
        })
        .await
        .map_err(|_| {
            logged_error(format!(
                "nanvixd did not exit within {}s of closing its input",
                TEARDOWN_TIMEOUT.as_secs()
            ))
        })
        .and_then(|status: ::std::io::Result<ExitStatus>| {
            status.map_err(|error| logged_error(format!("failed to wait for nanvixd: {error}")))
        });
        let exit_result: Result<()> = match status {
            Ok(status) if status.success() => Ok(()),
            Ok(status) => Err(logged_error(format!("nanvixd exited with {status}"))),
            Err(error) => Err(error),
        };
        if result.is_ok() {
            result = exit_result;
        }
    }

    result
}

/// Reads the RSS of a running process, in KiB, from the `VmRSS` field of `/proc/<pid>/status`.
#[cfg(target_os = "linux")]
fn resident_set_size_kib(process: &Child) -> Result<u64> {
    let pid: u32 = process
        .id()
        .ok_or_else(|| logged_error("nanvixd exited before its RSS was sampled".to_string()))?;
    let path: String = format!("/proc/{pid}/status");
    let status: String = ::std::fs::read_to_string(&path)
        .map_err(|error| logged_error(format!("failed to read {path}: {error}")))?;

    parse_vm_rss_kib(&status)
        .ok_or_else(|| logged_error(format!("{path} has no valid VmRSS field")))
}

/// Reads the RSS of a running process, in KiB: its working set, which `GetProcessMemoryInfo()`
/// reports.
#[cfg(windows)]
fn resident_set_size_kib(process: &Child) -> Result<u64> {
    let handle: HANDLE = match process.raw_handle() {
        Some(handle) => HANDLE(handle),
        None => return Err(logged_error("nanvixd exited before its RSS was sampled".to_string())),
    };
    let size: u32 = ::std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    let mut counters: PROCESS_MEMORY_COUNTERS = PROCESS_MEMORY_COUNTERS {
        cb: size,
        ..Default::default()
    };
    // SAFETY: `handle` is the handle of a running child process, which has every access right, and
    // `counters` is a writable buffer of `size` bytes.
    unsafe { GetProcessMemoryInfo(handle, &raw mut counters, size) }
        .map_err(|error| logged_error(format!("GetProcessMemoryInfo() failed: {error}")))?;

    Ok(counters.WorkingSetSize as u64 / BYTES_PER_KIB)
}

/// Parses the RSS of a process, in KiB, from the contents of its `/proc/<pid>/status` file, whose
/// `VmRSS` field gives it in kB (which procfs uses for KiB). Returns `None` if the field is missing
/// or malformed.
#[cfg(any(target_os = "linux", test))]
fn parse_vm_rss_kib(status: &str) -> Option<u64> {
    let mut fields: ::std::str::SplitWhitespace<'_> = status
        .lines()
        .find_map(|line: &str| line.strip_prefix("VmRSS:"))?
        .split_whitespace();
    let rss_kib: u64 = fields.next()?.parse().ok()?;

    (fields.next() == Some("kB") && fields.next().is_none()).then_some(rss_kib)
}

/// Returns the mean of `samples`, rounded to the nearest integer, or 0 if there are none.
fn mean(samples: &[u128]) -> u128 {
    let count: u128 = samples.len() as u128;
    if count == 0 {
        return 0;
    }

    (samples.iter().sum::<u128>() + count / 2) / count
}

/// Logs the reason of a failure of the benchmark, and returns it as an error.
fn logged_error(reason: String) -> ::anyhow::Error {
    error!("{reason}");
    ::anyhow::anyhow!(reason)
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(test)]
mod tests;
