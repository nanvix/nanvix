// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use crate::environment::Status;
use ::tempfile::TempDir;

/// Writes a file below the root directory of a fake host, creating its parent directories.
fn write(root: &TempDir, path: &str, contents: &str) {
    let path: PathBuf = root.path().join(path);
    fs::create_dir_all(path.parent().expect("the path has a parent")).expect("create directories");
    fs::write(&path, contents).expect("write file");
}

/// Creates a well-configured fake host with four online CPUs, of which nanvix-bench uses two.
fn fake_host() -> TempDir {
    let root: TempDir = TempDir::new().expect("create fake root");
    for cpu in 0..4 {
        let governor: String = format!("sys/devices/system/cpu/cpu{cpu}/cpufreq/scaling_governor");
        write(&root, &governor, "performance\n");
    }
    write(&root, "sys/devices/system/cpu/online", "0-3\n");
    write(&root, "sys/devices/system/cpu/isolated", "\n");
    write(&root, "proc/self/task/1/status", "Name:\tnanvix-bench\nCpus_allowed_list:\t2-3\n");
    write(&root, "proc/stat", "cpu  100 5 50 800 20 3 2 1 7 0\ncpu0 100 5 50 800 20 3 2 1 7 0\n");
    write(&root, "dev/kvm", "");
    root
}

/// Runs the checks of a fake host, and returns their statuses.
fn statuses(root: &TempDir) -> Vec<Status> {
    checks(root.path(), Duration::ZERO)
        .iter()
        .map(|check| check.status)
        .collect()
}

#[test]
fn well_configured_host_passes() {
    // The CPU times of the fake host do not change during the sample, so the load is unknown.
    let expected: [Status; 4] = [Status::Ok, Status::Ok, Status::Ok, Status::Unknown];

    assert_eq!(statuses(&fake_host()), expected);
}

#[test]
fn poorly_configured_host_warns() {
    let root: TempDir = fake_host();
    write(&root, "sys/devices/system/cpu/cpu3/cpufreq/scaling_governor", "powersave\n");
    // A thread that was created before -hwloc pinned the main thread may run on any CPU.
    write(&root, "proc/self/task/2/status", "Cpus_allowed_list:\t0-63\n");
    fs::remove_file(root.path().join("dev/kvm")).expect("remove /dev/kvm");

    let checks: Vec<Check> = checks(root.path(), Duration::ZERO);

    let details: Vec<(Status, &str)> = checks
        .iter()
        .map(|check| (check.status, check.detail.as_str()))
        .collect();
    assert_eq!(
        details[..3],
        [
            (Status::Warning, "governor powersave on 1 of 4 CPUs"),
            // Offline CPUs in the affinity do not count.
            (Status::Warning, "not pinned: may run on all 4 CPUs"),
            (Status::Warning, "/dev/kvm does not exist"),
        ]
    );
}

#[test]
fn unreadable_governors_are_unknown_unless_another_one_warns() {
    let root: TempDir = fake_host();
    let governor: &str = "sys/devices/system/cpu/cpu3/cpufreq/scaling_governor";
    fs::remove_file(root.path().join(governor)).expect("remove governor");
    assert_eq!(check_governors(root.path()).status, Status::Unknown);

    write(&root, "sys/devices/system/cpu/cpu2/cpufreq/scaling_governor", "powersave\n");
    assert_eq!(check_governors(root.path()).status, Status::Warning);
}

#[test]
fn isolated_cpus_are_honored() {
    let root: TempDir = fake_host();
    write(&root, "sys/devices/system/cpu/isolated", "1-2\n");

    let check: Check = check_cpu_affinity(probe_affinity(root.path()), PIN_HINT);

    assert_eq!(
        (check.status, check.detail.as_str()),
        (Status::Warning, "may run on CPUs that are not isolated (1 of 2)")
    );
}

#[test]
fn missing_host_information_is_unknown() {
    let root: TempDir = TempDir::new().expect("create fake root");

    // A missing /dev/kvm means that KVM is not available.
    let expected: [Status; 4] = [
        Status::Unknown,
        Status::Unknown,
        Status::Warning,
        Status::Unknown,
    ];
    assert_eq!(statuses(&root), expected);
}

#[test]
fn cpu_times_are_read_from_proc_stat() {
    let root: TempDir = fake_host();

    // Guest time (7) is part of user time (100), so it does not count twice.
    assert_eq!(read_cpu_times(root.path()), Ok((161, 981)));

    write(&root, "proc/stat", "cpu  100 5 50\n");
    assert!(read_cpu_times(root.path()).is_err(), "the idle time is missing");
}
