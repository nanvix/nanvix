// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use ::globset::{
    Glob,
    GlobSet,
    GlobSetBuilder,
};

/// Builds a minimal TOML table for a test case entry with the given executor and optional
/// `expected_exit_code` value.
fn build_test_table(executor: &str, expected_exit_code: Option<Value>) -> Table {
    let mut table: Table = Table::new();
    table.insert("executor".to_string(), Value::String(executor.to_string()));
    table.insert("iterations".to_string(), Value::Integer(1));
    table.insert("build_modes".to_string(), Value::Array(vec![Value::String("debug".to_string())]));
    if let Some(exit_code) = expected_exit_code {
        table.insert("expected_exit_code".to_string(), exit_code);
    }
    table
}

fn build_globset_with_pattern(pattern: &str) -> GlobSet {
    let mut builder: GlobSetBuilder = GlobSetBuilder::new();
    builder.add(Glob::new(pattern).expect("failed to compile glob pattern"));
    builder.build().expect("failed to build glob set")
}

#[test]
fn from_table_parses_expected_exit_code() -> Result<()> {
    let table: Table = build_test_table("empty", Some(Value::Integer(0)));
    let config: TestCaseConfig = TestCaseConfig::from_table(&table, 0)?;
    assert_eq!(config.expected_exit_code, Some(0));
    Ok(())
}

#[test]
fn from_table_parses_negative_expected_exit_code() -> Result<()> {
    let table: Table = build_test_table("empty", Some(Value::Integer(-1)));
    let config: TestCaseConfig = TestCaseConfig::from_table(&table, 0)?;
    assert_eq!(config.expected_exit_code, Some(-1));
    Ok(())
}

#[test]
fn from_table_parses_absent_expected_exit_code() -> Result<()> {
    let table: Table = build_test_table("empty", None);
    let config: TestCaseConfig = TestCaseConfig::from_table(&table, 0)?;
    assert_eq!(config.expected_exit_code, None);
    Ok(())
}

#[test]
fn from_table_rejects_string_expected_exit_code() {
    let table: Table = build_test_table("empty", Some(Value::String("not_a_number".to_string())));
    let result: Result<TestCaseConfig> = TestCaseConfig::from_table(&table, 0);
    assert!(result.is_err());
}

#[test]
fn from_table_rejects_boolean_expected_exit_code() {
    let table: Table = build_test_table("empty", Some(Value::Boolean(true)));
    let result: Result<TestCaseConfig> = TestCaseConfig::from_table(&table, 0);
    assert!(result.is_err());
}

#[test]
fn from_table_rejects_overflowing_expected_exit_code() {
    let overflow_value: i64 = i64::from(i32::MAX) + 1;
    let table: Table = build_test_table("empty", Some(Value::Integer(overflow_value)));
    let result: Result<TestCaseConfig> = TestCaseConfig::from_table(&table, 0);
    assert!(result.is_err());
}

#[test]
fn validate_accepts_expected_exit_code() -> Result<()> {
    let config: TestCaseConfig = TestCaseConfig {
        executor: "empty".to_string(),
        name: "empty/accepts_expected_exit_code".to_string(),
        iterations: 1,
        program: None,
        program_args: None,
        input: None,
        expected_output: None,
        expect_empty_output: true,
        extra_nanvixd_args: None,
        expected_exit_code: Some(0),
        runs_on: None,
        hosts: None,
        targets: None,
        build_modes: vec!["debug".to_string()],
        program_env: None,
        program_args_padding_len: None,
        signal: None,
        wait_in_flight: false,
        kill_signal: None,
        distinct_output: false,
        time_limit_ms: None,
        expected_error: None,
        exact_output: false,
        snapshot: false,
        terminal: None,
    };
    config.validate(0)?;
    Ok(())
}

#[test]
fn validate_accepts_absent_expected_exit_code() -> Result<()> {
    let config: TestCaseConfig = TestCaseConfig {
        executor: "empty".to_string(),
        name: "empty/accepts_absent_expected_exit_code".to_string(),
        iterations: 1,
        program: None,
        program_args: None,
        input: None,
        expected_output: None,
        expect_empty_output: false,
        extra_nanvixd_args: None,
        expected_exit_code: None,
        runs_on: None,
        hosts: None,
        targets: None,
        build_modes: vec!["debug".to_string()],
        program_env: None,
        program_args_padding_len: None,
        signal: None,
        wait_in_flight: false,
        kill_signal: None,
        distinct_output: false,
        time_limit_ms: None,
        expected_error: None,
        exact_output: false,
        snapshot: false,
        terminal: None,
    };
    config.validate(0)?;
    Ok(())
}

#[test]
fn matches_filter_returns_true_for_no_filter() -> Result<()> {
    let mut table: Table = build_test_table("empty", None);
    table.insert("name".to_string(), Value::String("empty/wildcard".to_string()));
    let config: TestCaseConfig = TestCaseConfig::from_table(&table, 0)?;
    let result: bool = config.matches_filter(None);
    assert!(result, "matches_filter(None) must return true for any test case");
    Ok(())
}

#[test]
fn matches_filter_valid_pattern_matches() -> Result<()> {
    let mut table: Table = build_test_table("empty", None);
    table.insert("name".to_string(), Value::String("empty/wildcard".to_string()));
    let config: TestCaseConfig = TestCaseConfig::from_table(&table, 0)?;
    let globset: GlobSet = build_globset_with_pattern("empty/*");
    let result: bool = config.matches_filter(Some(&globset));
    assert!(result, "matches_filter() must return true when glob pattern matches the test name");
    Ok(())
}

#[test]
fn matches_filter_valid_pattern_does_not_match() -> Result<()> {
    let mut table: Table = build_test_table("empty", None);
    table.insert("name".to_string(), Value::String("empty/wildcard".to_string()));
    let config: TestCaseConfig = TestCaseConfig::from_table(&table, 0)?;
    let globset: GlobSet = build_globset_with_pattern("other/*");
    let result: bool = config.matches_filter(Some(&globset));
    assert!(
        !result,
        "matches_filter() must return false when glob pattern does not match the test name"
    );
    Ok(())
}

#[test]
fn auto_generated_name_executor_and_program() -> Result<()> {
    let mut table: Table = build_test_table("test-executor", None);
    table.insert("program".to_string(), Value::String("./bin/test-program".to_string()));
    let config: TestCaseConfig = TestCaseConfig::from_table(&table, 0)?;
    assert_eq!(
        config.name, "test-executor/test-program",
        "auto-generated test name must be in the format 'executor/program'"
    );
    Ok(())
}

#[test]
fn auto_generated_name_executor_only() -> Result<()> {
    // No explicit name and no program; only executor is provided.
    let table: Table = build_test_table("my-executor-only", None);
    let config: TestCaseConfig = TestCaseConfig::from_table(&table, 0)?;
    assert_eq!(
        config.name, "my-executor-only",
        "auto-generated test name must fall back to just the executor when program is absent"
    );
    Ok(())
}

#[test]
fn auto_generated_name_invalid_program() {
    // Program is present but has an unusable path (empty string), should error.
    let mut table: Table = build_test_table("test-executor", None);
    table.insert("program".to_string(), Value::String("".to_string()));
    let result: Result<TestCaseConfig> = TestCaseConfig::from_table(&table, 0);
    assert!(result.is_err(), "auto-generated name must fail when 'program' is present but invalid");
}

#[test]
fn validate_rejects_both_program_args_and_padding_len() {
    let config: TestCaseConfig = TestCaseConfig {
        executor: "empty".to_string(),
        name: "empty/mutual_exclusivity".to_string(),
        iterations: 1,
        program: None,
        program_args: Some("explicit-args".to_string()),
        input: None,
        expected_output: None,
        expect_empty_output: false,
        extra_nanvixd_args: None,
        expected_exit_code: None,
        runs_on: None,
        hosts: None,
        targets: None,
        build_modes: vec!["debug".to_string()],
        program_env: None,
        program_args_padding_len: Some(100),
        signal: None,
        wait_in_flight: false,
        kill_signal: None,
        distinct_output: false,
        time_limit_ms: None,
        expected_error: None,
        exact_output: false,
        snapshot: false,
        terminal: None,
    };
    let result = config.validate(0);
    assert!(
        result.is_err(),
        "validate() must reject configs with both 'program_args' and 'program_args_padding_len'"
    );
}

/// Builds a minimal `empty` test case configuration with the given `build_modes` filter.
fn config_with_build_modes(build_modes: Vec<String>) -> TestCaseConfig {
    TestCaseConfig {
        executor: "empty".to_string(),
        name: "empty/build_mode_gate".to_string(),
        iterations: 1,
        program: None,
        program_args: None,
        input: None,
        expected_output: None,
        expect_empty_output: false,
        extra_nanvixd_args: None,
        expected_exit_code: None,
        runs_on: None,
        hosts: None,
        targets: None,
        build_modes,
        program_env: None,
        program_args_padding_len: None,
        signal: None,
        wait_in_flight: false,
        kill_signal: None,
        distinct_output: false,
        time_limit_ms: None,
        expected_error: None,
        exact_output: false,
        snapshot: false,
        terminal: None,
    }
}

#[test]
fn should_run_in_build_mode_respects_listed_modes() {
    let config: TestCaseConfig = config_with_build_modes(vec!["release".to_string()]);
    assert!(
        config.should_run_in_build_mode("release"),
        "a release-gated test must run under release"
    );
    assert!(
        !config.should_run_in_build_mode("debug"),
        "a release-gated test must not run under debug"
    );
}

#[test]
fn should_run_in_build_mode_matches_any_listed_mode() {
    let config: TestCaseConfig =
        config_with_build_modes(vec!["debug".to_string(), "release".to_string()]);
    assert!(config.should_run_in_build_mode("debug"), "must run under a listed mode (debug)");
    assert!(config.should_run_in_build_mode("release"), "must run under a listed mode (release)");
}

#[test]
fn validate_accepts_known_build_modes() -> Result<()> {
    let config: TestCaseConfig =
        config_with_build_modes(vec!["debug".to_string(), "release".to_string()]);
    config.validate(0)?;
    Ok(())
}

#[test]
fn validate_rejects_empty_build_modes() {
    let config: TestCaseConfig = config_with_build_modes(Vec::new());
    let result = config.validate(0);
    assert!(result.is_err(), "validate() must reject an empty 'build_modes' list");
}

#[test]
fn validate_rejects_unknown_build_mode() {
    let config: TestCaseConfig = config_with_build_modes(vec!["release-profiling".to_string()]);
    let result = config.validate(0);
    assert!(result.is_err(), "validate() must reject an unknown build mode in 'build_modes'");
}

#[test]
fn from_table_requires_build_modes() {
    // A table without `build_modes` must fail to parse, since the field is required.
    let mut table: Table = Table::new();
    table.insert("executor".to_string(), Value::String("empty".to_string()));
    table.insert("iterations".to_string(), Value::Integer(1));
    let result: Result<TestCaseConfig> = TestCaseConfig::from_table(&table, 0);
    assert!(result.is_err(), "from_table() must reject a test entry missing 'build_modes'");
}

#[test]
fn runner_uses_host_defaults_and_preserves_overrides() -> Result<()> {
    let mut table: Table = ::toml::from_str(
        r#"
        working_directory = "."
        log_directory = "logs"
        ipv4_addr = "127.0.0.1"
        port_num = 9999
        toolchain_path = "toolchain"
        sysroot_path = "./sysroot"
        "#,
    )?;
    let runner: RunnerConfig = RunnerConfig::from_table(&table)?;
    let (binary, tmp, timeout): (&str, &str, u64) = if cfg!(windows) {
        ("./bin/nanvixd.exe", ".", 600_000)
    } else {
        ("./bin/nanvixd.elf", "/tmp", 300_000)
    };
    assert_eq!(runner.nanvixd_binary_path, binary);
    assert_eq!(runner.tmp_directory, tmp);
    assert_eq!(runner.stream_collection_timeout_ms, timeout);

    table.insert("nanvixd_binary_path".to_string(), Value::String("./custom-daemon".to_string()));
    table.insert("tmp_directory".to_string(), Value::String("./custom-tmp".to_string()));
    table.insert("stream_collection_timeout_ms".to_string(), Value::Integer(1234));
    let runner: RunnerConfig = RunnerConfig::from_table(&table)?;
    assert_eq!(runner.nanvixd_binary_path, "./custom-daemon");
    assert_eq!(runner.tmp_directory, "./custom-tmp");
    assert_eq!(runner.stream_collection_timeout_ms, 1234);

    table.insert("nanvixd_binary_path".to_string(), Value::Integer(1));
    assert!(RunnerConfig::from_table(&table).is_err(), "invalid overrides must not use defaults");
    Ok(())
}

#[test]
fn hosts_filter_defaults_to_all_and_selects_listed_hosts() -> Result<()> {
    let mut table: Table = build_test_table("empty", None);
    let config: TestCaseConfig = TestCaseConfig::from_table(&table, 0)?;
    for host in TestCaseConfig::KNOWN_HOSTS {
        assert!(config.should_run_on_host(host), "absent hosts must include {host}");
    }
    for hosts in [vec!["linux"], vec!["windows"], vec!["linux", "windows"]] {
        table.insert(
            "hosts".to_string(),
            Value::Array(
                hosts
                    .iter()
                    .map(|host| Value::String((*host).to_string()))
                    .collect(),
            ),
        );
        let config: TestCaseConfig = TestCaseConfig::from_table(&table, 0)?;
        config.validate(0)?;
        for host in TestCaseConfig::KNOWN_HOSTS {
            assert_eq!(config.should_run_on_host(host), hosts.contains(&host));
        }
    }
    Ok(())
}

#[test]
fn hosts_filter_rejects_empty_unknown_and_malformed_lists() {
    for hosts in [
        Value::Array(vec![]),
        Value::Array(vec![Value::String("Windows".to_string())]),
        Value::Array(vec![Value::Integer(1)]),
        Value::String("linux".to_string()),
    ] {
        let mut table: Table = build_test_table("empty", None);
        table.insert("hosts".to_string(), hosts);
        let result: Result<()> =
            TestCaseConfig::from_table(&table, 0).and_then(|config| config.validate(0));
        assert!(result.is_err(), "invalid host filters must not silently disable tests");
    }
}

#[test]
fn shared_standalone_config_preserves_http_and_terminal_parity() -> Result<()> {
    let value: Value = ::toml::from_str(include_str!("../../../../../test/test-standalone.toml"))?;
    let config: NanvixTestConfig = NanvixTestConfig::from_toml_value(value)?;
    for (index, test) in config.tests.iter().enumerate() {
        test.validate(index)?;
        assert!(test.should_run_on_host("linux"), "Linux coverage must be preserved");
        match test.executor.as_str() {
            "http" | "terminal" => {
                assert!(test.should_run_on_host("windows"), "{} must run on Windows", test.name);
            },
            "signal" | "snapshot-save-exit" => {
                assert!(
                    !test.should_run_on_host("windows"),
                    "{} requires Unix signals or KVM snapshot artifacts",
                    test.name
                );
            },
            _ => {},
        }
    }
    Ok(())
}

/// Builds a minimal test case configuration with the given executor and `signal` field.
fn config_with_signal(executor: &str, signal: Option<&str>) -> TestCaseConfig {
    let mut config: TestCaseConfig = config_with_build_modes(vec!["debug".to_string()]);
    config.executor = executor.to_string();
    config.name = format!("{executor}/signal");
    config.program = Some("./bin/test-program".to_string());
    config.signal = signal.map(str::to_string);
    config
}

#[test]
fn from_table_parses_signal() -> Result<()> {
    let mut table: Table = build_test_table("signal", None);
    table.insert("program".to_string(), Value::String("./bin/test-program".to_string()));
    table.insert("signal".to_string(), Value::String("SIGTERM".to_string()));
    let config: TestCaseConfig = TestCaseConfig::from_table(&table, 0)?;
    assert_eq!(config.signal.as_deref(), Some("SIGTERM"));
    config.validate(0)?;
    Ok(())
}

#[test]
fn validate_accepts_known_signals() -> Result<()> {
    for signal in TestCaseConfig::KNOWN_SIGNALS {
        config_with_signal("signal", Some(signal)).validate(0)?;
    }
    Ok(())
}

#[test]
fn validate_rejects_signal_executor_without_signal() {
    let result: Result<()> = config_with_signal("signal", None).validate(0);
    assert!(result.is_err(), "validate() must require 'signal' for the signal executor");
}

#[test]
fn validate_rejects_unknown_signal() {
    let result: Result<()> = config_with_signal("signal", Some("SIGKILL")).validate(0);
    assert!(result.is_err(), "validate() must reject a signal that nanvixd does not handle");
}

#[test]
fn validate_rejects_signal_executor_without_program() {
    let mut config: TestCaseConfig = config_with_signal("signal", Some("SIGTERM"));
    config.program = None;
    let result: Result<()> = config.validate(0);
    assert!(result.is_err(), "validate() must require 'program' for the signal executor");
}

#[test]
fn validate_rejects_signal_for_other_executors() {
    let result: Result<()> = config_with_signal("http", Some("SIGTERM")).validate(0);
    assert!(result.is_err(), "validate() must reject 'signal' for executors that ignore it");
}

#[test]
fn from_table_parses_wait_in_flight() -> Result<()> {
    let mut table: Table = build_test_table("signal", None);
    table.insert("program".to_string(), Value::String("./bin/test-program".to_string()));
    table.insert("signal".to_string(), Value::String("SIGTERM".to_string()));
    table.insert("wait_in_flight".to_string(), Value::Boolean(true));
    let config: TestCaseConfig = TestCaseConfig::from_table(&table, 0)?;
    assert!(config.wait_in_flight);
    config.validate(0)?;
    Ok(())
}

#[test]
fn from_table_defaults_wait_in_flight_to_false() -> Result<()> {
    let table: Table = build_test_table("empty", None);
    let config: TestCaseConfig = TestCaseConfig::from_table(&table, 0)?;
    assert!(!config.wait_in_flight);
    Ok(())
}

#[test]
fn validate_rejects_wait_in_flight_for_other_executors() {
    let mut config: TestCaseConfig = config_with_signal("http", None);
    config.wait_in_flight = true;
    let result: Result<()> = config.validate(0);
    assert!(result.is_err(), "validate() must reject 'wait_in_flight' for other executors");
}

#[test]
fn from_table_parses_kill_signal() -> Result<()> {
    let mut table: Table = build_test_table("http", None);
    table.insert("program".to_string(), Value::String("./bin/test-program".to_string()));
    table.insert("expected_output".to_string(), Value::String("hello".to_string()));
    table.insert("kill_signal".to_string(), Value::Integer(15));
    let config: TestCaseConfig = TestCaseConfig::from_table(&table, 0)?;
    assert_eq!(config.kill_signal, Some(15));
    config.validate(0)?;
    Ok(())
}

#[test]
fn validate_rejects_kill_signal_without_expected_output() -> Result<()> {
    let mut config: TestCaseConfig = config_with_signal("http", None);
    config.kill_signal = Some(15);
    config.expected_output = Some("hello".to_string());
    config.validate(0)?;
    for expected_output in [None, Some(String::new())] {
        config.expected_output = expected_output;
        let result: Result<()> = config.validate(0);
        assert!(result.is_err(), "validate() must require an expected output for 'kill_signal'");
    }
    Ok(())
}

#[test]
fn validate_rejects_kill_signal_for_other_executors() {
    let mut config: TestCaseConfig = config_with_signal("signal", Some("SIGTERM"));
    config.kill_signal = Some(15);
    let result: Result<()> = config.validate(0);
    assert!(result.is_err(), "validate() must reject 'kill_signal' for other executors");
}

#[test]
fn from_table_parses_distinct_output() -> Result<()> {
    let mut table: Table = build_test_table("snapshot-restore", None);
    table.insert("program".to_string(), Value::String("./bin/test-program".to_string()));
    table.insert("distinct_output".to_string(), Value::Boolean(true));
    let config: TestCaseConfig = TestCaseConfig::from_table(&table, 0)?;
    assert!(config.distinct_output);
    config.validate(0)?;
    Ok(())
}

#[test]
fn validate_rejects_distinct_output_for_other_executors() {
    let mut config: TestCaseConfig = config_with_signal("terminal", None);
    config.distinct_output = true;
    let result: Result<()> = config.validate(0);
    assert!(result.is_err(), "validate() must reject 'distinct_output' for other executors");
}

#[test]
fn validate_rejects_empty_or_misplaced_expected_error() -> Result<()> {
    let mut config: TestCaseConfig = config_with_signal("http", None);
    config.expected_error = Some("error".to_string());
    config.validate(0)?;
    config.expected_error = Some(String::new());
    assert!(config.validate(0).is_err(), "validate() must reject an empty 'expected_error'");
    config.expected_error = Some("error".to_string());
    config.kill_signal = Some(15);
    config.expected_output = Some("hello".to_string());
    assert!(config.validate(0).is_err(), "validate() must reject it along with 'kill_signal'");
    let mut config: TestCaseConfig = config_with_signal("terminal", None);
    config.expected_error = Some("error".to_string());
    assert!(config.validate(0).is_err(), "validate() must reject it for other executors");
    Ok(())
}

#[test]
fn from_table_parses_exact_output() -> Result<()> {
    let mut table: Table = build_test_table("http", None);
    table.insert("program".to_string(), Value::String("./bin/test-program".to_string()));
    table.insert("expected_output".to_string(), Value::String("hello".to_string()));
    assert!(!TestCaseConfig::from_table(&table, 0)?.exact_output, "the default is a pattern");
    table.insert("exact_output".to_string(), Value::Boolean(true));
    let config: TestCaseConfig = TestCaseConfig::from_table(&table, 0)?;
    assert!(config.exact_output);
    config.validate(0)?;
    Ok(())
}

/// An exact output is the whole gateway stream of an `http` workload that exits by itself: it needs
/// an expected output, and neither a KILL request nor host endpoints.
#[test]
fn validate_rejects_misplaced_exact_output() {
    let mut config: TestCaseConfig = config_with_signal("http", None);
    config.exact_output = true;
    config.expected_output = Some("hello".to_string());
    assert!(config.validate(0).is_ok(), "validate() must accept an exact expected output");
    for expected_output in [None, Some(String::new())] {
        config.expected_output = expected_output;
        assert!(config.validate(0).is_err(), "validate() must require an expected output");
    }
    config.expected_output = Some("hello".to_string());
    config.kill_signal = Some(15);
    assert!(config.validate(0).is_err(), "validate() must reject it along with 'kill_signal'");
    config.kill_signal = None;
    config.expected_error = Some("error".to_string());
    assert!(config.validate(0).is_err(), "validate() must reject it along with 'expected_error'");
    let mut config: TestCaseConfig = config_with_signal("terminal", None);
    config.exact_output = true;
    config.expected_output = Some("hello".to_string());
    assert!(config.validate(0).is_err(), "validate() must reject it for other executors");
}

/// A snapshot is a mode of the `http` executor, which restores the snapshot that a first run of the
/// workload takes.
#[test]
fn from_table_parses_snapshot() -> Result<()> {
    let mut table: Table = build_test_table("http", None);
    table.insert("program".to_string(), Value::String("./bin/test-program".to_string()));
    assert!(!TestCaseConfig::from_table(&table, 0)?.snapshot, "the default is a cold boot");
    table.insert("snapshot".to_string(), Value::Boolean(true));
    let config: TestCaseConfig = TestCaseConfig::from_table(&table, 0)?;
    assert!(config.snapshot);
    config.validate(0)?;
    let mut config: TestCaseConfig = config_with_signal("terminal", None);
    config.snapshot = true;
    assert!(config.validate(0).is_err(), "validate() must reject it for other executors");
    Ok(())
}

#[test]
fn validate_rejects_terminal_for_other_executors() -> Result<()> {
    let mut table: Table = build_test_table("http", None);
    table.insert("program".to_string(), Value::String("./bin/test-program".to_string()));
    table.insert("terminal".to_string(), Value::Boolean(true));
    let config: TestCaseConfig = TestCaseConfig::from_table(&table, 0)?;
    assert_eq!(config.terminal, Some(true));
    config.validate(0)?;
    // Even `false` is rejected, which other executors could not honor either.
    let mut table: Table = build_test_table("terminal", None);
    table.insert("program".to_string(), Value::String("./bin/test-program".to_string()));
    TestCaseConfig::from_table(&table, 0)?.validate(0)?;
    for terminal in [false, true] {
        table.insert("terminal".to_string(), Value::Boolean(terminal));
        let config: TestCaseConfig = TestCaseConfig::from_table(&table, 0)?;
        assert_eq!(config.terminal, Some(terminal));
        assert!(config.validate(0).is_err(), "validate() must reject 'terminal' ({terminal})");
    }
    Ok(())
}

#[test]
fn time_limit_of_a_test_overrides_the_default() -> Result<()> {
    let mut table: Table = build_test_table("terminal", None);
    table.insert("program".to_string(), Value::String("./bin/test-program".to_string()));
    let config: TestCaseConfig = TestCaseConfig::from_table(&table, 0)?;
    assert_eq!(config.time_limit_ms, None);

    table.insert("time_limit_ms".to_string(), Value::Integer(1500));
    let config: TestCaseConfig = TestCaseConfig::from_table(&table, 0)?;
    config.validate(0)?;
    for build_mode in TestCaseConfig::KNOWN_BUILD_MODES {
        assert_eq!(config.time_limit(build_mode), Duration::from_millis(1500));
    }
    Ok(())
}

#[test]
fn time_limit_rejects_zero_negative_and_malformed_values() {
    for time_limit in [
        Value::Integer(0),
        Value::Integer(-1),
        Value::String("60s".to_string()),
    ] {
        let mut table: Table = build_test_table("empty", None);
        table.insert("time_limit_ms".to_string(), time_limit);
        let result: Result<()> =
            TestCaseConfig::from_table(&table, 0).and_then(|config| config.validate(0));
        assert!(result.is_err(), "invalid time limits must not fail every test at once");
    }
}

/// Returns the table of a valid test of the session executor.
fn build_session_table() -> Table {
    let mut table: Table = build_test_table("session", None);
    table.insert("program".to_string(), Value::String("./bin/session-init.initrd".to_string()));
    let args: Value = Value::String("-ramfs ./bin/session-init-test.img".to_string());
    table.insert("extra_nanvixd_args".to_string(), args);
    table
}

/// The session executor runs a fixed scenario, so a test of it cannot expect an exit code.
#[test]
fn validate_rejects_session_tests_that_expect_an_exit_code() -> Result<()> {
    let mut table: Table = build_session_table();
    TestCaseConfig::from_table(&table, 0)?.validate(0)?;
    table.insert("expected_exit_code".to_string(), Value::Integer(0));
    let config: TestCaseConfig = TestCaseConfig::from_table(&table, 0)?;
    assert!(config.validate(0).is_err(), "the expected exit code should be refused");
    Ok(())
}

/// The session executor takes its ramfs image, and nothing else, from the daemon arguments.
#[test]
fn validate_rejects_session_tests_without_a_ramfs_image() -> Result<()> {
    let mut table: Table = build_session_table();
    table.remove("extra_nanvixd_args");
    let config: TestCaseConfig = TestCaseConfig::from_table(&table, 0)?;
    assert!(config.validate(0).is_err(), "a test without arguments should be refused");
    for args in [
        "-ramfs",
        "-ramfs ''",
        "-mount ./bin/data",
        "-ramfs ./a.img -ramfs",
    ] {
        table.insert("extra_nanvixd_args".to_string(), Value::String(args.to_string()));
        let config: TestCaseConfig = TestCaseConfig::from_table(&table, 0)?;
        assert!(config.validate(0).is_err(), "the arguments should be refused ({args})");
    }
    Ok(())
}
