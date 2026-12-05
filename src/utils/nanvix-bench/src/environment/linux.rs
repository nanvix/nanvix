// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::{
    CPU_FREQUENCY_CHECK,
    Check,
    CpuAffinity,
    HYPERVISOR_CHECK,
    check_background_load,
    check_cpu_affinity,
    sample_cpu_utilization,
};
use ::nanvix::hwloc;
use ::std::{
    collections::{
        BTreeMap,
        BTreeSet,
    },
    fs,
    io::ErrorKind,
    path::{
        Path,
        PathBuf,
    },
    time::Duration,
};

/// Frequency governor that keeps CPUs at their highest frequency.
const PERFORMANCE_GOVERNOR: &str = "performance";

/// Remediation hint for nanvix-bench running on every CPU. `-hwloc` pins only the main thread, so
/// it does not restrict the threads that already exist.
const PIN_HINT: &str =
    "launch nanvix-bench with taskset -c, ideally on CPUs isolated with isolcpus=";

/// Runs the environment checks of the Linux host whose procfs, sysfs, and `/dev/kvm` lie below
/// `root` (`/` except in tests), sampling the background load for `interval`.
pub(super) fn checks(root: &Path, interval: Duration) -> Vec<Check> {
    vec![
        check_governors(root),
        check_cpu_affinity(probe_affinity(root), PIN_HINT),
        check_kvm(root),
        check_background_load(sample_cpu_utilization(|| read_cpu_times(root), interval)),
    ]
}

/// Checks that every online CPU uses the performance frequency governor.
fn check_governors(root: &Path) -> Check {
    let online: Vec<usize> = match read(&root.join("sys/devices/system/cpu/online"))
        .and_then(|list| parse_cpu_list(&list))
    {
        Ok(online) => online,
        Err(reason) => return Check::unknown(CPU_FREQUENCY_CHECK, reason),
    };
    // Count the CPUs that use each governor, and the CPUs whose governor cannot be read.
    let mut governors: BTreeMap<String, usize> = BTreeMap::new();
    let mut unreadable: usize = 0;
    for cpu in &online {
        let path: PathBuf =
            root.join(format!("sys/devices/system/cpu/cpu{cpu}/cpufreq/scaling_governor"));
        match fs::read_to_string(path) {
            Ok(governor) => *governors.entry(governor.trim().to_string()).or_default() += 1,
            Err(_) => unreadable += 1,
        }
    }
    if governors.is_empty() {
        let reason: String = "no online CPU exposes a frequency governor (cpufreq)".to_string();
        return Check::unknown(CPU_FREQUENCY_CHECK, reason);
    }
    let cpus: usize = online.len();
    let slow: Vec<String> = governors
        .iter()
        .filter(|(governor, _)| *governor != PERFORMANCE_GOVERNOR)
        .map(|(governor, count)| format!("{governor} on {count}"))
        .collect();
    if !slow.is_empty() {
        let detail: String = format!("governor {} of {cpus} CPUs", slow.join(", "));
        let hint: &str = "select the performance governor (cpupower frequency-set -g performance)";
        return Check::warning(CPU_FREQUENCY_CHECK, detail, hint);
    }
    if unreadable > 0 {
        let reason: String = format!("cannot read the governor of {unreadable} of {cpus} CPUs");
        return Check::unknown(CPU_FREQUENCY_CHECK, reason);
    }
    let detail: String = format!("governor {PERFORMANCE_GOVERNOR} on all {cpus} CPUs");
    Check::ok(CPU_FREQUENCY_CHECK, detail)
}

/// Checks that nanvix-bench can open `/dev/kvm` for reading and writing, as the VMM does.
fn check_kvm(root: &Path) -> Check {
    let device: PathBuf = root.join("dev/kvm");
    let (detail, hint): (&str, &'static str) =
        match fs::OpenOptions::new().read(true).write(true).open(&device) {
            Ok(_) => return Check::ok(HYPERVISOR_CHECK, "KVM is accessible".to_string()),
            Err(error) if error.kind() == ErrorKind::NotFound => (
                "/dev/kvm does not exist",
                "enable virtualization in the firmware and load the kvm_intel or kvm_amd module",
            ),
            Err(error) if error.kind() == ErrorKind::PermissionDenied => {
                ("no read-write access to /dev/kvm", "add the user to the kvm group")
            },
            Err(error) => {
                let reason: String = format!("cannot open {}: {error}", device.display());
                return Check::unknown(HYPERVISOR_CHECK, reason);
            },
        };
    Check::warning(HYPERVISOR_CHECK, detail.to_string(), hint)
}

/// Reads the online CPUs on which some thread of nanvix-bench may run, and the CPUs that the
/// kernel isolates. Threads that exist before `-hwloc` pins the main thread keep their affinity.
fn probe_affinity(root: &Path) -> Result<CpuAffinity, String> {
    let tasks: PathBuf = root.join("proc/self/task");
    let entries: fs::ReadDir = fs::read_dir(&tasks)
        .map_err(|error| format!("cannot read {}: {error}", tasks.display()))?;
    let mut allowed: BTreeSet<usize> = BTreeSet::new();
    // Threads may exit while they are listed.
    for status in entries
        .flatten()
        .filter_map(|task| read(&task.path().join("status")).ok())
    {
        let list: &str = status
            .lines()
            .find_map(|line| line.strip_prefix("Cpus_allowed_list:"))
            .ok_or("a thread status has no Cpus_allowed_list")?;
        allowed.extend(parse_cpu_list(list)?);
    }
    let online: Vec<usize> = parse_cpu_list(&read(&root.join("sys/devices/system/cpu/online"))?)?;
    // Kernels without CPU isolation support lack this file.
    let isolated: Vec<usize> = match read(&root.join("sys/devices/system/cpu/isolated")) {
        Ok(list) => parse_cpu_list(&list)?,
        Err(_) => Vec::new(),
    };
    // The affinity may list CPUs that are not online.
    let allowed: Vec<usize> = allowed
        .into_iter()
        .filter(|cpu| online.contains(cpu))
        .collect();
    if allowed.is_empty() {
        return Err("the CPU affinity lists no online CPU".to_string());
    }
    Ok(CpuAffinity {
        allowed,
        online: online.len(),
        isolated,
    })
}

/// Reads the busy and the total CPU time of the host from `/proc/stat`, in clock ticks.
fn read_cpu_times(root: &Path) -> Result<(u64, u64), String> {
    let stat: String = read(&root.join("proc/stat"))?;
    // The fields are user, nice, system, idle, iowait, irq, softirq, and steal time. User time
    // includes guest time.
    let line: &str = stat
        .lines()
        .find(|line| line.starts_with("cpu "))
        .unwrap_or_default();
    let times: Vec<u64> = line
        .split_whitespace()
        .skip(1)
        .take(8)
        .map_while(|time| time.parse().ok())
        .collect();
    let (Some(idle), Some(iowait)) = (times.get(3), times.get(4)) else {
        return Err("/proc/stat has no valid cpu line".to_string());
    };
    let total: u64 = times.iter().sum();
    Ok((total.saturating_sub(idle + iowait), total))
}

/// Parses a CPU list of procfs or sysfs (e.g., `0-3,8`), which is empty if it lists no CPU.
fn parse_cpu_list(list: &str) -> Result<Vec<usize>, String> {
    let list: &str = list.trim();
    if list.is_empty() {
        return Ok(Vec::new());
    }
    hwloc::parse_cpu_mask(list).map_err(|error| error.to_string())
}

/// Reads a text file.
fn read(path: &Path) -> Result<String, String> {
    fs::read_to_string(path).map_err(|error| format!("cannot read {}: {error}", path.display()))
}

#[cfg(test)]
mod tests;
