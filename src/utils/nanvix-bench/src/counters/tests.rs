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
