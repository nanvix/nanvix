// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use ::std::cell::Cell;

/// Checks a CPU affinity, and returns the status and the hint of the check.
fn check_affinity(
    allowed: &[usize],
    online: usize,
    isolated: &[usize],
) -> (Status, Option<&'static str>) {
    let affinity: CpuAffinity = CpuAffinity {
        allowed: allowed.to_vec(),
        online,
        isolated: isolated.to_vec(),
    };
    let check: Check = check_cpu_affinity(Ok(affinity), "pin it");
    (check.status, check.hint)
}

#[test]
fn cpu_affinity_requires_pinning_to_isolated_cpus_if_any() {
    assert_eq!(check_affinity(&[0, 1, 2, 3], 4, &[]), (Status::Warning, Some("pin it")));
    assert_eq!(check_affinity(&[2, 3], 4, &[]), (Status::Ok, None));
    // An unpinned process may run on every CPU that the kernel does not isolate.
    assert_eq!(check_affinity(&[0, 1], 4, &[2, 3]).0, Status::Warning);
    assert_eq!(check_affinity(&[1, 2], 4, &[2, 3]).0, Status::Warning);
    assert_eq!(check_affinity(&[2, 3], 4, &[2, 3]), (Status::Ok, None));
    let check: Check = check_cpu_affinity(Err("no access".to_string()), "pin it");
    assert_eq!((check.status, check.detail.as_str()), (Status::Unknown, "no access"));
}

#[test]
fn background_load_warns_above_threshold() {
    assert_eq!(check_background_load(Ok(MAX_CPU_UTILIZATION)).status, Status::Ok);
    assert_eq!(check_background_load(Ok(MAX_CPU_UTILIZATION + 0.1)).status, Status::Warning);
    assert_eq!(check_background_load(Err("no access".to_string())).status, Status::Unknown);
}

#[test]
fn cpu_utilization_is_the_busy_fraction_of_the_sample() {
    let samples: [(u64, u64); 2] = [(100, 1000), (150, 1200)];
    let next: Cell<usize> = Cell::new(0);
    let read_cpu_times = || -> Result<(u64, u64), String> {
        let index: usize = next.replace(next.get() + 1);
        samples
            .get(index)
            .copied()
            .ok_or_else(|| "too many samples".to_string())
    };

    let utilization: f64 =
        sample_cpu_utilization(read_cpu_times, Duration::ZERO).expect("valid sample");

    assert!((utilization - 25.0).abs() < f64::EPSILON, "unexpected utilization: {utilization}");
    let empty: Result<f64, String> = sample_cpu_utilization(|| Ok((10, 100)), Duration::ZERO);
    assert!(empty.is_err(), "a sample without elapsed CPU time has no utilization");
}

#[test]
fn only_warnings_fail_strict_mode() {
    let unknown: Check = Check::unknown(HYPERVISOR_CHECK, "no access".to_string());
    let report: EnvironmentReport = EnvironmentReport {
        checks: vec![Check::ok(CPU_FREQUENCY_CHECK, "fine".to_string()), unknown],
    };
    assert!(report.enforce(true).is_ok(), "unknown results should not fail strict mode");

    let warning: Check = Check::warning(BACKGROUND_LOAD_CHECK, "busy".to_string(), "wait");
    let report: EnvironmentReport = EnvironmentReport {
        checks: vec![warning],
    };
    assert!(report.enforce(false).is_ok(), "warnings should be advisory by default");
    let error: anyhow::Error = report.enforce(true).expect_err("strict mode should fail");
    assert!(error.to_string().contains(Args::OPT_STRICT), "unexpected error: {error}");
}

#[test]
fn report_lists_checks_hints_and_warnings() {
    let report: EnvironmentReport = EnvironmentReport {
        checks: vec![
            Check::ok(CPU_FREQUENCY_CHECK, "fine".to_string()),
            Check::warning(BACKGROUND_LOAD_CHECK, "busy".to_string(), "wait"),
        ],
    };
    let mut out: Vec<u8> = Vec::new();

    report
        .print(&mut out)
        .expect("printing to memory should not fail");

    let text: String = String::from_utf8(out).expect("the report should be UTF-8");
    assert!(text.contains("cpu-frequency      ok       fine\n"), "unexpected report: {text}");
    assert!(text.contains("background-load    warning  busy\n"), "unexpected report: {text}");
    assert!(text.contains("hint: wait\n1 warning(s)"), "unexpected report: {text}");
}
