// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Configuration
//==================================================================================================

//! CLI argument parsing for the containerd shimv2 binary protocol.
//!
//! Containerd invokes a shim binary with specific flags and subcommands as defined in the
//! [Runtime v2 specification](https://github.com/containerd/containerd/blob/main/core/runtime/v2/README.md#commands).
//!
//! ## Spec-defined flags (MUST be accepted)
//!
//! ### `start` subcommand
//! - `-namespace`      — the namespace for the container
//! - `-address`        — the address of containerd's main gRPC socket
//! - `-publish-binary` — the binary path to publish events back to containerd
//! - `-id`             — the id of the container
//!
//! The bundle for the container is set as the process's working directory (`cwd`).
//!
//! ### `delete` subcommand
//! - `-namespace`      — the namespace for the container
//! - `-address`        — the address of containerd's main socket
//! - `-publish-binary` — the binary path to publish events back to containerd
//! - `-id`             — the id of the container
//! - `-bundle`         — the path to the bundle to delete (on Windows/FreeBSD; matches `cwd` on other platforms)
//!
//! ### Command-like flags (SHOULD be implemented)
//! - `-v` / `-version` — print the shim version and exit
//! - `-info`           — read option protobuf from stdin, print RuntimeInfo to stdout, and exit
//!
//! ## Implementation-defined flags (not in the spec)
//! - `-debug`  — enable debug-level logging (used by containerd/rust-extensions and Kata)
//! - `-socket` — the ttrpc socket address for the child process to listen on (set by `start`,
//!   consumed by the `run` action internally)
//!
//! ## Environment variables (set by containerd)
//! - `TTRPC_ADDRESS` — address of containerd's ttrpc API socket
//! - `GRPC_ADDRESS`  — address of containerd's gRPC API socket (containerd 1.7+)
//!
//! ## References
//! - [containerd Runtime v2 README](https://github.com/containerd/containerd/blob/main/core/runtime/v2/README.md)
//! - [containerd/rust-extensions shim args](https://github.com/containerd/rust-extensions/blob/main/crates/shim/src/args.rs)

//==================================================================================================
// Types
//==================================================================================================

/// Flags passed from containerd to the shim binary.
///
/// See the [containerd Runtime v2 specification](https://github.com/containerd/containerd/blob/main/core/runtime/v2/README.md#commands)
/// for the authoritative definition.
#[derive(Debug, Default)]
pub struct ShimArgs {
    /// Enable debug-level logging.
    ///
    /// Implementation-defined flag (not in the containerd spec). Used by
    /// containerd/rust-extensions, Kata, and hcsshim.
    pub debug: bool,

    /// Namespace that owns the container.
    ///
    /// Spec-defined: MUST be accepted by `start` and `delete`.
    pub namespace: String,

    /// Identifier of the container/task.
    ///
    /// Spec-defined: MUST be accepted by `start` and `delete`.
    pub id: String,

    /// ttrpc socket address for the shim to listen on.
    ///
    /// Implementation-defined flag. Set by the `start` command and passed to
    /// the child process so it knows where to bind the ttrpc server.
    pub socket: String,

    /// Path to the OCI bundle directory.
    ///
    /// Spec-defined for `delete`: the path to the bundle to delete. On
    /// non-Windows/non-FreeBSD platforms this matches the process `cwd`.
    pub bundle: String,

    /// Address of containerd's main gRPC socket.
    ///
    /// Spec-defined: MUST be accepted by `start` and `delete`.
    pub address: String,

    /// Path to the binary used to publish events back to containerd.
    ///
    /// Spec-defined: MUST be accepted by `start` and `delete`.
    pub publish_binary: String,
}

/// The action the shim was invoked with.
///
/// containerd invokes the shim binary with a positional subcommand or a command-like flag:
/// - `start`  — launch a new shim process and return its ttrpc address
/// - `delete` — clean up after a container has exited
/// - `-info`  — describe the runtime
/// - (none)   — run the ttrpc server (internal; invoked by the `start` child process)
#[derive(Debug)]
pub enum Action {
    /// Launch a new shim process and return its ttrpc address to stdout.
    Start(ShimArgs),
    /// Clean up resources and write a DeleteResponse protobuf to stdout.
    Delete(ShimArgs),
    /// Run the ttrpc server (internal action, not invoked by containerd directly).
    Run(ShimArgs),
    /// Print version information and exit (`-v` / `-version`).
    Version,
    /// Read the runtime options from stdin, write a RuntimeInfo protobuf to stdout, and exit
    /// (`-info`).
    Info,
    /// Print usage information and exit (`-h` / `-help`).
    Help,
}

//==================================================================================================
// Implementations
//==================================================================================================

/// Parse command-line arguments into an action and flags.
///
/// Follows Go-flag conventions (single dash, space-separated values) to match
/// containerd's invocation style.
///
/// # Errors
///
/// Fails on an unknown flag, a flag without its value, an unknown action, or more than one action,
/// so that a malformed invocation does not start the ttrpc server.
pub fn parse_args(args: &[String]) -> anyhow::Result<Action> {
    let mut shim_args: ShimArgs = ShimArgs::default();
    let mut i: usize = 1; // skip argv[0]
    let mut positional: Vec<String> = Vec::new();
    let mut version: bool = false;
    let mut info: bool = false;
    let mut help: bool = false;

    while i < args.len() {
        match args[i].as_str() {
            "-debug" => shim_args.debug = true,
            "-namespace" => shim_args.namespace = flag_value(args, &mut i)?,
            "-id" => shim_args.id = flag_value(args, &mut i)?,
            "-socket" => shim_args.socket = flag_value(args, &mut i)?,
            "-bundle" => shim_args.bundle = flag_value(args, &mut i)?,
            "-address" => shim_args.address = flag_value(args, &mut i)?,
            "-publish-binary" => shim_args.publish_binary = flag_value(args, &mut i)?,
            "-v" | "-version" | "--version" => version = true,
            "-info" => info = true,
            "-h" | "-help" | "--help" => help = true,
            flag if flag.starts_with('-') => anyhow::bail!("unknown flag: {flag}"),
            other => positional.push(other.to_string()),
        }
        i += 1;
    }

    if help {
        return Ok(Action::Help);
    }
    if version {
        return Ok(Action::Version);
    }
    if info {
        return Ok(Action::Info);
    }

    match positional.as_slice() {
        [] => Ok(Action::Run(shim_args)),
        [action] if action == "start" => Ok(Action::Start(shim_args)),
        [action] if action == "delete" => Ok(Action::Delete(shim_args)),
        [action] => anyhow::bail!("unknown action: {action}"),
        [_, extra, ..] => anyhow::bail!("unexpected argument: {extra}"),
    }
}

/// Return the value of the flag at `args[*i]`, which is the argument that follows it, and move `i`
/// to that value.
fn flag_value(args: &[String], i: &mut usize) -> anyhow::Result<String> {
    let flag: &str = &args[*i];
    *i += 1;
    args.get(*i)
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("flag needs an argument: {flag}"))
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(test)]
mod tests;
