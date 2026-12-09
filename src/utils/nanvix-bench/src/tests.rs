// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use ::std::{
    fs,
    path::PathBuf,
};
use ::tempfile::TempDir;

/// Returns the CPUs on which the calling thread may run.
fn current_thread_cpus() -> Vec<usize> {
    let status: String =
        fs::read_to_string("/proc/thread-self/status").expect("failed to read the thread status");
    let cpus: &str = status
        .lines()
        .find_map(|line| line.strip_prefix("Cpus_allowed_list:"))
        .expect("the thread status has no Cpus_allowed_list");
    hwloc::parse_cpu_mask(cpus.trim()).expect("malformed Cpus_allowed_list")
}

#[test]
fn runtime_threads_run_on_client_cpus() {
    // On hosts with several CPUs, a single CPU differs from the CPUs that the test thread inherits.
    let cpu: usize = *current_thread_cpus()
        .first()
        .expect("the test thread may run on no CPU");
    let tmp_dir: TempDir = TempDir::new().expect("failed to create a temporary directory");
    let hwloc_file: PathBuf = tmp_dir.path().join("hwloc.json");
    fs::write(&hwloc_file, format!(r#"{{"client_core_str": "{cpu}"}}"#))
        .expect("failed to write the hwloc file");
    let args: Args = Args::parse(vec![
        "nanvix-bench".to_string(),
        "-benchmark".to_string(),
        "boot-time".to_string(),
        "-hwloc".to_string(),
        hwloc_file.to_string_lossy().into_owned(),
    ])
    .expect("failed to parse the arguments");

    // This pins the test thread, which ends with the test.
    let runtime: Runtime = start_runtime(&args).expect("failed to start the runtime");

    // In-process benchmarks run each User VM in a task, on a worker thread, which spawns the thread
    // that runs the vCPU. Networking requests of the guest run on blocking threads.
    let (worker_cpus, vcpu_cpus, blocking_cpus): (Vec<usize>, Vec<usize>, Vec<usize>) = runtime
        .block_on(async {
            ::tokio::spawn(async {
                let vcpu_cpus: Vec<usize> = ::std::thread::spawn(current_thread_cpus)
                    .join()
                    .expect("the vCPU thread failed");
                let blocking_cpus: Vec<usize> = ::tokio::task::spawn_blocking(current_thread_cpus)
                    .await
                    .expect("the blocking task failed");
                (current_thread_cpus(), vcpu_cpus, blocking_cpus)
            })
            .await
            .expect("the task failed")
        });

    assert_eq!(worker_cpus, [cpu], "a worker thread is not pinned");
    assert_eq!(vcpu_cpus, [cpu], "a vCPU thread is not pinned");
    assert_eq!(blocking_cpus, [cpu], "a blocking thread is not pinned");
}
