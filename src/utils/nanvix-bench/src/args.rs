// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::benchmark::{
    BenchmarkFlavour,
    KERNEL_FILENAME,
};
use ::anyhow::Result;
use ::std::{
    path::{
        Path,
        PathBuf,
    },
    str::FromStr,
};

//==================================================================================================
// Structures
//==================================================================================================

pub struct Args {
    benchmark: BenchmarkFlavour,
    bin_directory: Option<PathBuf>,
    counters: bool,
    hwloc_file: Option<String>,
    iterations: usize,
    payload_size_override: Option<usize>,
    strict: bool,
    vm_count: usize,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl Args {
    const OPT_HELP: &'static str = "-help";
    const OPT_BENCHMARK: &'static str = "-benchmark";
    pub const OPT_BIN_DIRECTORY: &'static str = "-bin-dir";
    const OPT_COUNTERS: &'static str = "-counters";
    const OPT_HWLOC: &'static str = "-hwloc";
    const OPT_ITERATIONS: &'static str = "-iterations";
    const OPT_PAYLOAD_SIZE: &'static str = "-payload-size";
    pub const OPT_STRICT: &'static str = "-strict";
    const OPT_VMS: &'static str = "-vms";
    const WARM_START_VMM_PAYLOAD_PREFIX_SIZE: usize = ::std::mem::size_of::<u32>();
    /// Number of user VMs that each iteration of the density benchmark starts at once, unless
    /// `-vms` says otherwise.
    const DEFAULT_VM_COUNT: usize = 4;

    fn usage(program_name: &str) {
        let benchmarks: &str = "\
  boot-time              Measure raw user VM boot latency.
  cold-start             Measure start-up latency from client's perspective.
    cold-start-uvm         Measure User VM start-up through its first gateway response.
  density                Measure the steady-state host memory (RSS) of idle user VMs.
  snapshot-restore       Measure snapshot restore latency vs boot-time.
  syscall-bench          Measure system call latencies inside the guest.
  vfs-bench              Measure VFS operation latencies through vfsd on a dense ramfs.
    warm-start-gateway     Measure round-trip latency through the standalone gateway.
  warm-start-vmm         Measure raw round-trip latency inside the user VM.
  warm-start-socket      Measure round-trip latency over a guest TCP echo socket.";

        let help_option: String = format!(
            "  {}                              Show this help message and exit.\n",
            Self::OPT_HELP,
        );

        println!(
            "\
Nanvix Benchmarks - Benchmarking suite for Nanvix OS performance.

Usage:
  {program_name} {benchmark} [OPTIONS]

Benchmarks:
{benchmarks}

Options:
  {benchmark} <benchmark>             Select which benchmark to run (required).
  {bin_dir} <dir>                     Directory of the Nanvix binaries to run: the kernel, the \
             guest programs, and nanvixd (default: the directory of this program if it holds \
             {kernel}, or else the bin directory of the checkout in which it was built).
  {counters}                          Collect performance counters of the processes that host the \
             user VMs, and print their statistics to stderr (boot-time, cold-start, and \
             cold-start-uvm only).
  {hwloc} <hwloc.json>                Hardware locality configuration file for CPU \
             affinity/topology.
  {iterations} <num>                  Number of iterations to run (default: 100).
    {payload_size} <bytes>              Echo payload size for warm-start-gateway, warm-start-vmm, \
             and warm-start-socket benchmarks (warm-start-vmm counts its \
             {warm_start_vmm_prefix_size}-byte prefix; all sweep a range of sizes when omitted).
  {strict}                            Fail if an environment check reports a warning (default: \
             warn and run the benchmark).
  {vms} <num>                         Number of user VMs that each iteration of the density \
             benchmark starts at once (default: {default_vm_count}).
{help_option}

Environment checks run before the benchmark and print their report to stderr.

Examples:
  # Run the cold-start benchmark
  {program_name} {benchmark} cold-start

  # Run boot-time with a custom hwloc and 1000 iterations
  {program_name} {benchmark} boot-time {hwloc} hwloc.json {iterations} 1000

    # Run warm-start-gateway with a 1KiB payload
    {program_name} {benchmark} warm-start-gateway {payload_size} 1024

  # Run density with 10 iterations of 8 user VMs each
  {program_name} {benchmark} density {vms} 8 {iterations} 10
",
            program_name = program_name,
            benchmark = Self::OPT_BENCHMARK,
            bin_dir = Self::OPT_BIN_DIRECTORY,
            kernel = KERNEL_FILENAME,
            counters = Self::OPT_COUNTERS,
            hwloc = Self::OPT_HWLOC,
            iterations = Self::OPT_ITERATIONS,
            payload_size = Self::OPT_PAYLOAD_SIZE,
            strict = Self::OPT_STRICT,
            vms = Self::OPT_VMS,
            default_vm_count = Self::DEFAULT_VM_COUNT,
            warm_start_vmm_prefix_size = Self::WARM_START_VMM_PAYLOAD_PREFIX_SIZE,
            help_option = help_option,
        );
    }

    pub fn parse(args: Vec<String>) -> Result<Self> {
        let mut benchmark_str: String = String::new();
        let mut bin_directory: Option<PathBuf> = None;
        let mut counters: bool = false;
        let mut hwloc_file: Option<String> = None;
        let mut iterations: usize = 100;
        let mut payload_size: Option<usize> = None;
        let mut strict: bool = false;
        let mut vm_count: Option<usize> = None;

        let mut i: usize = 1;
        while i < args.len() {
            match args[i].as_str() {
                Self::OPT_HELP => {
                    Self::usage(args[0].as_str());
                    ::std::process::exit(0);
                },
                Self::OPT_BENCHMARK => {
                    i += 1;
                    if i >= args.len() {
                        Self::usage(args[0].as_str());
                        return Err(anyhow::anyhow!("missing value for: {}", Self::OPT_BENCHMARK));
                    }
                    benchmark_str = args[i].clone();
                },
                Self::OPT_BIN_DIRECTORY => {
                    i += 1;
                    if i >= args.len() {
                        Self::usage(args[0].as_str());
                        return Err(anyhow::anyhow!(
                            "missing value for: {}",
                            Self::OPT_BIN_DIRECTORY
                        ));
                    }
                    bin_directory = Some(PathBuf::from(&args[i]));
                },
                Self::OPT_COUNTERS => counters = true,
                Self::OPT_HWLOC => {
                    i += 1;
                    if i >= args.len() {
                        Self::usage(args[0].as_str());
                        return Err(anyhow::anyhow!("missing value for: {}", Self::OPT_HWLOC));
                    }

                    hwloc_file = Some(args[i].clone());
                },
                Self::OPT_ITERATIONS => {
                    i += 1;
                    if i >= args.len() {
                        Self::usage(args[0].as_str());
                        return Err(anyhow::anyhow!("missing value for: {}", Self::OPT_ITERATIONS));
                    }
                    iterations = args[i].parse::<usize>()?;
                },
                Self::OPT_PAYLOAD_SIZE => {
                    i += 1;
                    if i >= args.len() {
                        Self::usage(args[0].as_str());
                        return Err(anyhow::anyhow!(
                            "missing value for: {}",
                            Self::OPT_PAYLOAD_SIZE
                        ));
                    }
                    let parsed_payload_size: usize = args[i].parse::<usize>()?;
                    if parsed_payload_size == 0 {
                        Self::usage(args[0].as_str());
                        return Err(anyhow::anyhow!(
                            "{} must be a positive integer",
                            Self::OPT_PAYLOAD_SIZE,
                        ));
                    }
                    payload_size = Some(parsed_payload_size);
                },
                Self::OPT_STRICT => strict = true,
                Self::OPT_VMS => {
                    i += 1;
                    if i >= args.len() {
                        Self::usage(args[0].as_str());
                        return Err(anyhow::anyhow!("missing value for: {}", Self::OPT_VMS));
                    }
                    let parsed_vm_count: usize = args[i].parse::<usize>()?;
                    if parsed_vm_count == 0 {
                        Self::usage(args[0].as_str());
                        return Err(anyhow::anyhow!(
                            "{} must be a positive integer",
                            Self::OPT_VMS,
                        ));
                    }
                    vm_count = Some(parsed_vm_count);
                },
                arg => {
                    Self::usage(args[0].as_str());
                    return Err(anyhow::anyhow!("invalid argument: {arg}"));
                },
            }

            i += 1;
        }

        match BenchmarkFlavour::from_str(benchmark_str.as_str()) {
            Ok(benchmark) => {
                // Reject -payload-size when it would be silently ignored.
                if payload_size.is_some()
                    && !matches!(
                        benchmark,
                        BenchmarkFlavour::WarmStartGateway
                            | BenchmarkFlavour::WarmStartVMM
                            | BenchmarkFlavour::WarmStartSocket
                    )
                {
                    Self::usage(args[0].as_str());
                    return Err(anyhow::anyhow!(
                        "{benchmark} benchmark does not accept {}",
                        Self::OPT_PAYLOAD_SIZE,
                    ));
                }

                if let Some(payload_size) = payload_size
                    && matches!(benchmark, BenchmarkFlavour::WarmStartVMM)
                    && payload_size < Self::WARM_START_VMM_PAYLOAD_PREFIX_SIZE
                {
                    Self::usage(args[0].as_str());
                    return Err(anyhow::anyhow!(
                        "{benchmark} benchmark requires {} >= {} because the size includes the \
                         length prefix",
                        Self::OPT_PAYLOAD_SIZE,
                        Self::WARM_START_VMM_PAYLOAD_PREFIX_SIZE,
                    ));
                }

                // Reject -vms when it would be silently ignored.
                if vm_count.is_some() && !matches!(benchmark, BenchmarkFlavour::Density) {
                    Self::usage(args[0].as_str());
                    return Err(anyhow::anyhow!(
                        "{benchmark} benchmark does not accept {}",
                        Self::OPT_VMS,
                    ));
                }

                // Reject -counters for the benchmarks that do not collect them.
                if counters
                    && !matches!(
                        benchmark,
                        BenchmarkFlavour::BootTime
                            | BenchmarkFlavour::ColdStart
                            | BenchmarkFlavour::ColdStartUvm
                    )
                {
                    Self::usage(args[0].as_str());
                    return Err(anyhow::anyhow!(
                        "{benchmark} benchmark does not accept {}",
                        Self::OPT_COUNTERS,
                    ));
                }

                Ok(Self {
                    benchmark,
                    bin_directory,
                    counters,
                    hwloc_file,
                    iterations,
                    payload_size_override: payload_size,
                    strict,
                    vm_count: vm_count.unwrap_or(Self::DEFAULT_VM_COUNT),
                })
            },
            Err(_) => {
                Self::usage(args[0].as_str());
                Err(anyhow::anyhow!("invalid argument"))
            },
        }
    }

    pub fn benchmark(&self) -> BenchmarkFlavour {
        self.benchmark.clone()
    }

    /// Returns the directory of the Nanvix binaries given with `-bin-dir`, if any.
    pub fn bin_directory(&self) -> Option<&Path> {
        self.bin_directory.as_deref()
    }

    /// Returns whether to collect performance counters.
    pub fn counters(&self) -> bool {
        self.counters
    }

    pub fn hwloc_file(&self) -> Option<String> {
        self.hwloc_file.clone()
    }

    pub fn iterations(&self) -> usize {
        self.iterations
    }

    pub fn payload_size_override(&self) -> Option<usize> {
        self.payload_size_override
    }

    /// Returns whether warnings of the environment checks are fatal.
    pub fn strict(&self) -> bool {
        self.strict
    }

    /// Returns the number of user VMs that each iteration of the density benchmark starts at once.
    pub fn vm_count(&self) -> usize {
        self.vm_count
    }
}

#[cfg(test)]
mod tests;
