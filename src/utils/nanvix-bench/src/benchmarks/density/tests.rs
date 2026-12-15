// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;

/// Contents of `/proc/<pid>/status` for a process, trimmed to the fields around `VmRSS`.
const PROC_STATUS: &str = "\
Name:\tnanvixd.elf
State:\tS (sleeping)
VmPeak:\t  398012 kB
VmSize:\t  397948 kB
VmHWM:\t   41324 kB
VmRSS:\t   40960 kB
RssAnon:\t   31744 kB
RssFile:\t    9216 kB
Threads:\t9
";

/// Starts a process that runs until its input is closed: on Linux and Windows alike, `sort` reads
/// all of its input before it writes anything.
fn start_process_that_waits_for_input() -> Child {
    Command::new("sort")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .expect("failed to start sort")
}

#[tokio::test]
async fn rss_of_a_process_is_read_while_it_runs() {
    let mut process: Child = start_process_that_waits_for_input();

    let rss_kib: u64 = resident_set_size_kib(&process).expect("failed to read the RSS of sort");
    assert!(rss_kib > 0, "a running process has no resident memory");

    drop(process.stdin.take());
    let status: ExitStatus = process.wait().await.expect("failed to wait for sort");
    assert!(status.success(), "sort failed: {status}");
    assert!(resident_set_size_kib(&process).is_err(), "the RSS of an exited process was read");
}

#[test]
fn rss_is_parsed_from_the_vm_rss_field() {
    assert_eq!(parse_vm_rss_kib(PROC_STATUS), Some(40960));
}

#[test]
fn rss_is_missing_without_a_valid_vm_rss_field() {
    let cases: [(&str, String); 4] = [
        ("no VmRSS field", PROC_STATUS.replace("VmRSS:", "VmSwap:")),
        ("no value", PROC_STATUS.replace("   40960 kB", "")),
        ("not a number", PROC_STATUS.replace("40960", "4096O")),
        ("unknown unit", PROC_STATUS.replace("40960 kB", "40 MB")),
    ];

    for (case, status) in cases {
        assert_eq!(parse_vm_rss_kib(&status), None, "{case}");
    }
}

#[test]
fn rss_is_steady_once_no_vm_changes_by_more_than_the_tolerance() {
    // Every VM changes by at most 1% of its previous RSS, in either direction.
    assert!(is_steady(&[10_000, 20_000, 30_000], &[10_100, 19_800, 30_000]));

    // A single VM that changes by more than 1% is enough to wait for another sample.
    assert!(!is_steady(&[10_000, 20_000, 30_000], &[10_101, 20_000, 30_000]));
    assert!(!is_steady(&[10_000, 20_000, 30_000], &[10_000, 20_000, 29_699]));

    // Samples of different batches are never compared.
    assert!(!is_steady(&[10_000, 20_000], &[10_000, 20_000, 30_000]));
}

#[test]
fn mean_is_rounded_to_the_nearest_integer() {
    assert_eq!(mean(&[1, 2]), 2);
    assert_eq!(mean(&[1, 1, 2]), 1);
    assert_eq!(mean(&[40_960, 40_964, 40_972]), 40_965);
    assert_eq!(mean(&[]), 0);
}
