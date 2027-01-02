// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Configuration
//==================================================================================================

#![deny(clippy::all)]

//==================================================================================================
// Modules
//==================================================================================================

mod args;
mod benchmark;
mod benchmarks;
mod counters;
mod environment;

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    args::Args,
    benchmark::{
        Benchmark,
        BenchmarkFlavour,
        checkout_binary_directory,
        resolve_binary_directory,
    },
    counters::{
        Config,
        Recorder,
    },
    environment::EnvironmentReport,
};
use ::anyhow::Result;
use ::log::error;
use ::nanvix::{
    hwloc,
    hwloc::HwLoc,
};
use ::std::{
    fs::File,
    io::BufReader,
    path::PathBuf,
    time::Duration,
};
use ::tokio::runtime::Runtime;

//==================================================================================================
// Constants
//==================================================================================================

/// Default log-level (overridden by RUST_LOG environment variable if set).
const DEFAULT_LOG_LEVEL: &str = "error";

/// Maximum time to wait on exit for work that still runs on the Tokio runtime.
const RUNTIME_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(1);

/// Name of this package, used for logging and error messages.
const CARGO_PKG_NAME: &str = match option_env!("CARGO_PKG_NAME") {
    Some(cargo_pkg_name) => cargo_pkg_name,
    None => "nanvix-bench",
};

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Entry point for the benchmark client.
///
/// This function is synchronous, because the benchmark client must pin itself before it builds the
/// Tokio runtime (see [`start_runtime()`]).
///
/// # Returns
///
/// On success, returns empty. On failure, returns an error that describes why the benchmark could
/// not run.
///
fn main() -> Result<()> {
    // Run as the crash dumper that `install()` starts, if this is one, before anything else.
    #[cfg(target_os = "windows")]
    ::nanvix::uservm::crash_dump::run_dumper_if_requested();

    ::nanvix::log::init(false, DEFAULT_LOG_LEVEL, String::new(), None);

    // Write a minidump if this process crashes, when the environment asks for crash dumps. Some
    // benchmarks host User VMs in this process.
    #[cfg(target_os = "windows")]
    ::nanvix::uservm::crash_dump::install();

    match option_env!("RELEASE") {
        Some("yes") => {},
        Some(_) | None => {
            let reason: String =
                format!("{CARGO_PKG_NAME} requires Nanvix to be compiled with RELEASE=yes");
            error!("{reason}");
            anyhow::bail!(reason);
        },
    }

    match option_env!("LOG_LEVEL") {
        Some("panic") => {},
        Some(_) | None => {
            let reason: String =
                format!("{CARGO_PKG_NAME} requires Nanvix to be compiled with LOG_LEVEL=panic");
            error!("{reason}");
            anyhow::bail!(reason);
        },
    }

    let args: Args = Args::parse(::std::env::args().collect())?;
    if args.iterations() == 0 {
        let reason: String = format!("{CARGO_PKG_NAME} requires at least 1 iteration");
        error!("{reason}");
        anyhow::bail!(reason);
    }

    // Count this process, which hosts the VMs of the benchmarks that run no nanvixd, before it
    // starts other threads, so that they all inherit its counters.
    let mut counters: Recorder = Recorder::new(args.counters().then(Config::probe));
    if matches!(
        args.benchmark(),
        BenchmarkFlavour::BootTime
            | BenchmarkFlavour::SnapshotRestore
            | BenchmarkFlavour::WarmStartVMM
    ) {
        counters.count_current_process();
    }

    let runtime: Runtime = start_runtime(&args)?;
    let result: Result<()> = runtime.block_on(run(args, counters));
    // Do not wait for a worker that a User VM of this process left behind as it blocks in the host,
    // as dropping the runtime would.
    runtime.shutdown_timeout(RUNTIME_SHUTDOWN_TIMEOUT);
    result
}

///
/// # Description
///
/// Starts the Tokio runtime that runs the benchmarks.
///
/// If a hardware locality file is given, this function first pins the calling thread to the CPUs
/// of the benchmark client (on Unix hosts only, see [`hwloc::pin_main_thread()`]). Every thread of
/// the runtime, such as a worker thread or a blocking thread, and every thread that runs the vCPU
/// of an in-process User VM, is created by the calling thread or by a thread of the runtime, so it
/// inherits this CPU affinity. Tokio also sizes its worker pool to the CPUs on which the calling
/// thread may run, so by default, it starts one worker thread per pinned CPU.
///
/// # Parameters
///
/// - `args`: Parsed command-line arguments.
///
/// # Returns
///
/// On success, returns the runtime. On failure, returns an error: the benchmark client could not
/// be pinned, or the runtime could not be built.
///
fn start_runtime(args: &Args) -> Result<Runtime> {
    if let Some(hwloc_file_path) = args.hwloc_file() {
        pin_to_client_cpus(&hwloc_file_path)?;
    }

    ::tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| {
            let reason: String = format!("failed to build tokio runtime: {error}");
            error!("{reason}");
            ::anyhow::anyhow!(reason)
        })
}

///
/// # Description
///
/// Pins the calling thread to the CPUs of the benchmark client, which the `client_core_str` entry
/// of a hardware locality file lists.
///
/// # Parameters
///
/// - `hwloc_file_path`: Path to the hardware locality file.
///
/// # Returns
///
/// On success, returns empty. On failure, returns an error: the hardware locality file could not
/// be read or parsed, it has no `client_core_str` entry, or the calling thread could not be pinned.
///
fn pin_to_client_cpus(hwloc_file_path: &str) -> Result<()> {
    let hwloc_file: File = File::open(hwloc_file_path)?;
    let hwloc_reader: BufReader<File> = BufReader::new(hwloc_file);
    let hwloc: HwLoc = serde_json::from_reader(hwloc_reader)?;
    let Some(client_core_str) = hwloc.get_client_core_str() else {
        let reason: String = "hwloc file has no client_core_str entry".to_string();
        error!("{reason}");
        anyhow::bail!(reason);
    };
    hwloc::pin_main_thread(client_core_str.to_string())
}

///
/// # Description
///
/// Checks the host and runs the selected benchmark.
///
/// # Parameters
///
/// - `args`: Parsed command-line arguments.
/// - `counters`: Recorder of the performance counters of the benchmark.
///
/// # Returns
///
/// On success, returns empty. On failure, returns an error: the directory of the Nanvix binaries
/// could not be resolved, a report could not be printed, an environment check
/// reported a warning and `-strict` is set, or the benchmark failed.
///
async fn run(args: Args, counters: Recorder) -> Result<()> {
    let binary_directory: PathBuf = resolve_binary_directory(
        args.bin_directory(),
        ::std::env::current_exe().ok().as_deref(),
        checkout_binary_directory,
    )?;
    // Tell which binaries the benchmark runs. Like the environment report, this goes to stderr.
    eprintln!("Nanvix binaries: {}", binary_directory.display());

    // Check the host once the runtime has started its threads, so that the CPU affinity check
    // sees them. The report goes to stderr, because scripts parse the benchmark results from
    // stdout.
    let environment: EnvironmentReport = EnvironmentReport::collect();
    environment.print(&mut ::std::io::stderr())?;
    environment.enforce(args.strict())?;

    // Unavailable counters do not stop the benchmark, even with -strict.
    counters.print_report(&mut ::std::io::stderr())?;

    let mut benchmark: Benchmark = Benchmark {
        iterations: args.iterations(),
        payload_size_override: args.payload_size_override(),
        flavour: args.benchmark(),
        binary_directory,
    };

    let flavour: BenchmarkFlavour = benchmark.flavour.clone();
    let result: Result<()> = match flavour {
        BenchmarkFlavour::BootTime => benchmark.run_boot_time(counters).await,
        BenchmarkFlavour::ColdStart => benchmark.run_cold_start_standalone(counters).await,
        BenchmarkFlavour::ColdStartUvm => benchmark.run_cold_start_uvm(counters).await,
        BenchmarkFlavour::Density => benchmark.run_density(args.vm_count(), counters).await,
        BenchmarkFlavour::SnapshotRestore => benchmark.run_snapshot_restore(counters).await,
        BenchmarkFlavour::SyscallBench => benchmark.run_syscall_bench_standalone(counters).await,
        BenchmarkFlavour::VfsBench => benchmark.run_vfs_bench_standalone(counters).await,
        BenchmarkFlavour::WarmStartGateway => benchmark.run_warm_start_gateway(counters).await,
        BenchmarkFlavour::WarmStartVMM => benchmark.run_warm_start_vmm(counters).await,
        BenchmarkFlavour::WarmStartSocket => {
            benchmark.run_warm_start_socket_standalone(counters).await
        },
    };

    result.map_err(|error| {
        ::anyhow::anyhow!("error running benchmark {}: {error:?}", args.benchmark())
    })
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(all(test, target_os = "linux"))]
mod tests;
