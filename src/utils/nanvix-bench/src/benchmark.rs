// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::args::Args;
use ::anyhow::Result;
use ::log::error;
use ::std::{
    fmt,
    path::{
        Path,
        PathBuf,
    },
    str::FromStr,
};

//==================================================================================================
// Constants
//==================================================================================================

///
/// # Description
///
/// File name of the kernel binary, which every benchmark boots, either in-process or through
/// `nanvixd`. A directory that holds it is taken to hold the other Nanvix binaries too.
///
pub const KERNEL_FILENAME: &str = "kernel.elf";

//==================================================================================================
// Structures
//==================================================================================================

#[derive(Clone)]
pub enum BenchmarkFlavour {
    BootTime,
    ColdStart,
    ColdStartUvm,
    Density,
    SnapshotRestore,
    SyscallBench,
    VfsBench,
    WarmStartGateway,
    WarmStartVMM,
    WarmStartSocket,
}

impl BenchmarkFlavour {
    /// Returns `true` when this benchmark needs an initrd containing the guest daemon stack.
    pub fn needs_standalone_image(&self) -> bool {
        !matches!(
            self,
            BenchmarkFlavour::BootTime
                | BenchmarkFlavour::SnapshotRestore
                | BenchmarkFlavour::WarmStartVMM
        )
    }

    /// Returns the path of the guest program of this benchmark in the directory of the Nanvix
    /// binaries `bin_directory`.
    pub fn get_program(&self, bin_directory: &Path) -> String {
        // VMM benchmarks (boot-time, snapshot-restore, warm-start-vmm) spawn a VM directly
        // without nanvixd, so they always use the bare .elf binary. System benchmarks that need
        // the daemon stack use .initrd in standalone mode to bundle procd, memd, vfsd, and the
        // application binary.
        let ext: &str = if self.needs_standalone_image() {
            "initrd"
        } else {
            "elf"
        };
        match self {
            BenchmarkFlavour::BootTime => {
                format!("{}/noop-rust-nostd.{ext}", bin_directory.display())
            },
            BenchmarkFlavour::SnapshotRestore => {
                format!("{}/snapshot-rust-nostd.{ext}", bin_directory.display())
            },
            BenchmarkFlavour::SyscallBench => {
                format!("{}/syscall-bench-nostd.{ext}", bin_directory.display())
            },
            BenchmarkFlavour::VfsBench => {
                format!("{}/vfs-bench-nostd.{ext}", bin_directory.display())
            },
            BenchmarkFlavour::WarmStartSocket => {
                format!("{}/socket-echo-rust-nostd.{ext}", bin_directory.display())
            },
            _ => {
                format!("{}/echo-rust-nostd.{ext}", bin_directory.display())
            },
        }
    }

    /// Returns the path of the ramfs image of this benchmark in the directory of the Nanvix
    /// binaries `bin_directory`, if the benchmark requires one.
    pub fn get_ramfs(&self, bin_directory: &Path) -> Option<String> {
        match self {
            BenchmarkFlavour::VfsBench => {
                Some(format!("{}/{}", bin_directory.display(), vfs_bench_common::VFS_BENCH_IMG))
            },
            _ => None,
        }
    }
}

impl fmt::Display for BenchmarkFlavour {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            BenchmarkFlavour::BootTime => "boot-time",
            BenchmarkFlavour::ColdStart => "cold-start",
            BenchmarkFlavour::ColdStartUvm => "cold-start-uvm",
            BenchmarkFlavour::Density => "density",
            BenchmarkFlavour::SnapshotRestore => "snapshot-restore",
            BenchmarkFlavour::SyscallBench => "syscall-bench",
            BenchmarkFlavour::VfsBench => "vfs-bench",
            BenchmarkFlavour::WarmStartGateway => "warm-start-gateway",
            BenchmarkFlavour::WarmStartVMM => "warm-start-vmm",
            BenchmarkFlavour::WarmStartSocket => "warm-start-socket",
        };
        write!(f, "{}", s)
    }
}

impl FromStr for BenchmarkFlavour {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "boot-time" => Ok(BenchmarkFlavour::BootTime),
            "cold-start" => Ok(BenchmarkFlavour::ColdStart),
            "cold-start-uvm" => Ok(BenchmarkFlavour::ColdStartUvm),
            "density" => Ok(BenchmarkFlavour::Density),
            "snapshot-restore" => Ok(BenchmarkFlavour::SnapshotRestore),
            "syscall-bench" => Ok(BenchmarkFlavour::SyscallBench),
            "vfs-bench" => Ok(BenchmarkFlavour::VfsBench),
            "warm-start-gateway" => Ok(BenchmarkFlavour::WarmStartGateway),
            "warm-start-vmm" => Ok(BenchmarkFlavour::WarmStartVMM),
            "warm-start-socket" => Ok(BenchmarkFlavour::WarmStartSocket),
            _ => Err(format!("Invalid benchmark type: {}", s)),
        }
    }
}

pub struct Benchmark {
    pub iterations: usize,
    pub payload_size_override: Option<usize>,
    pub flavour: BenchmarkFlavour,
    /// Absolute path of the directory of the Nanvix binaries that the benchmark runs (see
    /// [`resolve_binary_directory()`]).
    pub binary_directory: PathBuf,
}

impl Benchmark {
    /// Returns the path of the kernel binary that the benchmark boots in-process.
    pub fn kernel_path(&self) -> String {
        format!("{}/{KERNEL_FILENAME}", self.binary_directory.display())
    }

    ///
    /// # Description
    ///
    /// Returns the working directory of the `nanvixd` processes that the benchmark spawns: the
    /// parent of the directory of the Nanvix binaries, such as the root of the checkout for its
    /// `bin` directory. `nanvixd` resolves relative paths against it, such as its default log
    /// directory, `./logs`.
    ///
    pub fn working_directory(&self) -> &Path {
        self.binary_directory
            .parent()
            .unwrap_or(&self.binary_directory)
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Resolves the directory of the Nanvix binaries that the benchmarks run: the kernel, the guest
/// programs and their images, and `nanvixd`. In order of precedence, this is:
///
/// 1. the directory given with `-bin-dir`, which must hold the kernel;
/// 2. the directory that contains the running executable, if it holds the kernel, as the `bin`
///    directory of a build does;
/// 3. the fallback directory, which is the `bin` directory of the checkout in which `nanvix-bench`
///    was compiled (see [`checkout_binary_directory()`]).
///
/// The directory is resolved when `nanvix-bench` runs rather than when it is compiled, so that the
/// `bin` directory of a build runs its own binaries even if it was moved, or if another build took
/// place at the same path since.
///
/// # Parameters
///
/// - `bin_directory`: Directory given with `-bin-dir`, if any.
/// - `executable`: Path of the running executable, if known.
/// - `fallback`: Returns the fallback directory. It is called only if neither of the other
///   directories applies.
///
/// # Returns
///
/// On success, returns the absolute path of the directory. On failure, returns an error: the
/// directory given with `-bin-dir` does not hold the kernel, or the path of the directory cannot be
/// made absolute.
///
pub fn resolve_binary_directory(
    bin_directory: Option<&Path>,
    executable: Option<&Path>,
    fallback: impl FnOnce() -> PathBuf,
) -> Result<PathBuf> {
    let directory: PathBuf = match bin_directory {
        Some(directory) if holds_kernel(directory) => directory.to_path_buf(),
        Some(directory) => {
            let reason: String = format!(
                "invalid {}: {} has no {KERNEL_FILENAME}",
                Args::OPT_BIN_DIRECTORY,
                directory.display()
            );
            error!("{reason}");
            anyhow::bail!(reason);
        },
        None => executable
            .and_then(Path::parent)
            .filter(|directory| holds_kernel(directory))
            .map_or_else(fallback, Path::to_path_buf),
    };

    ::std::path::absolute(&directory).map_err(|error| {
        let reason: String =
            format!("failed to make the path of {} absolute: {error}", directory.display());
        error!("{reason}");
        anyhow::anyhow!(reason)
    })
}

///
/// # Description
///
/// Returns the `bin` directory of the checkout in which `nanvix-bench` was compiled.
///
/// # Panics
///
/// Like [`build_utils::find_workspace_root()`], this function panics if that checkout no longer
/// exists. Only the fallback of [`resolve_binary_directory()`] needs it.
///
pub fn checkout_binary_directory() -> PathBuf {
    ::build_utils::find_workspace_root().join("bin")
}

///
/// # Description
///
/// Checks whether a directory holds the kernel binary. An empty path, which is the parent of a
/// bare file name, is not taken for the current directory.
///
/// # Parameters
///
/// - `directory`: Directory to check.
///
/// # Returns
///
/// `true` if the directory holds a file named [`KERNEL_FILENAME`], and `false` otherwise.
///
fn holds_kernel(directory: &Path) -> bool {
    !directory.as_os_str().is_empty() && directory.join(KERNEL_FILENAME).is_file()
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(test)]
mod tests;
