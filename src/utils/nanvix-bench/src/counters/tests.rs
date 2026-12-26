// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;

#[test]
fn value_since_scales_multiplexed_counts() {
    let start: Value = Value::new(100, 1_000, 1_000);
    let cases: [(Value, Value, Option<u64>); 5] = [
        // Counting all the time.
        (start, Value::new(300, 2_000, 2_000), Some(200)),
        // Counting half of the time, which doubles the count.
        (start, Value::new(300, 3_000, 2_000), Some(400)),
        // Enabled, but never counting.
        (start, Value::new(100, 2_000, 1_000), None),
        // Neither enabled nor counting, as a thread that did not run.
        (start, start, Some(0)),
        // Since the opening of a counter that counted half of the time.
        (Value::default(), Value::new(5, 10, 5), Some(10)),
    ];

    for (start, end, count) in cases {
        assert_eq!(end.since(start), count, "unexpected count from {start:?} to {end:?}");
    }
}

#[test]
fn statistics_print_percentiles_ipc_and_failures() {
    let mut statistics: Statistics = Statistics::new(vec![CYCLES, INSTRUCTIONS, "task-clock (ns)"]);
    for iteration in 1..=100 {
        let task_clock: Option<u64> = (iteration % 2 == 0).then_some(iteration);
        statistics.record(&[Some(iteration * 100), Some(iteration * 150), task_clock]);
    }
    statistics.fail("cannot read the counters".to_string());
    let mut out: Vec<u8> = Vec::new();

    statistics
        .print(&mut out, "test")
        .expect("failed to print the statistics");

    let out: String = String::from_utf8(out).expect("the statistics are not UTF-8");
    let rows: Vec<Vec<&str>> = out
        .lines()
        .map(|line| line.split_whitespace().collect())
        .collect();
    let expected: [&[&str]; 4] = [
        &["cycles", "100", "5100", "9600", "10000"],
        &["instructions", "100", "7650", "14400", "15000"],
        &["ipc", "100", "1.50", "1.50", "1.50"],
        &["task-clock", "(ns)", "50", "52", "96", "100"],
    ];
    for row in expected {
        assert!(rows.iter().any(|fields| fields == row), "no row {row:?} in:\n{out}");
    }
    assert!(out.ends_with("some iterations have no counts: cannot read the counters\n"), "{out}");
}

#[test]
fn recorder_prints_each_group_with_the_samples_of_its_forks() {
    let mut recorder: Recorder = Recorder::with_names(None, vec!["task-clock (ns)"]);
    recorder.group("32B");
    recorder.statistics().record(&[Some(10)]);
    let mut fork: Recorder = recorder.fork();
    fork.group("32B");
    fork.statistics().record(&[Some(30)]);
    fork.group("1KiB");
    fork.statistics().record(&[Some(20)]);
    recorder.merge(fork);
    // The merge keeps the current group.
    recorder.statistics().record(&[Some(50)]);
    let mut out: Vec<u8> = Vec::new();

    recorder
        .write(&mut out, "test", "mode")
        .expect("failed to print the statistics");

    // The default group has no sample, so it gets no table.
    let out: String = String::from_utf8(out).expect("the statistics are not UTF-8");
    let titles: Vec<&str> = out
        .lines()
        .filter(|line| line.starts_with("Counters of"))
        .collect();
    assert_eq!(
        titles,
        [
            "Counters of test, 32B (mode)",
            "Counters of test, 1KiB (mode)"
        ]
    );
    let rows: Vec<Vec<&str>> = out
        .lines()
        .map(|line| line.split_whitespace().collect())
        .collect();
    for row in [
        ["task-clock", "(ns)", "3", "30", "50", "50"],
        ["task-clock", "(ns)", "1", "20", "20", "20"],
    ] {
        assert!(rows.iter().any(|fields| fields == &row), "no row {row:?} in:\n{out}");
    }
}

#[test]
fn recorder_prints_a_group_whose_iterations_have_no_valid_counts() {
    let mut recorder: Recorder = Recorder::with_names(None, vec!["task-clock (ns)"]);
    let mut fork: Recorder = recorder.fork();
    fork.group("32B");
    // The counter was enabled, but never counted.
    fork.statistics().record(&[None]);
    recorder.merge(fork);
    let mut out: Vec<u8> = Vec::new();

    recorder
        .write(&mut out, "test", "mode")
        .expect("failed to print the statistics");

    let out: String = String::from_utf8(out).expect("the statistics are not UTF-8");
    let titles: Vec<&str> = out
        .lines()
        .filter(|line| line.starts_with("Counters of"))
        .collect();
    assert_eq!(titles, ["Counters of test, 32B (mode)"]);
    let row: [&str; 6] = ["task-clock", "(ns)", "0", "-", "-", "-"];
    assert!(out.lines().any(|line| line.split_whitespace().eq(row)), "no row {row:?} in:\n{out}");
}

#[test]
fn recorder_reports_a_failure_to_open_the_counters_in_each_group_that_samples() {
    let mut recorder: Recorder = Recorder::with_names(None, vec!["task-clock (ns)"]);
    let reason: &str = "Permission denied (os error 13)";
    recorder.set_counters(Err(reason.to_string()));
    for size in ["32B", "1KiB"] {
        recorder.group(size);
        recorder.start();
        recorder.stop();
    }
    let mut out: Vec<u8> = Vec::new();

    recorder
        .write(&mut out, "test", "mode")
        .expect("failed to print the statistics");

    // The default group samples nothing, so it gets no table.
    let out: String = String::from_utf8(out).expect("the statistics are not UTF-8");
    let titles: Vec<&str> = out
        .lines()
        .filter(|line| line.starts_with("Counters of"))
        .collect();
    assert_eq!(
        titles,
        [
            "Counters of test, 32B (mode)",
            "Counters of test, 1KiB (mode)"
        ]
    );
    let failure: String = format!("some iterations have no counts: {reason}");
    let failures: usize = out.lines().filter(|line| *line == failure).count();
    assert_eq!(failures, 2, "not one failure per table in:\n{out}");
}
