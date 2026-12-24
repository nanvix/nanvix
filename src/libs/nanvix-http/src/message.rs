// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Messages used in the HTTP API between end-clients and nanvixd.
//!
//! This module defines the message types and structures for communication between external
//! clients and the Nanvix Daemon. It includes messages for creating new sandboxes, waiting for
//! them to exit, killing existing ones, and their corresponding responses.

use ::serde::{
    Deserialize,
    Serialize,
};
use ::user_vm_api::UserVmIdentifier;

//==================================================================================================
// Constants
//==================================================================================================

///
/// # Description
///
/// HTTP header name for message type identification.
///
pub const HTTP_HEADER_MESSAGE_TYPE: &str = "X-NVX-Message-Type";

//==================================================================================================
// Structures
//==================================================================================================

///
/// # Description
///
/// Message to create a new User VM instance managed by nanvixd.
///
/// This message is sent by external clients to request the creation of a new sandboxed
/// execution environment.
///
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct New {
    /// Tenant identifier for resource isolation and multi-tenancy support.
    pub tenant_id: String,
    /// Application name for identification and organization.
    pub app_name: String,
    /// Path to the program binary to execute inside the User VM.
    pub program: String,
    /// Command-line arguments and environment variables to pass to the program.
    pub program_args: String,
    /// Host endpoint from which the program reads its standard input: a named pipe
    /// (`\\.\pipe\...`) on Windows, a FIFO on Unix, or a file, read from its start; or none if
    /// absent or empty. A request that names any endpoint gets no gateway endpoint, and the
    /// program then reads its standard input to its end at once if this one names none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdin: Option<String>,
    /// Host endpoint to which the program writes its standard output, as for `stdin`: a file is
    /// appended to, and created if missing. Without it, a request with endpoints discards output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdout: Option<String>,
    /// Host endpoint to which the program writes its standard error, as for `stdout`. It may name
    /// the endpoint of `stdout`, which then gets both streams, in the order of the writes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stderr: Option<String>,
    /// Whether the console of the program is a terminal, with line editing, echo, and
    /// terminal-generated signals, as containerd's `terminal`. Without one, the console behaves as
    /// a pipe: every byte of the standard input reaches the program as it is, without echo. The
    /// mode takes effect through vfsd: a program that runs without it, such as a bare ELF program,
    /// reads the console as it is either way. A VM restored from a snapshot keeps the mode that its
    /// console had in the snapshot, unless the snapshot predates the console subscription of vfsd,
    /// at its startup: the restoring request then sets it.
    #[serde(default, skip_serializing_if = "::std::ops::Not::not")]
    pub terminal: bool,
}

///
/// # Description
///
/// Response to a NEW message request.
///
/// This response contains the information needed for clients to interact with the newly
/// created User VM instance.
///
#[derive(Debug, Deserialize, Serialize)]
pub struct NewResponse {
    /// Unique identifier assigned to the User VM instance.
    pub user_vm_id: UserVmIdentifier,
    /// Gateway endpoint where the host-side consumer (typically the
    /// containerd shim) exchanges the guest's stdin/stdout, or an empty
    /// string if the NEW request named host endpoints for them instead.
    ///
    /// - Unix: Unix-domain socket path
    /// - Windows: named pipe path (e.g. `\\.\pipe\nanvix-standalone-gw-<pid>`)
    pub gateway_sockaddr: String,
}

///
/// # Description
///
/// Message to wait for a User VM instance to exit, without stopping it.
///
/// This message is sent by external clients to learn the exit status of an existing sandbox.
///
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Wait {
    /// Unique identifier of the User VM instance to wait for.
    pub user_vm_id: UserVmIdentifier,
}

///
/// # Description
///
/// Response to a WAIT message request.
///
/// This response is sent once the User VM instance exits.
///
#[derive(Debug, Deserialize, Serialize)]
pub struct WaitResponse {
    /// Exit status of the User VM instance (see [`KillResponse::exit_code`]).
    pub exit_code: i32,
}

///
/// # Description
///
/// Message to terminate a running User VM instance.
///
/// This message is sent by external clients to request termination of an existing sandbox.
/// nanvixd stops the User VM instance at once for `SIGKILL`, and delivers any other signal to the
/// initial process of its guest, which may handle it, without stopping the User VM instance.
///
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Kill {
    /// Unique identifier of the User VM instance to terminate.
    pub user_vm_id: UserVmIdentifier,
    /// Number of the signal, from 1 to 64: `SIGKILL` (9) if none is named.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal: Option<u32>,
}

///
/// # Description
///
/// Response to a KILL message request.
///
/// This response is sent once the User VM instance exits, or once its guest acknowledges the
/// signal of the request, which it then delivered.
///
#[derive(Debug, Deserialize, Serialize)]
pub struct KillResponse {
    /// Exit status of the User VM instance: 128 + the signal of the KILL request that stopped it,
    /// the exit status of the guest if it exited on its own, or -1 if the VM failed. It is absent
    /// if the guest acknowledged the signal of the request, which it delivered without exiting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
}

///
/// # Description
///
/// Structured error payload returned by Nanvix Daemon when a request cannot be fulfilled.
///
#[derive(Debug, Deserialize, Serialize)]
pub struct ErrorResponse {
    /// Short machine-readable code that identifies the failing subsystem.
    pub code: ErrorCode,
    /// Human-readable message that provides additional diagnostic context.
    pub message: String,
}

///
/// # Description
///
/// Enumerates the short machine-readable error codes exposed by the Nanvix Daemon HTTP API.
///
/// These codes allow clients to branch on stable identifiers while still relaying descriptive
/// messages for operators. They serialize as SCREAMING_SNAKE_CASE strings for compatibility with
/// existing tooling.
///
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorCode {
    /// The `X-NVX-Message-Type` header is missing or invalid.
    MissingMessageType,
    /// Hyper failed to read the HTTP request body.
    BodyReadFailed,
    /// The provided payload cannot be parsed as a NEW message.
    InvalidNewPayload,
    /// The daemon failed while processing a valid NEW request.
    NewRequestFailed,
    /// The provided payload cannot be parsed as a WAIT message.
    InvalidWaitPayload,
    /// The daemon failed while processing a valid WAIT request.
    WaitRequestFailed,
    /// The provided payload cannot be parsed as a KILL message.
    InvalidKillPayload,
    /// The daemon failed while processing a valid KILL request.
    KillRequestFailed,
}

impl ::std::fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        let code: &str = match self {
            Self::MissingMessageType => "MISSING_MESSAGE_TYPE",
            Self::BodyReadFailed => "BODY_READ_FAILED",
            Self::InvalidNewPayload => "INVALID_NEW_PAYLOAD",
            Self::NewRequestFailed => "NEW_REQUEST_FAILED",
            Self::InvalidWaitPayload => "INVALID_WAIT_PAYLOAD",
            Self::WaitRequestFailed => "WAIT_REQUEST_FAILED",
            Self::InvalidKillPayload => "INVALID_KILL_PAYLOAD",
            Self::KillRequestFailed => "KILL_REQUEST_FAILED",
        };
        f.write_str(code)
    }
}

///
/// # Description
///
/// Unified response type for all message types.
///
/// This enum wraps the specific response types to allow returning different response
/// structures based on the request message type.
///
#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum MessageResponse {
    /// Response to a NEW message.
    New(NewResponse),
    /// Response to a WAIT message.
    Wait(WaitResponse),
    /// Response to a KILL message.
    Kill(KillResponse),
}

///
/// # Description
///
/// Enumeration of supported message types.
///
/// This enum identifies the type of operation requested by the client and is transmitted
/// via the HTTP message type header.
///
#[derive(Debug)]
pub enum MessageType {
    /// NEW message type for creating a new sandbox.
    New,
    /// WAIT message type for waiting for an existing sandbox to exit.
    Wait,
    /// KILL message type for terminating an existing sandbox.
    Kill,
}

impl std::fmt::Display for MessageType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MessageType::New => write!(f, "NEW"),
            MessageType::Wait => write!(f, "WAIT"),
            MessageType::Kill => write!(f, "KILL"),
        }
    }
}

impl std::str::FromStr for MessageType {
    type Err = ();

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_ascii_lowercase().as_str() {
            "new" => Ok(Self::New),
            "wait" => Ok(Self::Wait),
            "kill" => Ok(Self::Kill),
            _ => Err(()),
        }
    }
}
