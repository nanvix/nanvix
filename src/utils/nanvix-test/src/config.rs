// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use ::anyhow::Result;
use ::globset::GlobSet;
use ::std::{
    fs,
    path::{
        Path,
        PathBuf,
    },
    time::Duration,
};
use ::toml::{
    Value,
    value::Table,
};

//==================================================================================================
// Constants
//==================================================================================================

// -------------------------------------------------------------------------------------------------
// Nanvix Daemon Shutdown Configuration
// -------------------------------------------------------------------------------------------------
// These values control how long the test harness waits for nanvixd to exit gracefully after
// sending SIGINT. If the timeout is exceeded, SIGKILL is sent.
//
// 10 attempts × 100ms = 1 second total.
// This is sufficient for nanvixd to stop the user VM and perform basic cleanup.
// -------------------------------------------------------------------------------------------------

/// Default number of Nanvix Daemon shutdown attempts when omitted in the TOML file.
const DEFAULT_NANVIXD_SHUTDOWN_ATTEMPTS_MAX: usize = 10;
/// Default Nanvix Daemon shutdown retry interval (in milliseconds) when omitted in the TOML file.
const DEFAULT_NANVIXD_SHUTDOWN_RETRY_INTERVAL_MS: u64 = 100;

// -------------------------------------------------------------------------------------------------
// Nanvix Daemon Readiness Configuration
// -------------------------------------------------------------------------------------------------
// These values control how long the test harness waits for nanvixd to become ready (accept HTTP
// connections) after spawning. The daemon must bind its HTTP socket and initialize the sandbox
// cache before accepting requests.
//
// Total timeout: 50 attempts × 100ms = 5 seconds.
// -------------------------------------------------------------------------------------------------

/// Default number of readiness probes issued before giving up on the Nanvix Daemon HTTP endpoint.
const DEFAULT_NANVIXD_READY_ATTEMPTS_MAX: usize = 50;
/// Default interval (in milliseconds) between Nanvix Daemon readiness probes.
const DEFAULT_NANVIXD_READY_RETRY_INTERVAL_MS: u64 = 100;

// -------------------------------------------------------------------------------------------------
// Test Iteration Configuration
// -------------------------------------------------------------------------------------------------

/// Default iteration count for the requested test case when not specified.
const DEFAULT_TEST_ITERATIONS: usize = 1;

// -------------------------------------------------------------------------------------------------
// User VM Cleanup Configuration
// -------------------------------------------------------------------------------------------------
// Brief pause between User VM teardowns to avoid resource contention (file descriptors, sockets).
// -------------------------------------------------------------------------------------------------

/// Default delay (in milliseconds) before launching another User VM.
const DEFAULT_CLEANUP_USERVM_SLEEP_DURATION_MS: u64 = 10;

// -------------------------------------------------------------------------------------------------
// Stream Collection Configuration
// -------------------------------------------------------------------------------------------------
// Maximum time allowed for collecting stdout/stderr from interactive workloads. Allow 5 minutes
// on Unix and 10 minutes on Windows for long-running tests (stress tests, interpreter benchmarks
// like QuickJS test suites) that may produce output over extended periods.
// -------------------------------------------------------------------------------------------------

/// Default stream collection timeout (in milliseconds) on Unix hosts.
#[cfg(unix)]
const DEFAULT_STREAM_COLLECTION_TIMEOUT_MS: u64 = 300_000;

/// Default stream collection timeout (in milliseconds) on Windows hosts.
#[cfg(windows)]
const DEFAULT_STREAM_COLLECTION_TIMEOUT_MS: u64 = 600_000;

// -------------------------------------------------------------------------------------------------
// Test Time Limit Configuration
// -------------------------------------------------------------------------------------------------
// Maximum time that a test may take, all its iterations included, before the runner stops it and
// fails it. Tests take about as long in debug and release builds, and the slowest one takes a few
// minutes. Each default exceeds the stream collection timeout of the host, after which the terminal
// executor retries a run that wedged, by enough for a typical test to run again (4 minutes on Unix,
// 1 on Windows), and stays short enough for the other tests of a CI shard to run afterwards before
// the timeout of their step. A test that needs more time sets its own limit.
// -------------------------------------------------------------------------------------------------

/// Default time limit (in milliseconds) of a test in debug builds on Unix hosts.
#[cfg(unix)]
const DEFAULT_TEST_TIME_LIMIT_DEBUG_MS: u64 = 540_000;

/// Default time limit (in milliseconds) of a test in release builds on Unix hosts.
#[cfg(unix)]
const DEFAULT_TEST_TIME_LIMIT_RELEASE_MS: u64 = 540_000;

/// Default time limit (in milliseconds) of a test in debug builds on Windows hosts.
#[cfg(windows)]
const DEFAULT_TEST_TIME_LIMIT_DEBUG_MS: u64 = 660_000;

/// Default time limit (in milliseconds) of a test in release builds on Windows hosts.
#[cfg(windows)]
const DEFAULT_TEST_TIME_LIMIT_RELEASE_MS: u64 = 660_000;

// -------------------------------------------------------------------------------------------------
// Gateway Connection Configuration
// -------------------------------------------------------------------------------------------------
// These values control the client-side connection loop when connecting to a User VM gateway
// socket. User VM startup time is variable (depends on kernel boot and workload size), so
// exponential backoff is used.
//
// Max attempts: 100, with exponential backoff from 10ms to 500ms.
// Total timeout: 15 seconds hard cap on the connection loop.
// -------------------------------------------------------------------------------------------------

/// Default maximum number of gateway connection attempts before failing a spawn.
const DEFAULT_GATEWAY_CONNECT_MAX_ATTEMPTS: usize = 100;
/// Default initial backoff (in milliseconds) between gateway connection retries.
const DEFAULT_GATEWAY_CONNECT_INITIAL_BACKOFF_MS: u64 = 10;
/// Default maximum backoff (in milliseconds) between gateway connection retries.
const DEFAULT_GATEWAY_CONNECT_MAX_BACKOFF_MS: u64 = 500;
/// Default timeout (in milliseconds) applied to the gateway connection loop.
const DEFAULT_GATEWAY_CONNECT_TIMEOUT_MS: u64 = 15_000;

// -------------------------------------------------------------------------------------------------
// Miscellaneous
// -------------------------------------------------------------------------------------------------

/// Default Nanvix Daemon executable on Unix hosts.
#[cfg(unix)]
const DEFAULT_NANVIXD_BINARY_PATH: &str = "./bin/nanvixd.elf";

/// Default Nanvix Daemon executable on Windows hosts.
#[cfg(windows)]
const DEFAULT_NANVIXD_BINARY_PATH: &str = "./bin/nanvixd.exe";

/// Default temporary directory used for runner cleanup on Unix hosts.
#[cfg(unix)]
const DEFAULT_TMP_DIRECTORY: &str = "/tmp";

/// Default temporary directory used for runner cleanup on Windows hosts.
#[cfg(windows)]
const DEFAULT_TMP_DIRECTORY: &str = ".";

/// Placeholder token replaced with the configured sysroot path inside test definitions.
const SYSROOT_PATH_PLACEHOLDER: &str = "${sysroot_path}";

//==================================================================================================
// Nanvix Test Configuration
//==================================================================================================

///
/// # Description
///
/// Complete Nanvix test configuration loaded from a TOML definition.
///
pub struct NanvixTestConfig {
    /// Runner configuration applied when spawning the Nanvix Daemon.
    pub runner: RunnerConfig,
    /// List of test cases to execute sequentially.
    pub tests: Vec<TestCaseConfig>,
}

impl NanvixTestConfig {
    ///
    /// # Description
    ///
    /// Loads the Nanvix test configuration from a TOML file.
    ///
    /// # Parameters
    ///
    /// - `path`: Path to the TOML configuration file.
    ///
    /// # Return Value
    ///
    /// Returns the parsed configuration when the file is readable and valid; returns an error
    /// when file I/O, TOML parsing, or validation fails.
    ///
    pub fn from_path(path: &Path) -> Result<Self> {
        let contents: String = match fs::read_to_string(path) {
            Ok(data) => data,
            Err(error) => {
                let reason: String = format!(
                    "failed to read nanvix-test config (path={}, error={error})",
                    path.display()
                );
                return Err(::anyhow::anyhow!(reason));
            },
        };

        let parsed_value: Value = match ::toml::from_str(contents.as_str()) {
            Ok(parsed) => parsed,
            Err(error) => {
                let reason: String = format!(
                    "failed to parse nanvix-test config (path={}, error={error})",
                    path.display()
                );
                return Err(::anyhow::anyhow!(reason));
            },
        };

        let mut config: NanvixTestConfig = NanvixTestConfig::from_toml_value(parsed_value)?;

        let base_dir: &Path = match path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent,
            _ => Path::new("."),
        };
        config.runner.resolve_paths(base_dir)?;

        for (index, test_config) in config.tests.iter_mut().enumerate() {
            test_config.apply_runner_placeholders(&config.runner);
            test_config.resolve_paths(base_dir, index)?;
            test_config.validate(index)?;
        }

        Ok(config)
    }

    ///
    /// # Description
    ///
    /// Builds a `NanvixTestConfig` structure from the parsed TOML root value.
    ///
    /// # Parameters
    ///
    /// - `value`: Parsed TOML representation of the configuration file.
    ///
    /// # Return Value
    ///
    /// Returns the fully populated configuration tree when the TOML schema matches the expected
    /// layout; returns an error when the `runner` or `tests` tables are malformed.
    ///
    /// # Errors
    ///
    /// Returns an error when the root value is not a table or nested entries use unexpected
    /// types.
    ///
    fn from_toml_value(value: Value) -> Result<Self> {
        let root_table: Table = match value {
            Value::Table(table) => table,
            other => {
                let reason: String = format!(
                    "nanvix-test config must be a TOML table (found={})",
                    describe_toml_type(&other)
                );
                return Err(::anyhow::anyhow!(reason));
            },
        };

        let runner_table: &Table = get_required_table(&root_table, "runner", "runner")?;
        let runner: RunnerConfig = RunnerConfig::from_table(runner_table)?;

        let test_entries: &Vec<Value> = get_required_array(&root_table, "tests", "tests")?;
        if test_entries.is_empty() {
            let reason: String =
                "at least one test entry must be provided under '[[tests]]'".to_string();
            return Err(::anyhow::anyhow!(reason));
        }

        let mut tests: Vec<TestCaseConfig> = Vec::with_capacity(test_entries.len());
        for (index, entry) in test_entries.iter().enumerate() {
            let field_name: String = format!("tests[{index}]");
            let entry_table: &Table = match entry {
                Value::Table(table) => table,
                other => {
                    let reason: String = format!(
                        "{field_name} must be a table (found={})",
                        describe_toml_type(other)
                    );
                    return Err(::anyhow::anyhow!(reason));
                },
            };
            tests.push(TestCaseConfig::from_table(entry_table, index)?);
        }

        Ok(Self { runner, tests })
    }
}

//==================================================================================================
// Runner Configuration
//==================================================================================================

///
/// # Description
///
/// Configuration required to spawn a Nanvix Daemon instance.
#[allow(dead_code)]
#[derive(Clone)]
pub struct RunnerConfig {
    /// Path to the Nanvix Daemon executable that should be launched.
    pub nanvixd_binary_path: String,
    /// Directory used as the current working directory for the Nanvix Daemon.
    pub working_directory: String,
    /// Directory where Nanvix Daemon stdout/stderr logs are written.
    pub log_directory: String,
    /// Directory scanned for temporary artifacts created during Nanvix test runs.
    pub tmp_directory: String,
    /// IPv4 address where the Nanvix Daemon should listen for HTTP requests.
    pub ipv4_addr: String,
    /// TCP port where the Nanvix Daemon exposes its HTTP endpoint.
    pub port_num: u16,
    /// Flag enabling fatal mode, causing warnings to fail tests when set to `true`.
    pub fatal: bool,
    /// Path to the toolchain root; its `bin/` directory is forwarded to the Nanvix Daemon.
    pub toolchain_path: String,
    /// Path to the sysroot that hosts interpreter runtimes and shared assets.
    pub sysroot_path: String,
    /// Maximum number of Nanvix Daemon shutdown polling attempts before giving up.
    pub nanvixd_shutdown_attempts_max: usize,
    /// Milliseconds to wait between Nanvix Daemon shutdown polling attempts.
    pub nanvixd_shutdown_retry_interval_ms: u64,
    /// Maximum number of readiness probes issued before giving up on the Nanvix Daemon HTTP endpoint.
    pub nanvixd_ready_attempts_max: usize,
    /// Interval (in milliseconds) between readiness probes for the Nanvix Daemon HTTP endpoint.
    pub nanvixd_ready_retry_interval_ms: u64,
    /// Milliseconds to wait after tearing down a User VM before spawning the next workload.
    pub cleanup_uservm_sleep_duration_ms: u64,
    /// Maximum time (in milliseconds) allowed for collecting interactive stdout/stderr streams.
    pub stream_collection_timeout_ms: u64,
    /// Maximum number of attempts performed while connecting to a uservm gateway.
    pub gateway_connect_max_attempts: usize,
    /// Initial backoff (in milliseconds) between uservm gateway connection retries.
    pub gateway_connect_initial_backoff_ms: u64,
    /// Maximum backoff (in milliseconds) between uservm gateway connection retries.
    pub gateway_connect_max_backoff_ms: u64,
    /// Maximum time (in milliseconds) spent attempting to connect to the uservm gateway.
    pub gateway_connect_timeout_ms: u64,
}

impl RunnerConfig {
    ///
    /// # Description
    ///
    /// Parses the `[runner]` table from the TOML configuration and produces a `RunnerConfig`
    /// instance.
    ///
    /// # Parameters
    ///
    /// - `table`: Key/value map containing the runner configuration fields.
    ///
    /// # Return Value
    ///
    /// Returns the parsed `RunnerConfig` when every required field is present and valid; returns
    /// an error when parsing fails or a field uses an unexpected type.
    ///
    fn from_table(table: &Table) -> Result<Self> {
        Ok(Self {
            nanvixd_binary_path: read_string_with_default(
                table,
                "nanvixd_binary_path",
                "runner.nanvixd_binary_path",
                default_nanvixd_binary_path,
            )?,
            working_directory: read_required_string(
                table,
                "working_directory",
                "runner.working_directory",
            )?,
            log_directory: read_required_string(table, "log_directory", "runner.log_directory")?,
            tmp_directory: read_string_with_default(
                table,
                "tmp_directory",
                "runner.tmp_directory",
                default_tmp_directory,
            )?,
            ipv4_addr: read_required_string(table, "ipv4_addr", "runner.ipv4_addr")?,
            port_num: read_u16_required(table, "port_num", "runner.port_num")?,
            fatal: read_bool_with_default(table, "fatal", "runner.fatal", false)?,
            toolchain_path: read_required_string(table, "toolchain_path", "runner.toolchain_path")?,
            sysroot_path: read_required_non_empty_string(
                table,
                "sysroot_path",
                "runner.sysroot_path",
            )?,
            nanvixd_shutdown_attempts_max: read_usize_with_default(
                table,
                "nanvixd_shutdown_attempts_max",
                "runner.nanvixd_shutdown_attempts_max",
                default_nanvixd_shutdown_attempts_max(),
            )?,
            nanvixd_shutdown_retry_interval_ms: read_u64_with_default(
                table,
                "nanvixd_shutdown_retry_interval_ms",
                "runner.nanvixd_shutdown_retry_interval_ms",
                default_nanvixd_shutdown_retry_interval_ms(),
            )?,
            nanvixd_ready_attempts_max: read_usize_with_default(
                table,
                "nanvixd_ready_attempts_max",
                "runner.nanvixd_ready_attempts_max",
                default_nanvixd_ready_attempts_max(),
            )?,
            nanvixd_ready_retry_interval_ms: read_u64_with_default(
                table,
                "nanvixd_ready_retry_interval_ms",
                "runner.nanvixd_ready_retry_interval_ms",
                default_nanvixd_ready_retry_interval_ms(),
            )?,
            cleanup_uservm_sleep_duration_ms: read_u64_with_default(
                table,
                "cleanup_uservm_sleep_duration_ms",
                "runner.cleanup_uservm_sleep_duration_ms",
                default_cleanup_uservm_sleep_duration_ms(),
            )?,
            stream_collection_timeout_ms: read_u64_with_default(
                table,
                "stream_collection_timeout_ms",
                "runner.stream_collection_timeout_ms",
                default_stream_collection_timeout_ms(),
            )?,
            gateway_connect_max_attempts: read_usize_with_default(
                table,
                "gateway_connect_max_attempts",
                "runner.gateway_connect_max_attempts",
                default_gateway_connect_max_attempts(),
            )?,
            gateway_connect_initial_backoff_ms: read_u64_with_default(
                table,
                "gateway_connect_initial_backoff_ms",
                "runner.gateway_connect_initial_backoff_ms",
                default_gateway_connect_initial_backoff_ms(),
            )?,
            gateway_connect_max_backoff_ms: read_u64_with_default(
                table,
                "gateway_connect_max_backoff_ms",
                "runner.gateway_connect_max_backoff_ms",
                default_gateway_connect_max_backoff_ms(),
            )?,
            gateway_connect_timeout_ms: read_u64_with_default(
                table,
                "gateway_connect_timeout_ms",
                "runner.gateway_connect_timeout_ms",
                default_gateway_connect_timeout_ms(),
            )?,
        })
    }

    ///
    /// # Description
    ///
    /// Resolves relative paths using the directory that contains the TOML file.
    ///
    /// # Parameters
    ///
    /// - `base_dir`: Directory used to resolve relative paths.
    ///
    /// # Return Value
    ///
    /// Returns `Ok(())` once all relative paths are resolved successfully; returns an error when
    /// any resolved path cannot be represented as UTF-8.
    ///
    pub fn resolve_paths(&mut self, base_dir: &Path) -> Result<()> {
        let invocation_dir: PathBuf = current_working_directory()?;

        self.nanvixd_binary_path = resolve_with_invocation_dirs(
            base_dir,
            invocation_dir.as_path(),
            self.nanvixd_binary_path.as_str(),
            "runner.nanvixd_binary_path",
        )?;
        self.working_directory = resolve_with_invocation_dirs(
            base_dir,
            invocation_dir.as_path(),
            self.working_directory.as_str(),
            "runner.working_directory",
        )?;
        self.log_directory = resolve_with_invocation_dirs(
            base_dir,
            invocation_dir.as_path(),
            self.log_directory.as_str(),
            "runner.log_directory",
        )?;
        self.tmp_directory = resolve_with_invocation_dirs(
            base_dir,
            invocation_dir.as_path(),
            self.tmp_directory.as_str(),
            "runner.tmp_directory",
        )?;
        self.toolchain_path = resolve_with_invocation_dirs(
            base_dir,
            invocation_dir.as_path(),
            self.toolchain_path.as_str(),
            "runner.toolchain_path",
        )?;
        self.sysroot_path = resolve_with_invocation_dirs(
            base_dir,
            invocation_dir.as_path(),
            self.sysroot_path.as_str(),
            "runner.sysroot_path",
        )?;

        Ok(())
    }

    ///
    /// # Description
    ///
    /// Builds the IPv4:port socket string used to reach the Nanvix Daemon HTTP endpoint.
    ///
    /// # Return Value
    ///
    /// Returns a socket address string formatted as `addr:port`.
    ///
    pub fn http_endpoint(&self) -> String {
        format!("{}:{}", self.ipv4_addr, self.port_num)
    }
}

//==================================================================================================
// Test Case Configuration
//==================================================================================================

///
/// # Description
///
/// Description of the test case that should be executed.
///
pub struct TestCaseConfig {
    /// Executor identifier requested for the test case (e.g., `empty`, `http`, `terminal`).
    pub executor: String,
    /// Name for the test case. If none specified, defaults to an autogenerated name
    /// based on the executor and program path (e.g., http/echo-rust-nostd.elf).
    pub name: String,
    /// Number of times the test case should run.
    pub iterations: usize,
    /// Optional program path required by some test cases.
    pub program: Option<String>,
    /// Optional command-line arguments forwarded to the workload under test.
    pub program_args: Option<String>,
    /// Optional input payload forwarded to the workload under test.
    pub input: Option<String>,
    /// Optional output payload used when validating the workload response.
    pub expected_output: Option<String>,
    /// Flag indicating that the workload must not produce any stdout output.
    pub expect_empty_output: bool,
    /// Optional extra arguments passed directly to nanvixd.
    pub extra_nanvixd_args: Option<String>,
    /// Optional expected exit code that the workload must produce.
    pub expected_exit_code: Option<i32>,
    /// Optional list of machine types on which this test should run.
    pub runs_on: Option<Vec<String>>,
    /// Optional list of host operating systems (`linux`, `windows`). Absent means all hosts.
    pub hosts: Option<Vec<String>>,
    /// Optional list of guest target architectures (e.g. `x86`, `x86_64`) on which this test
    /// should run. Absent means the test runs on every target. Gates suites that only build or
    /// run on a specific guest ABI — for example the dlfcn dynamic-linker and setjmp suites are
    /// i686-only — so the harness skips them (instead of failing on a missing image) when the
    /// active `TARGET` is not listed.
    pub targets: Option<Vec<String>>,
    /// Required, non-empty list of build modes (`debug`, `release`) in which this test should run.
    /// The test is skipped in any build mode not listed. This gates heavy tests to builds where
    /// they are tractable: a test that loads a large image many times is prohibitively slow under a
    /// `debug` (trace-enabled) build, where the kernel emits per-page trace over a byte-at-a-time
    /// UART, but completes quickly under a `release` (trace-disabled) build.
    pub build_modes: Vec<String>,
    /// Optional environment variables forwarded to the workload under test.
    /// Formatted as space-separated `KEY=VALUE` pairs (e.g., `"FOO=bar BAZ=qux"`).
    pub program_env: Option<String>,
    /// Optional padding length used to generate a synthetic `program_args` string at runtime.
    /// When set, the runner creates a repeated-character string of exactly this many bytes and
    /// uses it as `program_args`. Mutually exclusive with `program_args`.
    pub program_args_padding_len: Option<usize>,
    /// Name of the signal (e.g., `SIGTERM`) that the `signal` executor sends to nanvixd while the
    /// workload is running. Required by the `signal` executor, and rejected by every other one.
    pub signal: Option<String>,
    /// Flag indicating that the `signal` executor keeps a WAIT request in flight when it signals
    /// nanvixd, as the containerd shim does to learn the exit code of the workload. Only
    /// supported by the `signal` executor.
    pub wait_in_flight: bool,
    /// Number of the signal (e.g., 15 for `SIGTERM`) of a KILL request with which the `http`
    /// executor stops the workload once it produced its expected output, instead of waiting for
    /// it to exit. nanvixd delivers any signal but `SIGKILL` to the workload, which then has a grace
    /// period to exit before the executor stops it with `SIGKILL`. The executor never closes the
    /// input of the workload, so that a workload that reads its input until the end keeps running.
    /// Only supported by the `http` executor.
    pub kill_signal: Option<u32>,
    /// Flag indicating that every guest run must print a different stdout, as runs that draw
    /// entropy do. The `snapshot-restore` executor then restores each snapshot twice, so that both
    /// cold boots and restores of the same snapshot are compared. Only supported by the
    /// `snapshot-restore` executor.
    pub distinct_output: bool,
    /// Optional maximum time (in milliseconds) that the test may take, all its iterations
    /// included, before the runner stops it and fails it. Absent means the default of the host
    /// and build mode (see [`TestCaseConfig::time_limit()`]).
    pub time_limit_ms: Option<u64>,
    /// Non-empty text that the standard error of the workload must be. The `http` executor then
    /// names host endpoints for the standard streams of the workload instead of using the gateway:
    /// FIFOs on Unix, named pipes on Windows. As they carry nothing but these streams, the standard
    /// output must then be exactly `expected_output`, or empty without it. Only supported by the
    /// `http` executor, without `kill_signal`.
    pub expected_error: Option<String>,
    /// Flag indicating that the `http` executor reads the gateway of the workload until it closes,
    /// as the workload exits, and requires it to carry exactly `expected_output`, instead of reading
    /// it up to the first copy of `expected_output`, which tolerates output before and after it.
    /// Only supported by the `http` executor, with a non-empty `expected_output`, and neither
    /// `kill_signal`, whose workload keeps the gateway open, nor `expected_error`, whose workload
    /// has no gateway.
    pub exact_output: bool,
    /// Flag indicating that the `http` executor first runs the workload with `--snapshot`, under a
    /// Nanvix Daemon whose kernel takes the snapshot that the workload requests, as the
    /// `snapshot-restore` executor does, and then restores that snapshot in each iteration, under a
    /// Nanvix Daemon started with `-snapshot`, whose request then gets the input of the test and
    /// must produce its expected output and exit code. Only supported by the `http` executor.
    pub snapshot: bool,
    /// Whether the `http` executor asks nanvixd for a terminal console (line editing and echo) in
    /// its NEW request, if set and true, instead of a pipe. Only supported by the `http` executor:
    /// the others take no value, as their consoles are what they are.
    pub terminal: Option<bool>,
}

impl TestCaseConfig {
    /// Build modes recognized by the `build_modes` gate and by the active `BUILD_MODE` selector.
    pub const KNOWN_BUILD_MODES: [&'static str; 2] = ["debug", "release"];

    /// Host operating systems recognized by the `hosts` gate.
    pub const KNOWN_HOSTS: [&'static str; 2] = ["linux", "windows"];

    /// Signals that the `signal` executor may send to nanvixd: the ones that nanvixd handles to
    /// shut down gracefully.
    pub const KNOWN_SIGNALS: [&'static str; 4] = ["SIGINT", "SIGTERM", "SIGHUP", "SIGQUIT"];

    ///
    /// # Description
    ///
    /// Parses a single `[[tests]]` entry from the TOML configuration and populates a
    /// `TestCaseConfig` structure.
    ///
    /// # Parameters
    ///
    /// - `table`: TOML table that stores the test case fields.
    /// - `index`: Position of the entry within the `tests` array (used for error reporting).
    ///
    /// # Return Value
    ///
    /// Returns the parsed test case configuration when all fields are valid; returns an error
    /// when a required key is missing or of the wrong type.
    ///
    fn from_table(table: &Table, index: usize) -> Result<Self> {
        let entry_prefix: String = format!("tests[{index}]");
        let name_field: String = format!("{entry_prefix}.name");
        let executor_field: String = format!("{entry_prefix}.executor");
        let iterations_field: String = format!("{entry_prefix}.iterations");
        let program_field: String = format!("{entry_prefix}.program");
        let program_args_field: String = format!("{entry_prefix}.program_args");
        let input_field: String = format!("{entry_prefix}.input");
        let expected_output_field: String = format!("{entry_prefix}.expected_output");
        let expect_empty_output_field: String = format!("{entry_prefix}.expect_empty_output");
        let extra_nanvixd_args_field: String = format!("{entry_prefix}.extra_nanvixd_args");
        let expected_exit_code_field: String = format!("{entry_prefix}.expected_exit_code");
        let runs_on_field: String = format!("{entry_prefix}.runs_on");
        let hosts_field: String = format!("{entry_prefix}.hosts");
        let targets_field: String = format!("{entry_prefix}.targets");
        let build_modes_field: String = format!("{entry_prefix}.build_modes");
        let program_env_field: String = format!("{entry_prefix}.program_env");
        let program_args_padding_len_field: String =
            format!("{entry_prefix}.program_args_padding_len");
        let signal_field: String = format!("{entry_prefix}.signal");
        let wait_in_flight_field: String = format!("{entry_prefix}.wait_in_flight");
        let kill_signal_field: String = format!("{entry_prefix}.kill_signal");
        let distinct_output_field: String = format!("{entry_prefix}.distinct_output");
        let time_limit_ms_field: String = format!("{entry_prefix}.time_limit_ms");
        let expected_error_field: String = format!("{entry_prefix}.expected_error");
        let exact_output_field: String = format!("{entry_prefix}.exact_output");
        let snapshot_field: String = format!("{entry_prefix}.snapshot");
        let terminal_field: String = format!("{entry_prefix}.terminal");

        Ok(Self {
            executor: read_required_string(table, "executor", executor_field.as_str())?,
            iterations: read_usize_with_default(
                table,
                "iterations",
                iterations_field.as_str(),
                default_test_iterations(),
            )?,
            program: read_optional_string(table, "program", program_field.as_str())?,
            program_args: read_optional_string(table, "program_args", program_args_field.as_str())?,
            name: read_optional_name_field(table, "name", name_field.as_str())?,
            input: read_optional_string(table, "input", input_field.as_str())?,
            expected_output: read_optional_string(
                table,
                "expected_output",
                expected_output_field.as_str(),
            )?,
            expect_empty_output: read_bool_with_default(
                table,
                "expect_empty_output",
                expect_empty_output_field.as_str(),
                false,
            )?,
            extra_nanvixd_args: read_optional_string(
                table,
                "extra_nanvixd_args",
                extra_nanvixd_args_field.as_str(),
            )?,
            expected_exit_code: read_optional_i32(
                table,
                "expected_exit_code",
                expected_exit_code_field.as_str(),
            )?,
            runs_on: read_optional_string_array(table, "runs_on", runs_on_field.as_str())?,
            hosts: read_optional_string_array(table, "hosts", hosts_field.as_str())?,
            targets: read_optional_string_array(table, "targets", targets_field.as_str())?,
            build_modes: read_optional_string_array(
                table,
                "build_modes",
                build_modes_field.as_str(),
            )?
            .ok_or_else(|| ::anyhow::anyhow!("{build_modes_field} is a required field"))?,
            program_env: read_optional_string(table, "program_env", program_env_field.as_str())?,
            program_args_padding_len: read_optional_usize(
                table,
                "program_args_padding_len",
                program_args_padding_len_field.as_str(),
            )?,
            signal: read_optional_string(table, "signal", signal_field.as_str())?,
            wait_in_flight: read_bool_with_default(
                table,
                "wait_in_flight",
                wait_in_flight_field.as_str(),
                false,
            )?,
            kill_signal: read_optional_usize(table, "kill_signal", kill_signal_field.as_str())?
                .map(u32::try_from)
                .transpose()
                .map_err(|error| ::anyhow::anyhow!("{kill_signal_field} is too large ({error})"))?,
            distinct_output: read_bool_with_default(
                table,
                "distinct_output",
                distinct_output_field.as_str(),
                false,
            )?,
            time_limit_ms: table
                .get("time_limit_ms")
                .map(|value| parse_non_negative_integer(value, time_limit_ms_field.as_str()))
                .transpose()?,
            expected_error: read_optional_string(
                table,
                "expected_error",
                expected_error_field.as_str(),
            )?,
            exact_output: read_bool_with_default(
                table,
                "exact_output",
                exact_output_field.as_str(),
                false,
            )?,
            snapshot: read_bool_with_default(table, "snapshot", snapshot_field.as_str(), false)?,
            terminal: table
                .contains_key("terminal")
                .then(|| read_bool_with_default(table, "terminal", terminal_field.as_str(), false))
                .transpose()?,
        })
    }

    ///
    /// # Description
    ///
    /// Validates the parsed test case configuration.
    ///
    /// # Parameters
    ///
    /// - `index`: Position of the test case in the configuration (used for error reporting).
    ///
    /// # Return Value
    ///
    /// Returns `Ok(())` when the test case definition is valid; returns an error if iterations are
    /// zero or required fields are missing for the selected executor name.
    ///
    pub fn validate(&self, index: usize) -> Result<()> {
        if self.iterations == 0 {
            let reason: String = format!(
                "tests[{index}] iterations must be greater than zero (executor={})",
                self.executor
            );
            return Err(::anyhow::anyhow!(reason));
        }

        if self.time_limit_ms == Some(0) {
            let reason: String = format!(
                "tests[{index}] time_limit_ms must be greater than zero (executor={})",
                self.executor
            );
            return Err(::anyhow::anyhow!(reason));
        }

        if ["http", "terminal", "signal", "session"].contains(&self.executor.as_str())
            && self.program.is_none()
        {
            let reason: String = format!(
                "tests[{index}] requires the 'program' field when executor is '{}'",
                self.executor
            );
            return Err(::anyhow::anyhow!(reason));
        }

        match (self.executor.as_str(), self.signal.as_deref()) {
            ("signal", None) => {
                let reason: String =
                    format!("tests[{index}] requires the 'signal' field when executor is 'signal'");
                return Err(::anyhow::anyhow!(reason));
            },
            ("signal", Some(signal)) if !Self::KNOWN_SIGNALS.contains(&signal) => {
                let reason: String = format!(
                    "tests[{index}] has an unknown signal '{signal}' (known signals: {})",
                    Self::KNOWN_SIGNALS.join(", ")
                );
                return Err(::anyhow::anyhow!(reason));
            },
            ("signal", Some(_)) | (_, None) => {},
            (executor, Some(_)) => {
                let reason: String = format!(
                    "tests[{index}] cannot set 'signal' when executor is '{executor}' (only the \
                     'signal' executor sends signals)"
                );
                return Err(::anyhow::anyhow!(reason));
            },
        }

        if self.wait_in_flight && self.executor != "signal" {
            let reason: String = format!(
                "tests[{index}] cannot set 'wait_in_flight' when executor is '{}' (only the \
                 'signal' executor supports it)",
                self.executor
            );
            return Err(::anyhow::anyhow!(reason));
        }

        if self.kill_signal.is_some() && self.executor != "http" {
            let reason: String = format!(
                "tests[{index}] cannot set 'kill_signal' when executor is '{}' (only the 'http' \
                 executor supports it)",
                self.executor
            );
            return Err(::anyhow::anyhow!(reason));
        }

        // The input of a workload that is stopped stays open, so its output never ends: only the
        // expected output tells when to stop it.
        if self.kill_signal.is_some() && self.expected_output.as_deref().unwrap_or("").is_empty() {
            let reason: String = format!(
                "tests[{index}] must set a non-empty 'expected_output' along with 'kill_signal'"
            );
            return Err(::anyhow::anyhow!(reason));
        }

        if self.distinct_output && self.executor != "snapshot-restore" {
            let reason: String = format!(
                "tests[{index}] cannot set 'distinct_output' when executor is '{}' (only the \
                 'snapshot-restore' executor supports it)",
                self.executor
            );
            return Err(::anyhow::anyhow!(reason));
        }

        if self.terminal.is_some() && self.executor != "http" {
            let reason: String = format!(
                "tests[{index}] cannot set 'terminal' when executor is '{}' (only the 'http' \
                 executor supports it)",
                self.executor
            );
            return Err(::anyhow::anyhow!(reason));
        }

        // An expected error must name some error, which tells the standard error apart from the
        // standard output.
        if let Some(expected_error) = &self.expected_error
            && (expected_error.is_empty() || self.executor != "http" || self.kill_signal.is_some())
        {
            let reason: String = format!(
                "tests[{index}] can set a non-empty 'expected_error' only when executor is \
                 'http', without 'kill_signal' (executor={})",
                self.executor
            );
            return Err(::anyhow::anyhow!(reason));
        }

        if self.exact_output
            && (self.executor != "http"
                || self.expected_output.as_deref().unwrap_or("").is_empty()
                || self.kill_signal.is_some()
                || self.expected_error.is_some())
        {
            let reason: String = format!(
                "tests[{index}] can set 'exact_output' only when executor is 'http', with a \
                 non-empty 'expected_output', and neither 'kill_signal' nor 'expected_error' \
                 (executor={})",
                self.executor
            );
            return Err(::anyhow::anyhow!(reason));
        }

        // The session executor runs a fixed scenario, which sets the arguments, environment, and
        // input of each program, and checks its outcome.
        if self.executor == "session"
            && (self.program_args.is_some()
                || self.program_args_padding_len.is_some()
                || self.program_env.is_some()
                || self.input.is_some()
                || self.expected_output.is_some()
                || self.expect_empty_output
                || self.expected_exit_code.is_some())
        {
            let reason: String = format!(
                "tests[{index}] cannot set the arguments, environment, input, or expected output \
                 or exit code of its program when executor is 'session' (its scenario sets them)"
            );
            return Err(::anyhow::anyhow!(reason));
        }

        // The session executor takes its ramfs image, and nothing else, from the daemon arguments.
        if self.executor == "session"
            && session_ramfs(
                &::shell_words::split(self.extra_nanvixd_args.as_deref().unwrap_or_default())
                    .unwrap_or_default(),
            )
            .is_none()
        {
            let reason: String = format!(
                "tests[{index}] must set 'extra_nanvixd_args' to '-ramfs <image>', and nothing \
                 else, when executor is 'session' (extra_nanvixd_args={:?})",
                self.extra_nanvixd_args
            );
            return Err(::anyhow::anyhow!(reason));
        }

        if self.snapshot && self.executor != "http" {
            let reason: String = format!(
                "tests[{index}] cannot set 'snapshot' when executor is '{}' (only the 'http' \
                 executor supports it)",
                self.executor
            );
            return Err(::anyhow::anyhow!(reason));
        }

        if self.expect_empty_output
            && self
                .expected_output
                .as_ref()
                .map(|output| !output.is_empty())
                .unwrap_or(false)
        {
            let reason: String = format!(
                "tests[{index}] cannot set 'expect_empty_output=true' while also providing a \
                 non-empty expected_output"
            );
            return Err(::anyhow::anyhow!(reason));
        }

        if self.program_args.is_some() && self.program_args_padding_len.is_some() {
            let reason: String = format!(
                "tests[{index}] cannot set both 'program_args' and 'program_args_padding_len'"
            );
            return Err(::anyhow::anyhow!(reason));
        }

        if let Some(hosts) = &self.hosts {
            if hosts.is_empty() {
                return Err(::anyhow::anyhow!(
                    "tests[{index}] must specify a non-empty 'hosts' list"
                ));
            }
            if let Some(unknown_host) = hosts
                .iter()
                .find(|host| !Self::KNOWN_HOSTS.contains(&host.as_str()))
            {
                return Err(::anyhow::anyhow!(
                    "tests[{index}] has an unknown host '{unknown_host}' in 'hosts' (known hosts: \
                     {})",
                    Self::KNOWN_HOSTS.join(", ")
                ));
            }
        }

        // `build_modes` must list at least one mode: an empty list would match no build mode and
        // silently disable the test in every run.
        if self.build_modes.is_empty() {
            let reason: String =
                format!("tests[{index}] must specify a non-empty 'build_modes' list");
            return Err(::anyhow::anyhow!(reason));
        }

        // Reject unknown build-mode filters early: a typo (e.g. "Release") would otherwise match no
        // build mode and silently exclude the test from every run.
        if let Some(unknown_mode) = self
            .build_modes
            .iter()
            .find(|mode| !Self::KNOWN_BUILD_MODES.contains(&mode.as_str()))
        {
            let reason: String = format!(
                "tests[{index}] has an unknown build mode '{unknown_mode}' in 'build_modes' \
                 (known modes: {})",
                Self::KNOWN_BUILD_MODES.join(", ")
            );
            return Err(::anyhow::anyhow!(reason));
        }

        Ok(())
    }

    ///
    /// # Description
    ///
    /// Applies runner-provided placeholders to optional program paths.
    ///
    /// # Parameters
    ///
    /// - `runner`: Runner configuration that exposes placeholder values.
    ///
    pub fn apply_runner_placeholders(&mut self, runner: &RunnerConfig) {
        if let Some(program_path) = self.program.as_mut()
            && program_path.contains(SYSROOT_PATH_PLACEHOLDER)
        {
            let substituted: String =
                program_path.replace(SYSROOT_PATH_PLACEHOLDER, runner.sysroot_path.as_str());
            *program_path = substituted;
        }
    }

    ///
    /// # Description
    ///
    /// Resolves optional relative paths present in the test case definition.
    ///
    /// # Parameters
    ///
    /// - `base_dir`: Directory used to resolve relative paths.
    /// - `index`: Index of this test entry (used for error reporting).
    ///
    /// # Return Value
    ///
    /// Returns `Ok(())` when optional paths resolve successfully; returns an error if the resolved
    /// path cannot be represented as UTF-8.
    ///
    pub fn resolve_paths(&mut self, base_dir: &Path, index: usize) -> Result<()> {
        if let Some(program_path) = self.program.clone() {
            let field_name: String = format!("tests[{index}].program");
            let invocation_dir: PathBuf = current_working_directory()?;
            let resolved_path: String = resolve_with_invocation_dirs(
                base_dir,
                invocation_dir.as_path(),
                program_path.as_str(),
                field_name.as_str(),
            )?;
            self.program = Some(resolved_path);
        }

        Ok(())
    }

    ///
    /// # Description
    ///
    /// Checks whether this test case should run on the specified machine type.
    ///
    /// # Parameters
    ///
    /// - `machine`: Machine type to check against.
    ///
    /// # Return Value
    ///
    /// Returns `true` when the test should run on the given machine; returns `false` when the
    /// test is restricted to other machines.
    ///
    pub fn should_run_on(&self, machine: &str) -> bool {
        match &self.runs_on {
            // No filter specified in test config - run on all machines.
            None => true,
            // Filter specified - check if machine is in the list.
            Some(allowed_machines) => allowed_machines.iter().any(|m| m == machine),
        }
    }

    ///
    /// # Description
    ///
    /// Checks whether this test supports the specified host operating system.
    ///
    /// # Parameters
    ///
    /// - `host`: Host operating system, as reported by `std::env::consts::OS`.
    ///
    /// # Return Value
    ///
    /// Returns `true` when `hosts` is absent or contains the given host.
    ///
    pub fn should_run_on_host(&self, host: &str) -> bool {
        match &self.hosts {
            None => true,
            Some(hosts) => hosts.iter().any(|allowed| allowed == host),
        }
    }

    ///
    /// # Description
    ///
    /// Checks whether this test case should run on the specified guest target architecture.
    ///
    /// # Parameters
    ///
    /// - `target`: Target architecture to check against (e.g. `x86` or `x86_64`).
    ///
    /// # Return Value
    ///
    /// Returns `true` when the test has no `targets` filter or lists the given target; returns
    /// `false` when the test is restricted to other targets.
    ///
    pub fn should_run_on_target(&self, target: &str) -> bool {
        match &self.targets {
            // No filter specified in test config - run on all targets.
            None => true,
            // Filter specified - check if the target is in the list.
            Some(allowed_targets) => allowed_targets.iter().any(|t| t == target),
        }
    }

    ///
    /// # Description
    ///
    /// Checks whether this test case should run in the specified build mode.
    ///
    /// # Parameters
    ///
    /// - `build_mode`: Build mode to check against (`debug` or `release`).
    ///
    /// # Return Value
    ///
    /// Returns `true` when the test lists the given build mode in its `build_modes` filter; returns
    /// `false` otherwise.
    ///
    pub fn should_run_in_build_mode(&self, build_mode: &str) -> bool {
        self.build_modes.iter().any(|m| m == build_mode)
    }

    ///
    /// # Description
    ///
    /// Returns the maximum time that this test case may take, all its iterations included, before
    /// the runner stops it and fails it.
    ///
    /// # Parameters
    ///
    /// - `build_mode`: Build mode of the run (`debug` or `release`; any other one gets the default
    ///   of debug builds).
    ///
    /// # Return Value
    ///
    /// Returns the time limit of the test case when it sets one, or the default time limit of the
    /// host and build mode otherwise.
    ///
    pub fn time_limit(&self, build_mode: &str) -> Duration {
        let default_ms: u64 = if build_mode == "release" {
            DEFAULT_TEST_TIME_LIMIT_RELEASE_MS
        } else {
            DEFAULT_TEST_TIME_LIMIT_DEBUG_MS
        };
        Duration::from_millis(self.time_limit_ms.unwrap_or(default_ms))
    }

    ///
    /// # Description
    ///
    /// Compares the test case name against a glob filter to determine if it matches.
    ///
    /// # Return Value
    ///
    /// Returns `true` if the test case name matches the filter; otherwise returns `false`.
    ///
    pub fn matches_filter(&self, filter: Option<&GlobSet>) -> bool {
        match filter {
            None => true,
            Some(globset) => globset.is_match(self.name.as_str()),
        }
    }
}

//==================================================================================================
// Helper Functions
//==================================================================================================

/// Returns the image of `extra_nanvixd_args`, the arguments of a test of the `session` executor, if
/// they are `-ramfs <image>`, with a non-empty image, and nothing else, the only ones that the
/// executor takes.
pub(crate) fn session_ramfs(extra_nanvixd_args: &[String]) -> Option<&str> {
    match extra_nanvixd_args {
        [option, ramfs] if option == "-ramfs" && !ramfs.is_empty() => Some(ramfs.as_str()),
        _ => None,
    }
}

/// Returns the host-native daemon path when the runner omits `nanvixd_binary_path`.
fn default_nanvixd_binary_path() -> String {
    DEFAULT_NANVIXD_BINARY_PATH.to_string()
}

///
/// # Description
///
/// Returns the default number of shutdown attempts used when the value is omitted in the
/// configuration file.
///
/// # Return Value
///
/// Returns the maximum number of shutdown attempts applied to Nanvix Daemon teardown.
///
fn default_nanvixd_shutdown_attempts_max() -> usize {
    DEFAULT_NANVIXD_SHUTDOWN_ATTEMPTS_MAX
}

///
/// # Description
///
/// Returns the default delay between shutdown attempts when the field is not specified.
///
/// # Return Value
///
/// Returns the milliseconds to wait between Nanvix Daemon shutdown polling attempts.
///
fn default_nanvixd_shutdown_retry_interval_ms() -> u64 {
    DEFAULT_NANVIXD_SHUTDOWN_RETRY_INTERVAL_MS
}

///
/// # Description
///
/// Returns the default number of readiness probes for the Nanvix Daemon HTTP endpoint.
///
/// # Return Value
///
/// Returns the maximum number of Nanvix Daemon readiness probes.
///
fn default_nanvixd_ready_attempts_max() -> usize {
    DEFAULT_NANVIXD_READY_ATTEMPTS_MAX
}

///
/// # Description
///
/// Returns the default interval between Nanvix Daemon readiness probes.
///
/// # Return Value
///
/// Returns the milliseconds to wait between readiness attempts.
///
fn default_nanvixd_ready_retry_interval_ms() -> u64 {
    DEFAULT_NANVIXD_READY_RETRY_INTERVAL_MS
}

///
/// # Description
///
/// Returns the default temporary directory path applied when the configuration omits the field.
///
/// # Return Value
///
/// Returns the temporary directory path scanned for Nanvix test artifacts.
///
fn default_tmp_directory() -> String {
    DEFAULT_TMP_DIRECTORY.to_string()
}

///
/// # Description
///
/// Reports the default number of iterations each test case should run when unspecified.
///
/// # Return Value
///
/// Returns the number of repetitions applied to a test case.
///
fn default_test_iterations() -> usize {
    DEFAULT_TEST_ITERATIONS
}

///
/// # Description
///
/// Provides the default delay between User VM launches during cleanup.
///
/// # Return Value
///
/// Returns the milliseconds spent waiting before launching the next User VM.
///
fn default_cleanup_uservm_sleep_duration_ms() -> u64 {
    DEFAULT_CLEANUP_USERVM_SLEEP_DURATION_MS
}

///
/// # Description
///
/// Provides the default timeout applied when collecting interactive stdout/stderr streams.
///
/// # Return Value
///
/// Returns the milliseconds spent waiting for interactive stream collection.
///
fn default_stream_collection_timeout_ms() -> u64 {
    DEFAULT_STREAM_COLLECTION_TIMEOUT_MS
}

///
/// # Description
///
/// Provides the default maximum number of gateway connection attempts.
///
/// # Return Value
///
/// Returns the retry budget applied while connecting to uservm gateways.
///
fn default_gateway_connect_max_attempts() -> usize {
    DEFAULT_GATEWAY_CONNECT_MAX_ATTEMPTS
}

///
/// # Description
///
/// Provides the default initial gateway connection backoff.
///
/// # Return Value
///
/// Returns the milliseconds spent waiting before the first retry.
///
fn default_gateway_connect_initial_backoff_ms() -> u64 {
    DEFAULT_GATEWAY_CONNECT_INITIAL_BACKOFF_MS
}

///
/// # Description
///
/// Provides the default maximum gateway connection backoff.
///
/// # Return Value
///
/// Returns the upper bound on the milliseconds spent between retries.
///
fn default_gateway_connect_max_backoff_ms() -> u64 {
    DEFAULT_GATEWAY_CONNECT_MAX_BACKOFF_MS
}

///
/// # Description
///
/// Provides the default timeout applied to gateway connection attempts.
///
/// # Return Value
///
/// Returns the milliseconds spent trying to connect to the gateway before failing.
///
fn default_gateway_connect_timeout_ms() -> u64 {
    DEFAULT_GATEWAY_CONNECT_TIMEOUT_MS
}

///
/// # Description
///
/// Retrieves the working directory used when `nanvix-test` was invoked.
///
/// # Return Value
///
/// Returns the invocation directory when it can be queried successfully.
///
/// # Errors
///
/// Returns an error when the filesystem query for the current directory fails.
///
fn current_working_directory() -> Result<PathBuf> {
    match ::std::env::current_dir() {
        Ok(directory) => Ok(directory),
        Err(error) => {
            let reason: String =
                format!("failed to read current working directory (error={error})");
            Err(::anyhow::anyhow!(reason))
        },
    }
}

///
/// # Description
///
/// Resolves a configuration-provided path by first interpreting it relative to the invocation
/// directory and then falling back to the configuration directory when there is no matching entry.
///
/// # Parameters
///
/// - `config_dir`: Directory where the configuration file resides.
/// - `invocation_dir`: Directory where `nanvix-test` was launched.
/// - `provided`: Path string supplied in the configuration file.
/// - `field_name`: Fully qualified configuration key used for error reporting.
///
/// # Return Value
///
/// Returns the normalized path string.
///
fn resolve_with_invocation_dirs(
    config_dir: &Path,
    invocation_dir: &Path,
    provided: &str,
    field_name: &str,
) -> Result<String> {
    let provided_path: &Path = Path::new(provided);

    if provided_path.is_absolute() {
        return path_to_utf8_string(provided_path, field_name);
    }

    let invocation_candidate: PathBuf = invocation_dir.join(provided_path);
    if invocation_candidate.exists() {
        return path_to_utf8_string(invocation_candidate.as_path(), field_name);
    }

    let config_candidate: PathBuf = config_dir.join(provided_path);
    if config_candidate.exists() {
        return path_to_utf8_string(config_candidate.as_path(), field_name);
    }

    path_to_utf8_string(invocation_candidate.as_path(), field_name)
}

///
/// # Description
///
/// Converts a resolved filesystem path into a UTF-8 string or reports an error when conversion is
/// not possible.
///
/// # Parameters
///
/// - `resolved_path`: Path inspected for UTF-8 compatibility.
/// - `field_name`: Fully qualified configuration key used for error reporting.
///
/// # Return Value
///
/// Returns the path as a UTF-8 string when the conversion succeeds; returns an error when the
/// path contains non-UTF-8 data.
///
fn path_to_utf8_string(resolved_path: &Path, field_name: &str) -> Result<String> {
    match resolved_path.to_str() {
        Some(value) => Ok(value.to_string()),
        None => {
            let reason: String =
                format!("{field_name} resolves to a non-UTF-8 path (path={resolved_path:?})");
            Err(::anyhow::anyhow!(reason))
        },
    }
}

///
/// # Description
///
/// Describes the TOML data type of the provided value for diagnostics.
///
/// # Parameters
///
/// - `value`: TOML value inspected for its variant name.
///
/// # Return Value
///
/// Returns a static string that mirrors the TOML variant name.
///
fn describe_toml_type(value: &Value) -> &'static str {
    match value {
        Value::String(_) => "string",
        Value::Integer(_) => "integer",
        Value::Float(_) => "float",
        Value::Boolean(_) => "boolean",
        Value::Datetime(_) => "datetime",
        Value::Array(_) => "array",
        Value::Table(_) => "table",
    }
}

///
/// # Description
///
/// Retrieves a required nested table from the provided TOML table.
///
/// # Parameters
///
/// - `table`: Parent table searched for the nested table.
/// - `key`: Key used to locate the nested table.
/// - `field_name`: Fully qualified field name used in error messages.
///
/// # Return Value
///
/// Returns a reference to the nested table when present.
///
/// # Errors
///
/// Returns an error when the key is missing or the associated value is not a table.
///
fn get_required_table<'a>(table: &'a Table, key: &str, field_name: &str) -> Result<&'a Table> {
    match table.get(key) {
        Some(Value::Table(value)) => Ok(value),
        Some(other) => {
            let reason: String =
                format!("{field_name} must be a table (found={})", describe_toml_type(other));
            Err(::anyhow::anyhow!(reason))
        },
        None => {
            let reason: String = format!("missing required table '{field_name}'");
            Err(::anyhow::anyhow!(reason))
        },
    }
}

///
/// # Description
///
/// Retrieves a required array from the provided TOML table.
///
/// # Parameters
///
/// - `table`: Parent table searched for the array.
/// - `key`: Key used to locate the array within the table.
/// - `field_name`: Fully qualified field name used in error messages.
///
/// # Return Value
///
/// Returns a reference to the TOML array when present.
///
/// # Errors
///
/// Returns an error when the key is missing or the value is not an array.
///
fn get_required_array<'a>(table: &'a Table, key: &str, field_name: &str) -> Result<&'a Vec<Value>> {
    match table.get(key) {
        Some(Value::Array(value)) => Ok(value),
        Some(other) => {
            let reason: String =
                format!("{field_name} must be an array (found={})", describe_toml_type(other));
            Err(::anyhow::anyhow!(reason))
        },
        None => {
            let reason: String = format!("missing required array '{field_name}'");
            Err(::anyhow::anyhow!(reason))
        },
    }
}

///
/// # Description
///
/// Reads a required string field from the TOML table.
///
/// # Parameters
///
/// - `table`: Table that stores the target field.
/// - `key`: Key used to retrieve the string.
/// - `field_name`: Fully qualified field name used in error messages.
///
/// # Return Value
///
/// Returns the string value when the field exists and is a string.
///
/// # Errors
///
/// Returns an error when the field is missing or not a string.
///
fn read_required_string(table: &Table, key: &str, field_name: &str) -> Result<String> {
    match table.get(key) {
        Some(Value::String(value)) => Ok(value.clone()),
        Some(other) => {
            let reason: String =
                format!("{field_name} must be a string (found={})", describe_toml_type(other));
            Err(::anyhow::anyhow!(reason))
        },
        None => {
            let reason: String = format!("missing required field '{field_name}'");
            Err(::anyhow::anyhow!(reason))
        },
    }
}

///
/// # Description
///
/// Reads a required string field and ensures it is not empty or whitespace-only.
///
/// # Parameters
///
/// - `table`: Table that stores the target field.
/// - `key`: Key used to retrieve the string.
/// - `field_name`: Fully qualified field name used in error messages.
///
/// # Return Value
///
/// Returns the non-empty string when the field exists and contains characters beyond whitespace.
///
/// # Errors
///
/// Returns an error when the field is missing, not a string, or empty.
///
fn read_required_non_empty_string(table: &Table, key: &str, field_name: &str) -> Result<String> {
    let value: String = read_required_string(table, key, field_name)?;
    if value.trim().is_empty() {
        let reason: String = format!("{field_name} must not be empty");
        return Err(::anyhow::anyhow!(reason));
    }
    Ok(value)
}

///
/// # Description
///
/// Reads a string field that supports a caller-provided default when absent.
///
/// # Parameters
///
/// - `table`: Table that stores the target field.
/// - `key`: Key used to retrieve the string.
/// - `field_name`: Fully qualified field name used in error messages.
/// - `default_provider`: Closure that supplies the fallback value when the key is missing.
///
/// # Return Value
///
/// Returns the parsed string or the fallback value when the field is absent.
///
/// # Errors
///
/// Returns an error when the field exists but is not a string.
///
fn read_string_with_default<F>(
    table: &Table,
    key: &str,
    field_name: &str,
    default_provider: F,
) -> Result<String>
where
    F: FnOnce() -> String,
{
    match table.get(key) {
        Some(Value::String(value)) => Ok(value.clone()),
        Some(other) => {
            let reason: String =
                format!("{field_name} must be a string (found={})", describe_toml_type(other));
            Err(::anyhow::anyhow!(reason))
        },
        None => Ok(default_provider()),
    }
}

///
/// # Description
///
/// Reads the name field for a test case. Autogenerates a default name based
/// on the executor and program path when the field is absent. If the program
/// field is also absent, falls back to using just the executor name.
///
/// # Parameters
///
/// - `table`: Table that stores the target field.
/// - `key`: Key used to retrieve the string.
/// - `name_field`: Fully qualified field name (e.g., `tests[N].name`).
///
/// # Return Value
///
/// Returns the parsed string or the autogenerated default value when the field is absent.
///
/// # Errors
///
/// Returns an error when the field exists but is not a string, when the executor
/// field is missing, or when `program` is present but cannot be used to derive a name.
///
fn read_optional_name_field(table: &Table, key: &str, name_field: &str) -> Result<String> {
    match read_optional_string(table, key, name_field)? {
        Some(name) => Ok(name),
        None => {
            // name_field is test[N].name, split on the '.' and take the first part as the entry prefix for error messages
            let entry_prefix = name_field.split('.').next().unwrap_or(name_field);
            let executor: &str =
                table
                    .get("executor")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| {
                        ::anyhow::anyhow!(
                            "cannot derive default name: missing 'executor' in {}",
                            entry_prefix
                        )
                    })?;
            // Only fall back to the executor when 'program' is absent. If 'program'
            // is present but invalid (wrong type or unusable path), return an error
            // so misconfigurations are caught early.
            if let Some(program_value) = table.get("program") {
                let program_str = program_value.as_str().ok_or_else(|| {
                    ::anyhow::anyhow!("'program' in {} must be a string", entry_prefix)
                })?;
                let program = ::std::path::Path::new(program_str)
                    .file_name()
                    .and_then(|name| name.to_str())
                    .ok_or_else(|| {
                        ::anyhow::anyhow!(
                            "cannot derive default name: invalid 'program' in {}",
                            entry_prefix
                        )
                    })?;
                Ok(format!("{executor}/{program}"))
            } else {
                Ok(executor.to_string())
            }
        },
    }
}

///
/// # Description
///
/// Reads an optional string field from the TOML table.
///
/// # Parameters
///
/// - `table`: Table that stores the target field.
/// - `key`: Key used to retrieve the string.
/// - `field_name`: Fully qualified field name used in error messages.
///
/// # Return Value
///
/// Returns `Some(String)` when the field exists and is a string; otherwise returns `None` when
/// the field is absent.
///
/// # Errors
///
/// Returns an error when the field exists but is not a string.
///
fn read_optional_string(table: &Table, key: &str, field_name: &str) -> Result<Option<String>> {
    match table.get(key) {
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(other) => {
            let reason: String =
                format!("{field_name} must be a string (found={})", describe_toml_type(other));
            Err(::anyhow::anyhow!(reason))
        },
        None => Ok(None),
    }
}

///
/// # Description
///
/// Reads an optional 32-bit signed integer from a TOML table.
///
/// # Parameters
///
/// - `table`: Table that stores the target field.
/// - `key`: Key used to retrieve the integer.
/// - `field_name`: Fully qualified field name used in error messages.
///
/// # Return Value
///
/// Returns `Some(i32)` when the field exists and is a valid integer; otherwise returns `None`.
///
/// # Errors
///
/// Returns an error when the field exists but is not an integer or overflows `i32`.
///
fn read_optional_i32(table: &Table, key: &str, field_name: &str) -> Result<Option<i32>> {
    match table.get(key) {
        Some(Value::Integer(value)) => {
            let converted: i32 = match i32::try_from(*value) {
                Ok(v) => v,
                Err(error) => {
                    let reason: String =
                        format!("{field_name} value overflows i32 (value={value}, error={error})");
                    return Err(::anyhow::anyhow!(reason));
                },
            };
            Ok(Some(converted))
        },
        Some(other) => {
            let reason: String =
                format!("{field_name} must be an integer (found={})", describe_toml_type(other));
            Err(::anyhow::anyhow!(reason))
        },
        None => Ok(None),
    }
}

///
/// # Description
///
/// Reads an optional non-negative integer from a TOML table and returns it as `usize`.
///
/// # Parameters
///
/// - `table`: Table that stores the target field.
/// - `key`: Key used to retrieve the integer.
/// - `field_name`: Fully qualified field name used in error messages.
///
/// # Return Value
///
/// Returns `Some(usize)` when the field exists and is a valid non-negative integer; otherwise
/// returns `None`.
///
/// # Errors
///
/// Returns an error when the field exists but is not an integer, is negative, or overflows `usize`.
///
fn read_optional_usize(table: &Table, key: &str, field_name: &str) -> Result<Option<usize>> {
    match table.get(key) {
        Some(value) => {
            let raw: u64 = parse_non_negative_integer(value, field_name)?;
            match usize::try_from(raw) {
                Ok(v) => Ok(Some(v)),
                Err(_) => {
                    let reason: String = format!("{field_name} exceeds usize range (value={raw})");
                    Err(::anyhow::anyhow!(reason))
                },
            }
        },
        None => Ok(None),
    }
}

///
/// # Description
///
/// Reads an optional array of strings from the TOML table.
///
/// # Parameters
///
/// - `table`: Table that stores the target field.
/// - `key`: Key used to retrieve the array.
/// - `field_name`: Fully qualified field name used in error messages.
///
/// # Return Value
///
/// Returns `Some(Vec<String>)` when the field exists and is a valid array of strings; otherwise
/// returns `None` when the field is absent.
///
/// # Errors
///
/// Returns an error when the field exists but is not an array or contains non-string elements.
///
fn read_optional_string_array(
    table: &Table,
    key: &str,
    field_name: &str,
) -> Result<Option<Vec<String>>> {
    match table.get(key) {
        Some(Value::Array(values)) => {
            let mut result: Vec<String> = Vec::with_capacity(values.len());
            for (index, value) in values.iter().enumerate() {
                match value {
                    Value::String(s) => result.push(s.clone()),
                    other => {
                        let reason: String = format!(
                            "{field_name}[{index}] must be a string (found={})",
                            describe_toml_type(other)
                        );
                        return Err(::anyhow::anyhow!(reason));
                    },
                }
            }
            Ok(Some(result))
        },
        Some(other) => {
            let reason: String =
                format!("{field_name} must be an array (found={})", describe_toml_type(other));
            Err(::anyhow::anyhow!(reason))
        },
        None => Ok(None),
    }
}

///
/// # Description
///
/// Reads a boolean field from the TOML table, applying a default when the field is absent.
///
/// # Parameters
///
/// - `table`: Table that stores the target field.
/// - `key`: Key used to retrieve the boolean.
/// - `field_name`: Fully qualified field name used in error messages.
/// - `default_value`: Value returned when the key is missing.
///
/// # Return Value
///
/// Returns the parsed boolean or the provided default when the field is absent.
///
/// # Errors
///
/// Returns an error when the field exists but is not a boolean.
///
fn read_bool_with_default(
    table: &Table,
    key: &str,
    field_name: &str,
    default_value: bool,
) -> Result<bool> {
    match table.get(key) {
        Some(Value::Boolean(value)) => Ok(*value),
        Some(other) => {
            let reason: String =
                format!("{field_name} must be a boolean (found={})", describe_toml_type(other));
            Err(::anyhow::anyhow!(reason))
        },
        None => Ok(default_value),
    }
}

///
/// # Description
///
/// Reads an unsigned 64-bit integer field from the TOML table, applying a default when absent.
///
/// # Parameters
///
/// - `table`: Table that stores the target field.
/// - `key`: Key used to retrieve the integer.
/// - `field_name`: Fully qualified field name used in error messages.
/// - `default_value`: Value returned when the key is missing.
///
/// # Return Value
///
/// Returns the parsed `u64` or the default value when the field is absent.
///
/// # Errors
///
/// Returns an error when the field exists but cannot be parsed as a non-negative integer.
///
fn read_u64_with_default(
    table: &Table,
    key: &str,
    field_name: &str,
    default_value: u64,
) -> Result<u64> {
    match table.get(key) {
        Some(value) => {
            let parsed: u64 = parse_non_negative_integer(value, field_name)?;
            Ok(parsed)
        },
        None => Ok(default_value),
    }
}

///
/// # Description
///
/// Reads an unsigned `usize` field from the TOML table, applying a default when absent.
///
/// # Parameters
///
/// - `table`: Table that stores the target field.
/// - `key`: Key used to retrieve the integer.
/// - `field_name`: Fully qualified field name used in error messages.
/// - `default_value`: Value returned when the key is missing.
///
/// # Return Value
///
/// Returns the parsed `usize` or the default value when the field is absent.
///
/// # Errors
///
/// Returns an error when the field exists but cannot be converted to `usize`.
///
fn read_usize_with_default(
    table: &Table,
    key: &str,
    field_name: &str,
    default_value: usize,
) -> Result<usize> {
    let raw_value: u64 = read_u64_with_default(table, key, field_name, default_value as u64)?;
    match usize::try_from(raw_value) {
        Ok(value) => Ok(value),
        Err(_) => {
            let reason: String = format!("{field_name} exceeds usize range (value={raw_value})");
            Err(::anyhow::anyhow!(reason))
        },
    }
}

///
/// # Description
///
/// Reads a required `u16` field from the TOML table.
///
/// # Parameters
///
/// - `table`: Table that stores the target field.
/// - `key`: Key used to retrieve the integer.
/// - `field_name`: Fully qualified field name used in error messages.
///
/// # Return Value
///
/// Returns the parsed `u16` value when the field exists and can be converted.
///
/// # Errors
///
/// Returns an error when the field is missing, negative, or outside the `u16` range.
///
fn read_u16_required(table: &Table, key: &str, field_name: &str) -> Result<u16> {
    match table.get(key) {
        Some(value) => {
            let parsed_value: u64 = parse_non_negative_integer(value, field_name)?;
            match u16::try_from(parsed_value) {
                Ok(port) => Ok(port),
                Err(_) => {
                    let reason: String =
                        format!("{field_name} exceeds u16 range (value={parsed_value})");
                    Err(::anyhow::anyhow!(reason))
                },
            }
        },
        None => {
            let reason: String = format!("missing required field '{field_name}'");
            Err(::anyhow::anyhow!(reason))
        },
    }
}

///
/// # Description
///
/// Parses a TOML integer value into a non-negative `u64`.
///
/// # Parameters
///
/// - `value`: TOML value inspected for its integer content.
/// - `field_name`: Fully qualified field name used in error messages.
///
/// # Return Value
///
/// Returns the parsed `u64` when the value is a non-negative integer.
///
/// # Errors
///
/// Returns an error when the value is not an integer, is negative, or cannot be represented as
/// `u64`.
///
fn parse_non_negative_integer(value: &Value, field_name: &str) -> Result<u64> {
    match value {
        Value::Integer(raw) => {
            if *raw < 0 {
                let reason: String = format!("{field_name} must be non-negative (value={raw})");
                Err(::anyhow::anyhow!(reason))
            } else {
                match u64::try_from(*raw) {
                    Ok(value) => Ok(value),
                    Err(_) => {
                        let reason: String =
                            format!("{field_name} exceeds u64 range (value={raw})");
                        Err(::anyhow::anyhow!(reason))
                    },
                }
            }
        },
        other => {
            let reason: String =
                format!("{field_name} must be an integer (found={})", describe_toml_type(other));
            Err(::anyhow::anyhow!(reason))
        },
    }
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(test)]
mod tests;
