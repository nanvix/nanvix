// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;

#[test]
fn workload_spec_expected_exit_code_some() {
    let spec: WorkloadSpec =
        WorkloadSpec::new("./bin/test.elf", None, None, None, None, true, Some(0));
    assert_eq!(spec.expected_exit_code(), 0);
}

#[test]
fn workload_spec_expected_exit_code_none() {
    let spec: WorkloadSpec =
        WorkloadSpec::new("./bin/test.elf", None, None, None, None, false, None);
    assert_eq!(spec.expected_exit_code(), 0);
}

#[test]
fn workload_spec_expected_exit_code_nonzero() {
    let spec: WorkloadSpec =
        WorkloadSpec::new("./bin/test.elf", None, None, None, None, true, Some(13));
    assert_eq!(spec.expected_exit_code(), 13);
}

#[test]
fn workload_spec_expected_exit_code_negative() {
    let spec: WorkloadSpec =
        WorkloadSpec::new("./bin/test.elf", None, None, None, None, false, Some(-1));
    assert_eq!(spec.expected_exit_code(), -1);
}

#[test]
fn combine_args_env_no_args_no_env() {
    assert_eq!(combine_args_env(None, None), "");
}

#[test]
fn combine_args_env_args_only() {
    assert_eq!(combine_args_env(Some("arg1 arg2"), None), "arg1 arg2");
}

#[test]
fn combine_args_env_env_only() {
    assert_eq!(combine_args_env(None, Some("VAR=x")), ";VAR=x");
}

#[test]
fn combine_args_env_args_and_env() {
    assert_eq!(combine_args_env(Some("arg1"), Some("VAR=x")), "arg1;VAR=x");
}

#[test]
fn combine_args_env_escapes_semicolons_in_args() {
    assert_eq!(combine_args_env(Some("a;b"), Some("VAR=x")), "a\\;b;VAR=x");
}

#[test]
fn combine_args_env_escapes_semicolons_in_env() {
    assert_eq!(combine_args_env(Some("arg1"), Some("PATH=a;b")), "arg1;PATH=a\\;b");
}

#[test]
fn combine_args_env_escapes_semicolons_even_without_env() {
    assert_eq!(combine_args_env(Some("a;b"), None), "a\\;b");
}

#[test]
fn combine_args_env_empty_env_string_treated_as_absent() {
    assert_eq!(combine_args_env(Some("arg1"), Some("")), "arg1");
}

#[test]
fn combine_args_env_empty_args_string_treated_as_absent() {
    assert_eq!(combine_args_env(Some(""), Some("VAR=x")), ";VAR=x");
}

#[test]
fn combine_args_env_preserves_backslash_semicolon_in_raw_input() {
    // Raw input `\;` (literal backslash + literal semicolon) must be preserved.
    // The `;` is escaped to `\;`, producing `\\;` in the encoded output.
    // split_cmdline() interprets `\\;` as: literal `\` (next char is `\`, not `;`)
    // followed by `\;` escape → `;`. Round-trip result: `\;` — original preserved.
    assert_eq!(combine_args_env(Some("a\\;b"), None), "a\\\\;b");
}

/// Tests of how each executor stops a test that runs out of time, with a stand-in for nanvixd that
/// prints a line and then hangs.
mod time_limit {
    #[cfg(unix)]
    use crate::executor::{
        empty::empty,
        signal::{
            SignalSpec,
            test_with_signal_executor,
        },
    };
    use crate::{
        config::{
            NanvixTestConfig,
            RunnerConfig,
        },
        deadline::{
            TestDeadline,
            TestOutcome,
        },
        executor::{
            ExecutorName,
            WorkloadSpec,
            http::test_with_http_executor,
            snapshot_restore::test_with_snapshot_restore_executor,
            snapshot_save_exit::test_with_snapshot_save_exit_executor,
            terminal::test_with_terminal_executor,
        },
        log_layout::TestLogLayout,
    };
    use ::anyhow::Result;
    use ::std::{
        env,
        fs,
        net::TcpListener,
        path::{
            Path,
            PathBuf,
        },
        process,
        thread,
        time::{
            Duration,
            SystemTime,
            UNIX_EPOCH,
        },
    };
    use ::tokio::{
        runtime::Builder,
        time::timeout,
    };
    use ::tokio_util::sync::CancellationToken;

    /// Time limit of the tests that hang.
    const TIME_LIMIT: Duration = Duration::from_secs(1);
    /// Upper bound on the time that an executor takes to stop a test that ran out of time.
    const STOP_TIMEOUT: Duration = Duration::from_secs(30);
    /// Time after which the stand-in for nanvixd leaves a marker file, unless it was stopped.
    const STAND_IN_RUN_TIME: Duration = Duration::from_secs(4);
    /// Line that the stand-in for nanvixd prints as it starts.
    const STAND_IN_OUTPUT: &str = "stand-in started";

    /// Script of the stand-in for nanvixd: it prints a line, waits, and leaves a marker file.
    #[cfg(unix)]
    const STAND_IN_SCRIPT: (&str, &str) = (
        "nanvixd-stand-in.sh",
        "#!/bin/sh\necho stand-in started\nsleep 4\necho late > \"$0.ran\"\n",
    );
    /// Script of the stand-in for nanvixd: it prints a line, waits, and leaves a marker file.
    #[cfg(windows)]
    const STAND_IN_SCRIPT: (&str, &str) = (
        "nanvixd-stand-in.cmd",
        "@echo stand-in started\r\n@ping -n 5 127.0.0.1 > nul\r\n@echo late> \"%~f0.ran\"\r\n",
    );

    /// Directory, runner configuration, and log layout of a test that runs a stand-in for nanvixd.
    struct StandIn {
        directory: PathBuf,
        script: PathBuf,
        runner_config: RunnerConfig,
        log_layout: TestLogLayout,
    }

    impl StandIn {
        /// Creates a directory for a test of an executor, with the stand-in for nanvixd and the
        /// configuration of a runner that spawns it.
        fn new(executor: ExecutorName) -> Self {
            let nanos: u128 = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("system clock is set before the UNIX epoch")
                .as_nanos();
            let directory: PathBuf = env::temp_dir().join(format!(
                "nanvix-test-time-limit-{}-{}-{nanos}",
                executor.to_str(),
                process::id()
            ));
            for subdirectory in ["logs", "tmp"] {
                fs::create_dir_all(directory.join(subdirectory))
                    .expect("failed to create test directory");
            }

            let (script_name, script_text): (&str, &str) = STAND_IN_SCRIPT;
            let script: PathBuf = directory.join(script_name);
            fs::write(&script, script_text).expect("failed to write stand-in for nanvixd");
            #[cfg(unix)]
            {
                use ::std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&script, fs::Permissions::from_mode(0o755))
                    .expect("failed to make stand-in for nanvixd executable");
            }

            // A port that nothing listens on, so that the stand-in never looks ready.
            let port: u16 = TcpListener::bind("127.0.0.1:0")
                .and_then(|listener| listener.local_addr())
                .expect("failed to find a free port")
                .port();
            let config_path: PathBuf = directory.join("test.toml");
            let config_text: String = format!(
                r#"
                [runner]
                nanvixd_binary_path = '{script}'
                working_directory = '{directory}'
                log_directory = '{logs}'
                tmp_directory = '{tmp}'
                ipv4_addr = '127.0.0.1'
                port_num = {port}
                toolchain_path = '{directory}'
                sysroot_path = '{directory}'
                nanvixd_shutdown_attempts_max = 2
                nanvixd_shutdown_retry_interval_ms = 50
                nanvixd_ready_attempts_max = 600

                [[tests]]
                build_modes = ['debug']
                executor = 'empty'
                "#,
                script = script.display(),
                directory = directory.display(),
                logs = directory.join("logs").display(),
                tmp = directory.join("tmp").display(),
            );
            fs::write(&config_path, config_text).expect("failed to write runner configuration");
            let runner_config: RunnerConfig = NanvixTestConfig::from_path(&config_path)
                .expect("failed to load runner configuration")
                .runner;
            let log_layout: TestLogLayout = TestLogLayout::for_program(
                Path::new(runner_config.log_directory.as_str()),
                executor.to_str(),
                script.to_str().expect("test directory is not UTF-8"),
            )
            .expect("failed to create log layout");

            Self {
                directory,
                script,
                runner_config,
                log_layout,
            }
        }

        /// Returns the workload of the test, whose program is the stand-in, as it must exist.
        fn workload(&self) -> WorkloadSpec<'_> {
            let program: &str = self.script.to_str().expect("test directory is not UTF-8");
            WorkloadSpec::new(program, None, None, None, None, false, None)
        }

        /// Runs an executor under a time limit that expires, and checks that the executor stops
        /// the test, and with it the stand-in for nanvixd.
        fn check_stops<F, Fut>(&self, run: F)
        where
            F: FnOnce(CancellationToken) -> Fut,
            Fut: Future<Output = Result<()>>,
        {
            block_on(async {
                let deadline: TestDeadline =
                    TestDeadline::start(&CancellationToken::new(), TIME_LIMIT);
                let result: Result<()> = timeout(STOP_TIMEOUT, run(deadline.token()))
                    .await
                    .expect("the executor did not stop the test in time");
                assert!(
                    matches!(deadline.outcome(result), TestOutcome::TimedOut),
                    "the executor did not report the test as timed out"
                );
            });
            self.check_stand_in_stopped();
        }

        /// Checks that no stand-in for nanvixd lived long enough to leave its marker file.
        fn check_stand_in_stopped(&self) {
            thread::sleep(STAND_IN_RUN_TIME + TIME_LIMIT);
            let marker: PathBuf = PathBuf::from(format!("{}.ran", self.script.display()));
            assert!(!marker.exists(), "nanvixd kept running after its test ended");
        }

        /// Checks that the log of the test kept the line that the stand-in for nanvixd printed.
        fn check_output_kept(&self) {
            let stdout: String =
                fs::read_to_string(self.log_layout.allocate_runner_logs(Some(0)).stdout)
                    .expect("the output of the stopped test was not kept");
            assert!(stdout.contains(STAND_IN_OUTPUT), "unexpected output of the test: {stdout:?}");
        }
    }

    impl Drop for StandIn {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.directory);
        }
    }

    /// Runs `future` to completion on a multi-threaded runtime, as the runner does, which some
    /// teardown of the executors needs.
    fn block_on<F: Future>(future: F) -> F::Output {
        Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("failed to build tokio runtime")
            .block_on(future)
    }

    #[test]
    fn terminal_executor_stops_a_test_that_runs_out_of_time_and_keeps_its_output() {
        let stand_in: StandIn = StandIn::new(ExecutorName::Terminal);
        stand_in.check_stops(|token| {
            let (config, layout): (&RunnerConfig, &TestLogLayout) =
                (&stand_in.runner_config, &stand_in.log_layout);
            test_with_terminal_executor(config, 1, stand_in.workload(), layout, &[], token)
        });
        stand_in.check_output_kept();
    }

    #[test]
    fn terminal_executor_keeps_the_output_of_runs_whose_streams_time_out() {
        let mut stand_in: StandIn = StandIn::new(ExecutorName::Terminal);
        stand_in.runner_config.stream_collection_timeout_ms = 500;
        let (config, layout): (&RunnerConfig, &TestLogLayout) =
            (&stand_in.runner_config, &stand_in.log_layout);
        let token: CancellationToken = CancellationToken::new();
        let result: Result<()> = block_on(test_with_terminal_executor(
            config,
            1,
            stand_in.workload(),
            layout,
            &[],
            token,
        ));
        assert!(result.is_err(), "the streams of the stand-in for nanvixd did not time out");
        stand_in.check_stand_in_stopped();
        stand_in.check_output_kept();
    }

    #[test]
    fn http_executor_stops_a_test_that_runs_out_of_time() {
        let stand_in: StandIn = StandIn::new(ExecutorName::Http);
        stand_in.check_stops(|token| {
            let (config, layout): (&RunnerConfig, &TestLogLayout) =
                (&stand_in.runner_config, &stand_in.log_layout);
            test_with_http_executor(config, 1, stand_in.workload(), None, layout, &[], token)
        });
    }

    #[test]
    fn snapshot_restore_executor_stops_a_test_that_runs_out_of_time() {
        let stand_in: StandIn = StandIn::new(ExecutorName::SnapshotRestore);
        stand_in.check_stops(|token| {
            let (config, layout): (&RunnerConfig, &TestLogLayout) =
                (&stand_in.runner_config, &stand_in.log_layout);
            let workload: WorkloadSpec<'_> = stand_in.workload();
            test_with_snapshot_restore_executor(config, 1, workload, false, layout, &[], token)
        });
    }

    #[test]
    fn snapshot_save_exit_executor_stops_a_test_that_runs_out_of_time() {
        let stand_in: StandIn = StandIn::new(ExecutorName::SnapshotSaveExit);
        stand_in.check_stops(|token| {
            let (config, layout): (&RunnerConfig, &TestLogLayout) =
                (&stand_in.runner_config, &stand_in.log_layout);
            let workload: WorkloadSpec<'_> = stand_in.workload();
            test_with_snapshot_save_exit_executor(config, 1, workload, layout, &[], token)
        });
    }

    #[cfg(unix)]
    #[test]
    fn signal_executor_stops_a_test_that_runs_out_of_time() {
        let stand_in: StandIn = StandIn::new(ExecutorName::Signal);
        stand_in.check_stops(|token| {
            let (config, layout): (&RunnerConfig, &TestLogLayout) =
                (&stand_in.runner_config, &stand_in.log_layout);
            let signal: SignalSpec<'_> = SignalSpec::new("SIGTERM", false);
            test_with_signal_executor(config, 1, stand_in.workload(), signal, layout, &[], token)
        });
    }

    #[cfg(unix)]
    #[test]
    fn empty_executor_stops_a_test_that_runs_out_of_time() {
        let stand_in: StandIn = StandIn::new(ExecutorName::Empty);
        stand_in.check_stops(|token| {
            empty(&stand_in.runner_config, 1, &stand_in.log_layout, &[], token)
        });
    }
}
