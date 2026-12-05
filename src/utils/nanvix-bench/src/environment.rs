// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

// The Linux probes read procfs and sysfs below a root directory, so tests run them on every host
// against a fake root.
#[cfg(any(target_os = "linux", test))]
mod linux;
#[cfg(windows)]
mod windows;

use crate::args::Args;
use ::anyhow::Result;
use ::log::error;
use ::std::{
    fmt,
    io::{
        self,
        Write,
    },
    time::Duration,
};

// Names of the checks that run on every host.
const CPU_FREQUENCY_CHECK: &str = "cpu-frequency";
const CPU_AFFINITY_CHECK: &str = "cpu-affinity";
const HYPERVISOR_CHECK: &str = "hypervisor";
const BACKGROUND_LOAD_CHECK: &str = "background-load";

/// Duration of the sample that measures the background load.
const LOAD_SAMPLE_INTERVAL: Duration = Duration::from_millis(250);

/// CPU utilization (in percent) above which the host is too busy for stable results.
const MAX_CPU_UTILIZATION: f64 = 10.0;

/// Status of an environment check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Status {
    /// The host is well configured.
    Ok,
    /// The host is poorly configured, which may make benchmark results noisy.
    Warning,
    /// The configuration cannot be read (e.g., without administrator or root rights).
    Unknown,
}

/// Result of an environment check.
#[derive(Debug)]
struct Check {
    /// Name of the check.
    name: &'static str,
    /// Status of the check.
    status: Status,
    /// What the check found.
    detail: String,
    /// How to fix the host (warnings only).
    hint: Option<&'static str>,
}

/// CPUs on which nanvix-bench may run.
#[derive(Debug)]
struct CpuAffinity {
    /// Online CPUs on which nanvix-bench may run.
    allowed: Vec<usize>,
    /// Number of online CPUs.
    online: usize,
    /// CPUs that the kernel isolates from the scheduler (empty if none or unknown).
    isolated: Vec<usize>,
}

/// Results of the checks of whether the host is configured for stable benchmark results.
#[derive(Debug)]
pub struct EnvironmentReport {
    /// Results of the checks that apply to the host.
    checks: Vec<Check>,
}

impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Pad, so that width and alignment specifiers apply.
        f.pad(match self {
            Status::Ok => "ok",
            Status::Warning => "warning",
            Status::Unknown => "unknown",
        })
    }
}

impl Check {
    /// Creates the result of a check.
    fn new(name: &'static str, status: Status, detail: String, hint: Option<&'static str>) -> Self {
        Self {
            name,
            status,
            detail,
            hint,
        }
    }

    /// Creates the result of a check that found the host well configured.
    fn ok(name: &'static str, detail: String) -> Self {
        Self::new(name, Status::Ok, detail, None)
    }

    /// Creates the result of a check that found the host poorly configured.
    fn warning(name: &'static str, detail: String, hint: &'static str) -> Self {
        Self::new(name, Status::Warning, detail, Some(hint))
    }

    /// Creates the result of a check that could not read the configuration of the host.
    fn unknown(name: &'static str, reason: String) -> Self {
        Self::new(name, Status::Unknown, reason, None)
    }
}

impl EnvironmentReport {
    /// Checks the configuration of the host, which takes about [`LOAD_SAMPLE_INTERVAL`].
    pub fn collect() -> Self {
        #[cfg(target_os = "linux")]
        let checks: Vec<Check> = linux::checks(::std::path::Path::new("/"), LOAD_SAMPLE_INTERVAL);
        #[cfg(windows)]
        let checks: Vec<Check> = windows::checks(LOAD_SAMPLE_INTERVAL);
        Self { checks }
    }

    /// Returns the number of checks that reported a warning.
    fn warnings(&self) -> usize {
        self.checks
            .iter()
            .filter(|check| check.status == Status::Warning)
            .count()
    }

    /// Prints the report as a table, with a remediation hint below each warning.
    pub fn print(&self, out: &mut dyn Write) -> io::Result<()> {
        writeln!(out, "{:<18} {:<8} Details", "Environment check", "Status")?;
        writeln!(out, "{}", "-".repeat(62))?;
        for check in &self.checks {
            writeln!(out, "{:<18} {:<8} {}", check.name, check.status, check.detail)?;
            if let Some(hint) = check.hint {
                writeln!(out, "{:<27} hint: {hint}", "")?;
            }
        }
        let warnings: usize = self.warnings();
        if warnings > 0 {
            writeln!(out, "{warnings} warning(s): benchmark results may be noisy")?;
        }
        writeln!(out)
    }

    /// Fails if `strict` is set and a check reported a warning. Otherwise, warnings are advisory;
    /// `unknown` results never fail.
    pub fn enforce(&self, strict: bool) -> Result<()> {
        let warnings: usize = self.warnings();
        if strict && warnings > 0 {
            let reason: String = format!(
                "{warnings} environment check(s) reported a warning and {} is set",
                Args::OPT_STRICT
            );
            error!("{reason}");
            anyhow::bail!(reason);
        }
        Ok(())
    }
}

/// Checks that nanvix-bench runs only on isolated CPUs if the kernel isolates some, or else that
/// it does not run on every online CPU. `pin_hint` tells how to pin nanvix-bench on this host.
fn check_cpu_affinity(probe: Result<CpuAffinity, String>, pin_hint: &'static str) -> Check {
    let affinity: CpuAffinity = match probe {
        Ok(affinity) => affinity,
        Err(reason) => return Check::unknown(CPU_AFFINITY_CHECK, reason),
    };
    let allowed: usize = affinity.allowed.len();
    if !affinity.isolated.is_empty() {
        let shared: usize = affinity
            .allowed
            .iter()
            .filter(|cpu| !affinity.isolated.contains(cpu))
            .count();
        if shared == 0 {
            let detail: String = format!("pinned to isolated CPUs only ({allowed} CPUs)");
            return Check::ok(CPU_AFFINITY_CHECK, detail);
        }
        let detail: String =
            format!("may run on CPUs that are not isolated ({shared} of {allowed})");
        let hint: &str = "launch nanvix-bench on the isolated CPUs only (e.g., with taskset -c)";
        return Check::warning(CPU_AFFINITY_CHECK, detail, hint);
    }
    if allowed < affinity.online {
        let detail: String = format!("pinned to {allowed} of {} CPUs", affinity.online);
        Check::ok(CPU_AFFINITY_CHECK, detail)
    } else {
        let detail: String = format!("not pinned: may run on all {} CPUs", affinity.online);
        Check::warning(CPU_AFFINITY_CHECK, detail, pin_hint)
    }
}

/// Checks that other workloads do not keep the CPUs of the host busy.
fn check_background_load(probe: Result<f64, String>) -> Check {
    match probe {
        Ok(utilization) if utilization > MAX_CPU_UTILIZATION => Check::warning(
            BACKGROUND_LOAD_CHECK,
            format!("{utilization:.1}% CPU utilization exceeds {MAX_CPU_UTILIZATION}%"),
            "stop other workloads before benchmarking",
        ),
        Ok(utilization) => {
            Check::ok(BACKGROUND_LOAD_CHECK, format!("{utilization:.1}% CPU utilization"))
        },
        Err(reason) => Check::unknown(BACKGROUND_LOAD_CHECK, reason),
    }
}

/// Measures the fraction (in percent) of the CPU time of the host that is busy during `interval`,
/// given a function that reads the busy and the total CPU time of the host (in any unit).
fn sample_cpu_utilization(
    read_cpu_times: impl Fn() -> Result<(u64, u64), String>,
    interval: Duration,
) -> Result<f64, String> {
    let (busy_before, total_before): (u64, u64) = read_cpu_times()?;
    ::std::thread::sleep(interval);
    let (busy_after, total_after): (u64, u64) = read_cpu_times()?;
    let total: u64 = total_after.saturating_sub(total_before);
    if total == 0 {
        return Err("no CPU time elapsed during the sample".to_string());
    }
    Ok(busy_after.saturating_sub(busy_before) as f64 * 100.0 / total as f64)
}

#[cfg(test)]
mod tests;
