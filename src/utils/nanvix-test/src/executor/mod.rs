// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Modules
//==================================================================================================

mod common;
pub mod empty;
pub mod http;
pub mod session;
pub mod signal;
pub mod snapshot_restore;
pub mod snapshot_save_exit;
pub mod terminal;
pub(crate) use self::common::{
    collect_stream,
    drain_stream,
};

//==================================================================================================
// Imports
//==================================================================================================

use ::anyhow::Result;

//==================================================================================================
// Structures
//==================================================================================================

///
/// # Description
///
/// Describes workload metadata forwarded to Nanvix executors.
///
#[derive(Clone, Copy)]
pub struct WorkloadSpec<'a> {
    ///
    /// # Description
    ///
    /// Path to the workload binary executed by an executor.
    ///
    program_path: &'a str,
    ///
    /// # Description
    ///
    /// Optional argument string forwarded to the workload entry point.
    ///
    program_args: Option<&'a str>,
    ///
    /// # Description
    ///
    /// Optional environment variable string forwarded to the workload.
    /// Formatted as space-separated `KEY=VALUE` pairs.
    ///
    program_env: Option<&'a str>,
    ///
    /// # Description
    ///
    /// Optional payload injected into the workload stdin or HTTP stream.
    ///
    input: Option<&'a str>,
    ///
    /// # Description
    ///
    /// Optional substring that must appear in the collected stdout payload.
    ///
    expected_output: Option<&'a str>,
    ///
    /// # Description
    ///
    /// Indicates whether the workload is expected to produce an empty stdout payload.
    ///
    expect_empty_output: bool,
    ///
    /// # Description
    ///
    /// Optional expected exit code that the workload must produce.
    ///
    expected_exit_code: Option<i32>,
    ///
    /// # Description
    ///
    /// Optional text that the stderr payload must be, which the workload writes to a host endpoint
    /// of its own, as it does its stdout payload, which must then be the expected output.
    ///
    expected_error: Option<&'a str>,
    ///
    /// # Description
    ///
    /// Indicates whether the stdout payload, read until the workload exits, must be exactly the
    /// expected output, instead of holding it.
    ///
    exact_output: bool,
    ///
    /// # Description
    ///
    /// Indicates whether the workload is restored from the snapshot that a first run of it takes.
    ///
    snapshot: bool,
    ///
    /// # Description
    ///
    /// Whether the console of the workload is a terminal, rather than a pipe.
    ///
    terminal: bool,
}

impl<'a> WorkloadSpec<'a> {
    ///
    /// # Description
    ///
    /// Creates a new workload specification used by Nanvix executors.
    ///
    /// # Parameters
    ///
    /// - `program_path`: Path to the workload binary executed by an executor.
    /// - `program_args`: Optional argument string forwarded to the workload entry point.
    /// - `program_env`: Optional environment variable string forwarded to the workload.
    /// - `input`: Optional payload injected into the workload stdin or HTTP stream.
    /// - `expected_output`: Optional substring that must appear in the collected stdout payload.
    /// - `expect_empty_output`: Indicates whether the workload should produce an empty stdout
    ///   payload.
    /// - `expected_exit_code`: Optional exit code that the workload must produce.
    ///
    /// # Return Value
    ///
    /// Returns a workload specification containing the provided metadata.
    pub const fn new(
        program_path: &'a str,
        program_args: Option<&'a str>,
        program_env: Option<&'a str>,
        input: Option<&'a str>,
        expected_output: Option<&'a str>,
        expect_empty_output: bool,
        expected_exit_code: Option<i32>,
    ) -> Self {
        Self {
            program_path,
            program_args,
            program_env,
            input,
            expected_output,
            expect_empty_output,
            expected_exit_code,
            expected_error: None,
            exact_output: false,
            snapshot: false,
            terminal: false,
        }
    }

    ///
    /// # Description
    ///
    /// Sets the text that the stderr payload must be, which the workload writes to a host endpoint
    /// of its own.
    ///
    /// # Parameters
    ///
    /// - `expected_error`: Text that the stderr payload must be, if any.
    ///
    /// # Return Value
    ///
    /// Returns the workload specification with the expected stderr payload.
    pub const fn with_expected_error(mut self, expected_error: Option<&'a str>) -> Self {
        self.expected_error = expected_error;
        self
    }

    ///
    /// # Description
    ///
    /// Retrieves the optional text that the stderr payload must be.
    ///
    /// # Return Value
    ///
    /// Returns the optional expected stderr payload, when provided.
    pub const fn expected_error(&self) -> Option<&'a str> {
        self.expected_error
    }

    ///
    /// # Description
    ///
    /// Sets whether the stdout payload, read until the workload exits, must be exactly the expected
    /// output.
    ///
    /// # Parameters
    ///
    /// - `exact_output`: Whether the stdout payload must be exactly the expected output.
    ///
    /// # Return Value
    ///
    /// Returns the workload specification with the given output check.
    pub const fn with_exact_output(mut self, exact_output: bool) -> Self {
        self.exact_output = exact_output;
        self
    }

    ///
    /// # Description
    ///
    /// Sets whether the console of the workload is a terminal, rather than a pipe.
    ///
    /// # Parameters
    ///
    /// - `terminal`: Whether the console of the workload is a terminal.
    ///
    /// # Return Value
    ///
    /// Returns the workload specification with the mode of its console.
    pub const fn with_terminal(mut self, terminal: bool) -> Self {
        self.terminal = terminal;
        self
    }

    ///
    /// # Description
    ///
    /// Indicates whether the stdout payload, read until the workload exits, must be exactly the
    /// expected output.
    ///
    /// # Return Value
    ///
    /// Returns `true` when the whole stdout payload must be the expected output.
    pub const fn exact_output(&self) -> bool {
        self.exact_output
    }

    ///
    /// # Description
    ///
    /// Sets whether the workload is restored from the snapshot that a first run of it takes.
    ///
    /// # Parameters
    ///
    /// - `snapshot`: Whether the workload is restored from a snapshot.
    ///
    /// # Return Value
    ///
    /// Returns the workload specification with the given start.
    pub const fn with_snapshot(mut self, snapshot: bool) -> Self {
        self.snapshot = snapshot;
        self
    }

    ///
    /// # Description
    ///
    /// Indicates whether the workload is restored from the snapshot that a first run of it takes.
    ///
    /// # Return Value
    ///
    /// Returns `true` when the workload is restored from a snapshot.
    pub const fn snapshot(&self) -> bool {
        self.snapshot
    }

    ///
    /// # Description
    ///
    /// Retrieves whether the console of the workload is a terminal.
    ///
    /// # Return Value
    ///
    /// Returns `true` if the console of the workload is a terminal.
    pub const fn terminal(&self) -> bool {
        self.terminal
    }

    ///
    /// # Description
    ///
    /// Retrieves the path to the workload binary executed by an executor.
    ///
    /// # Return Value
    ///
    /// Returns the workload binary path.
    pub const fn program_path(&self) -> &'a str {
        self.program_path
    }

    ///
    /// # Description
    ///
    /// Retrieves the optional argument string forwarded to the workload entry point.
    ///
    /// # Return Value
    ///
    /// Returns the optional argument string, when provided.
    pub const fn program_args(&self) -> Option<&'a str> {
        self.program_args
    }

    ///
    /// # Description
    ///
    /// Retrieves the optional environment variable string forwarded to the workload.
    ///
    /// # Return Value
    ///
    /// Returns the optional environment variable string, when provided.
    pub const fn program_env(&self) -> Option<&'a str> {
        self.program_env
    }

    ///
    /// # Description
    ///
    /// Retrieves the optional payload injected into the workload stdin or HTTP stream.
    ///
    /// # Return Value
    ///
    /// Returns the optional payload, when provided.
    pub const fn input(&self) -> Option<&'a str> {
        self.input
    }

    ///
    /// # Description
    ///
    /// Retrieves the optional substring that must appear in the collected stdout payload.
    ///
    /// # Return Value
    ///
    /// Returns the optional expected stdout substring, when provided.
    pub const fn expected_output(&self) -> Option<&'a str> {
        self.expected_output
    }

    ///
    /// # Description
    ///
    /// Indicates whether the workload should produce an empty stdout payload.
    ///
    /// # Return Value
    ///
    /// Returns `true` when empty stdout is required; otherwise returns `false`.
    pub const fn expect_empty_output(&self) -> bool {
        self.expect_empty_output
    }

    ///
    /// # Description
    ///
    /// Retrieves the expected exit code that the workload must produce.
    ///
    /// # Return Value
    ///
    /// Returns the expected exit code when specified; defaults to `0` (success) when not set.
    ///
    pub const fn expected_exit_code(&self) -> i32 {
        match self.expected_exit_code {
            Some(code) => code,
            None => 0,
        }
    }
}

//==================================================================================================
// Enumerations
//==================================================================================================

/// Executor variants supported by the Nanvix test runner.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExecutorName {
    /// Empty executor.
    Empty,
    /// HTTP executor.
    Http,
    /// Session executor.
    Session,
    /// Signal executor.
    Signal,
    /// Snapshot save / restore executor.
    SnapshotRestore,
    /// Snapshot save / host-exit executor.
    SnapshotSaveExit,
    /// Terminal executor.
    Terminal,
}

impl ExecutorName {
    ///
    /// # Description
    ///
    /// Parses a textual identifier into the corresponding executor.
    ///
    /// # Parameters
    ///
    /// - `identifier`: Executor label read from the configuration file.
    ///
    /// # Return Value
    ///
    /// Returns the matching executor variant when the identifier is supported; returns an error
    /// when the identifier is invalid.
    pub fn from_str(identifier: &str) -> Result<Self> {
        match identifier {
            "empty" => Ok(Self::Empty),
            "http" => Ok(Self::Http),
            "session" => Ok(Self::Session),
            "signal" => Ok(Self::Signal),
            "snapshot-restore" => Ok(Self::SnapshotRestore),
            "snapshot-save-exit" => Ok(Self::SnapshotSaveExit),
            "terminal" => Ok(Self::Terminal),
            _ => Err(::anyhow::anyhow!(format!("invalid executor name '{identifier}'"))),
        }
    }

    ///
    /// # Description
    ///
    /// Returns the canonical directory label associated with the executor variant.
    ///
    /// # Return Value
    ///
    /// Returns one of `empty`, `http`, `terminal`, or (under the `standalone` feature)
    /// `snapshot-restore` for use when organizing logs.
    ///
    pub const fn to_str(self) -> &'static str {
        match self {
            Self::Empty => "empty",
            Self::Http => "http",
            Self::Session => "session",
            Self::Signal => "signal",
            Self::SnapshotRestore => "snapshot-restore",
            Self::SnapshotSaveExit => "snapshot-save-exit",
            Self::Terminal => "terminal",
        }
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Builds a combined argument string using the documented `<args>;<env>` format.
///
/// When environment variables are present, they are appended after a `;` separator so that
/// the kernel's `split_cmdline()` can split them. When only one of args or env is present,
/// the appropriate prefix or suffix is used. Any literal `;` in either field is escaped to
/// `\;` so that `split_cmdline()` treats it as data rather than the separator.
///
/// Empty strings are normalised to absent (`None`) so that `Some("")` behaves identically
/// to `None`.
///
/// # Contract
///
/// Both `args` and `env` must be raw (unescaped) strings. The function performs all necessary
/// escaping for the `split_cmdline()` wire format. Do not pre-escape `;` in the input — a
/// literal `\;` in the input represents a raw backslash followed by a raw semicolon, and the
/// round-trip through `split_cmdline()` will preserve both characters.
///
/// # Parameters
///
/// - `args`: Optional command-line argument string.
/// - `env`: Optional environment variable string (space-separated `KEY=VALUE` pairs).
///
/// # Return Value
///
/// Returns the combined string ready to be passed as `program_args`.
///
pub fn combine_args_env(args: Option<&str>, env: Option<&str>) -> String {
    // Normalise empty strings to absent so that `Some("")` and `None` behave identically.
    let args: &str = args.unwrap_or("");
    let env: &str = env.unwrap_or("");

    // Always escape literal `;` in args and env so that split_cmdline()
    // never mistakes them for the args/env separator.
    //
    // A raw `\;` in the input becomes `\\;` after escaping. split_cmdline()
    // interprets `\\;` as: literal `\` (next char is `\`, not `;`) followed
    // by `\;` escape → `;`, yielding the original `\;`. This is correct
    // because the input is always raw (unescaped).
    let escaped_args: String = args.replace(';', "\\;");
    let escaped_env: String = env.replace(';', "\\;");

    if escaped_env.is_empty() {
        escaped_args
    } else if escaped_args.is_empty() {
        format!(";{escaped_env}")
    } else {
        format!("{escaped_args};{escaped_env}")
    }
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(test)]
mod tests;
