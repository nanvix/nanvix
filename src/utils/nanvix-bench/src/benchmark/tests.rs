// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use ::std::fs;
use ::tempfile::TempDir;

/// Every benchmark.
const FLAVOURS: [BenchmarkFlavour; 10] = [
    BenchmarkFlavour::BootTime,
    BenchmarkFlavour::ColdStart,
    BenchmarkFlavour::ColdStartUvm,
    BenchmarkFlavour::Density,
    BenchmarkFlavour::SnapshotRestore,
    BenchmarkFlavour::SyscallBench,
    BenchmarkFlavour::VfsBench,
    BenchmarkFlavour::WarmStartGateway,
    BenchmarkFlavour::WarmStartVMM,
    BenchmarkFlavour::WarmStartSocket,
];

/// Creates a directory that holds a kernel binary, like the `bin` directory of a build.
fn binary_directory() -> TempDir {
    let directory: TempDir = TempDir::new().expect("failed to create a temporary directory");
    fs::write(directory.path().join(KERNEL_FILENAME), b"").expect("failed to write the kernel");
    directory
}

/// Fallback directory of the tests in which another directory applies.
fn unexpected_fallback() -> PathBuf {
    panic!("the fallback directory was used")
}

#[test]
fn bin_dir_option_takes_precedence() {
    let bin_directory: TempDir = binary_directory();
    let executable_directory: TempDir = binary_directory();
    let executable: PathBuf = executable_directory.path().join("nanvix-bench");

    let resolved: PathBuf = resolve_binary_directory(
        Some(bin_directory.path()),
        Some(&executable),
        unexpected_fallback,
    )
    .expect("failed to resolve the binary directory");

    assert_eq!(resolved, bin_directory.path());
}

#[test]
fn bin_dir_option_without_kernel_is_rejected() {
    let directory: TempDir = TempDir::new().expect("failed to create a temporary directory");

    let error: anyhow::Error =
        match resolve_binary_directory(Some(directory.path()), None, unexpected_fallback) {
            Ok(resolved) => panic!("expected {} to be rejected", resolved.display()),
            Err(error) => error,
        };

    assert!(error.to_string().contains(KERNEL_FILENAME), "unexpected error: {error}");
}

#[test]
fn executable_directory_with_kernel_is_the_default() {
    // As when nanvix-bench runs from the bin directory of a build, wherever the build took place.
    let executable_directory: TempDir = binary_directory();
    let executable: PathBuf = executable_directory.path().join("nanvix-bench");

    let resolved: PathBuf = resolve_binary_directory(None, Some(&executable), unexpected_fallback)
        .expect("failed to resolve the binary directory");

    assert_eq!(resolved, executable_directory.path());
}

#[test]
fn checkout_is_the_default_of_an_executable_without_kernel() {
    // As when nanvix-bench runs from the target directory of Cargo.
    let executable_directory: TempDir =
        TempDir::new().expect("failed to create a temporary directory");
    let executable: PathBuf = executable_directory.path().join("nanvix-bench");

    let resolved: PathBuf =
        resolve_binary_directory(None, Some(&executable), checkout_binary_directory)
            .expect("failed to resolve the binary directory");

    assert_eq!(resolved, ::build_utils::find_workspace_root().join("bin"));
}

#[test]
fn artifacts_are_in_the_binary_directory() {
    let bin_directory: TempDir = binary_directory();
    let resolved: PathBuf =
        resolve_binary_directory(Some(bin_directory.path()), None, unexpected_fallback)
            .expect("failed to resolve the binary directory");

    for flavour in FLAVOURS {
        let benchmark: Benchmark = Benchmark {
            iterations: 1,
            payload_size_override: None,
            flavour: flavour.clone(),
            binary_directory: resolved.clone(),
        };
        let mut artifacts: Vec<PathBuf> = vec![
            PathBuf::from(benchmark.kernel_path()),
            PathBuf::from(flavour.get_program(&benchmark.binary_directory)),
            benchmark.standalone_nanvixd_path(),
        ];
        artifacts.extend(
            flavour
                .get_ramfs(&benchmark.binary_directory)
                .map(PathBuf::from),
        );

        for artifact in artifacts {
            assert_eq!(
                artifact.parent(),
                Some(bin_directory.path()),
                "{flavour}: {} is not in the binary directory",
                artifact.display()
            );
        }
        assert_eq!(
            Some(benchmark.working_directory()),
            bin_directory.path().parent(),
            "{flavour}: nanvixd does not run in the parent of the binary directory"
        );
    }
}
