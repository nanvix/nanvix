// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! # Session-Control Protocol
//!
//! Messages that the host and the resident exec supervisor of a guest, its init process, exchange
//! over IKC. The host sends commands: `EXEC` runs a program, `CANCEL` signals the process group of
//! the program that runs, and `SHUTDOWN` stops that program, if any, and powers the guest off. The
//! supervisor reports events: `READY` once it takes commands, `STARTED` once the process of a
//! program starts, `EXITED` once it ends, `FAILED` when a program cannot start (after `STARTED` if
//! its process started), and `BUSY` when an `EXEC` arrives while another program runs.
//!
//! Every message starts with [`SESSION_PROTOCOL_VERSION`], and each side rejects the messages of
//! another version. The host takes events from the init process only, and sends its commands to
//! the thread that reported `READY`, as the kernel stamps the sender of each message. Every message
//! but `EXEC` carries `[version:2][op:4][value:4]`, in little-endian byte order. The host splits an
//! `EXEC` request into [`SystemCallMessagePart`]s, as vfsd splits long hostfs requests, whose body
//! is `[version:2][op:4][path_len:2][args_len:2][env_len:2]` followed by the path, the arguments,
//! and the environment variables, the last two joined with NUL bytes, as `execv()` passes them to
//! the kernel. Both sides check the limits of a request: the host before it sends the request, and
//! the supervisor before it starts the program.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    message::SystemCallMessagePart,
    SystemCallMessage,
    SystemCallMessageKind,
};
use ::alloc::{
    string::String,
    vec::Vec,
};
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    ipc::{
        Message,
        MessageReceiver,
        MessageSender,
        MessageType,
    },
    pm::{
        ProcessIdentifier,
        ThreadIdentifier,
    },
};

//==================================================================================================
// Constants
//==================================================================================================

/// Version of the session-control protocol, which every message carries first.
pub const SESSION_PROTOCOL_VERSION: u16 = 1;

/// Maximum length of the path of an `EXEC` request, as `PATH_MAX` counts a NUL terminator.
pub const SESSION_MAX_PATH_LEN: usize = ::sysapi::limits::PATH_MAX - 1;

/// Maximum length of the arguments of an `EXEC` request, joined with NUL bytes, as for `execv()`.
pub const SESSION_MAX_ARGS_LEN: usize = ::arch::mem::PAGE_SIZE - 1;

/// Maximum length of the environment of an `EXEC` request, joined with NUL bytes, as for `execv()`.
pub const SESSION_MAX_ENV_LEN: usize = ::arch::mem::PAGE_SIZE - 1;

/// Maximum number of parts of an `EXEC` request.
pub const SESSION_MAX_EXEC_PARTS: usize =
    (HEADER_SIZE + SESSION_MAX_PATH_LEN + SESSION_MAX_ARGS_LEN + SESSION_MAX_ENV_LEN)
        .div_ceil(SystemCallMessagePart::PAYLOAD_SIZE);

/// Size of the version and of the operation identifier at the start of each payload.
const PREFIX_SIZE: usize = 6;

/// Size of the header of the body of an `EXEC` request.
const HEADER_SIZE: usize = PREFIX_SIZE + 3 * ::core::mem::size_of::<u16>();

/// Separator of the arguments, and of the environment variables, of an `EXEC` request.
const SEPARATOR: char = '\0';

//==================================================================================================
// Structures
//==================================================================================================

/// Identifier that the host gives to an `EXEC` request, and that the events of the request carry.
pub type SessionOperationId = u32;

/// Event that the exec supervisor reports to the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionEvent {
    /// The supervisor takes commands.
    Ready,
    /// The supervisor started process `pid` to run the program of `EXEC` request `op`.
    Started { op: SessionOperationId, pid: i32 },
    /// The program of `EXEC` request `op` exited with `status`, or 128 + the signal number if a
    /// signal terminated it, and its process group is gone.
    Exited { op: SessionOperationId, status: i32 },
    /// The program of `EXEC` request `op` could not start, with error number `errno`.
    Failed { op: SessionOperationId, errno: i32 },
    /// `EXEC` request `op` arrived while another program runs, and was dropped.
    Busy { op: SessionOperationId },
}

/// Command that the host sends to the exec supervisor in a single message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionCommand {
    /// Sends `signal` to the process group of the program of `EXEC` request `op`, if it runs.
    Cancel { op: SessionOperationId, signal: u32 },
    /// Stops the program that runs, if any, and powers the guest off.
    Shutdown,
}

/// `EXEC` request, which runs a program.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionExecRequest {
    /// Identifier of the request.
    op: SessionOperationId,
    /// Path of the program.
    path: String,
    /// Arguments of the program, which start with its name.
    argv: Vec<String>,
    /// Environment variables of the program.
    envp: Vec<String>,
}

/// Error that rejects an `EXEC` request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionExecError {
    /// Identifier of the request, if the rejected parts carried it.
    pub op: Option<SessionOperationId>,
    /// Reason of the rejection.
    pub code: ErrorCode,
}

/// Reassembles `EXEC` requests from their parts, which arrive in order, each one full but the last.
#[derive(Default)]
pub struct SessionExecAssembler {
    /// Body of the request received so far.
    body: Vec<u8>,
    /// Number of parts of the request in progress, or zero if none is.
    total_parts: u16,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl SessionEvent {
    /// Builds the message that reports the event to the host. The kernel stamps its sender.
    pub fn into_message(self) -> Message {
        let (kind, op, value): (SystemCallMessageKind, SessionOperationId, i32) = match self {
            Self::Ready => (SystemCallMessageKind::SessionReady, 0, 0),
            Self::Started { op, pid } => (SystemCallMessageKind::SessionStarted, op, pid),
            Self::Exited { op, status } => (SystemCallMessageKind::SessionExited, op, status),
            Self::Failed { op, errno } => (SystemCallMessageKind::SessionFailed, op, errno),
            Self::Busy { op } => (SystemCallMessageKind::SessionBusy, op, 0),
        };
        build_message(kind, op, value.to_le_bytes(), MessageReceiver::KERNEL)
    }

    /// Decodes the event that a message of the exec supervisor reports, which is `None` if the
    /// message reports none. Fails with [`ErrorCode::ProtocolNotSupported`] if the message is of
    /// another protocol version.
    pub fn decode(message: &SystemCallMessage) -> Result<Option<Self>, Error> {
        let kind: SystemCallMessageKind = message.kind();
        if !kind.is_session_event() {
            return Ok(None);
        }
        let (op, value): (SessionOperationId, [u8; 4]) = decode_payload(&message.payload)?;
        let value: i32 = i32::from_le_bytes(value);
        Ok(match kind {
            SystemCallMessageKind::SessionReady => Some(Self::Ready),
            SystemCallMessageKind::SessionStarted => Some(Self::Started { op, pid: value }),
            SystemCallMessageKind::SessionExited => Some(Self::Exited { op, status: value }),
            SystemCallMessageKind::SessionFailed => Some(Self::Failed { op, errno: value }),
            SystemCallMessageKind::SessionBusy => Some(Self::Busy { op }),
            _ => None,
        })
    }
}

impl SessionCommand {
    /// Builds the message that sends the command to `receiver`, the thread of the exec supervisor
    /// that reported `READY`.
    pub fn into_message(self, receiver: MessageReceiver) -> Message {
        let (kind, op, value): (SystemCallMessageKind, SessionOperationId, u32) = match self {
            Self::Cancel { op, signal } => {
                (SystemCallMessageKind::SessionCancelRequest, op, signal)
            },
            Self::Shutdown => (SystemCallMessageKind::SessionShutdownRequest, 0, 0),
        };
        build_message(kind, op, value.to_le_bytes(), receiver)
    }

    /// Decodes the command that a single message of the host sends, which is `None` if the message
    /// sends none. Fails with [`ErrorCode::ProtocolNotSupported`] if the message is of another
    /// protocol version.
    pub fn decode(message: &SystemCallMessage) -> Result<Option<Self>, Error> {
        let kind: SystemCallMessageKind = message.kind();
        if kind == SystemCallMessageKind::SessionShutdownRequest {
            return decode_payload(&message.payload).map(|_| Some(Self::Shutdown));
        }
        if kind != SystemCallMessageKind::SessionCancelRequest {
            return Ok(None);
        }
        let (op, value): (SessionOperationId, [u8; 4]) = decode_payload(&message.payload)?;
        let signal: u32 = u32::from_le_bytes(value);
        Ok(Some(Self::Cancel { op, signal }))
    }
}

impl SessionExecRequest {
    ///
    /// # Description
    ///
    /// Creates `EXEC` request `op`, which runs the program at `path` with the arguments `argv`,
    /// which start with its name, and the environment variables `envp`.
    ///
    /// # Errors
    ///
    /// Fails with [`ErrorCode::NameTooLong`] if `path` is longer than [`SESSION_MAX_PATH_LEN`],
    /// with [`ErrorCode::TooBig`] if the arguments or the variables, once joined with NUL bytes,
    /// are longer than [`SESSION_MAX_ARGS_LEN`] or [`SESSION_MAX_ENV_LEN`], and with
    /// [`ErrorCode::InvalidArgument`] if `path` or `argv` is empty, or if an argument or a variable
    /// is empty, or if any of them holds a NUL byte.
    ///
    pub fn new(
        op: SessionOperationId,
        path: String,
        argv: Vec<String>,
        envp: Vec<String>,
    ) -> Result<Self, Error> {
        check_limits(&path, &argv, &envp)
            .map_err(|code| Error::new(code, "invalid session exec request"))?;
        Ok(Self {
            op,
            path,
            argv,
            envp,
        })
    }

    /// Returns the identifier of the request.
    pub fn op(&self) -> SessionOperationId {
        self.op
    }

    /// Returns the path of the program.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Returns the arguments of the program, which start with its name.
    pub fn argv(&self) -> &[String] {
        &self.argv
    }

    /// Returns the environment variables of the program.
    pub fn envp(&self) -> &[String] {
        &self.envp
    }

    /// Splits the request into the messages of its parts, which the host sends, in order, to
    /// `receiver`, the thread of the exec supervisor that reported `READY`.
    pub fn into_messages(&self, receiver: MessageReceiver) -> Result<Vec<Message>, Error> {
        let too_long = |_| Error::new(ErrorCode::TooBig, "session exec request is too long");
        let (args, env): (String, String) = (self.argv.join("\0"), self.envp.join("\0"));
        let fields: [&str; 3] = [&self.path, &args, &env];
        let mut body: Vec<u8> = Vec::from(SESSION_PROTOCOL_VERSION.to_le_bytes());
        body.extend_from_slice(&self.op.to_le_bytes());
        for field in fields {
            body.extend_from_slice(&u16::try_from(field.len()).map_err(too_long)?.to_le_bytes());
        }
        body.extend_from_slice(fields.concat().as_bytes());
        let chunks = body.chunks(SystemCallMessagePart::PAYLOAD_SIZE);
        let total_parts: u16 = u16::try_from(chunks.len()).map_err(too_long)?;
        let mut messages: Vec<Message> = Vec::with_capacity(chunks.len());
        for (part_number, chunk) in (0..total_parts).zip(chunks) {
            let mut payload: [u8; SystemCallMessagePart::PAYLOAD_SIZE] =
                [0; SystemCallMessagePart::PAYLOAD_SIZE];
            payload[..chunk.len()].copy_from_slice(chunk);
            let mut message: Message = SystemCallMessagePart::build_request(
                ThreadIdentifier::NONE,
                SystemCallMessageKind::SessionExecRequestPart,
                total_parts,
                part_number,
                u8::try_from(chunk.len()).map_err(too_long)?,
                payload,
                ProcessIdentifier::INIT,
                MessageType::Ikc,
            )?;
            (message.source, message.destination) = (MessageSender::KERNEL, receiver);
            messages.push(message);
        }
        Ok(messages)
    }

    /// Decodes the body of a request, and checks it as [`Self::new`] does.
    fn decode(body: &[u8]) -> Result<Self, SessionExecError> {
        let op: SessionOperationId = decode_prefix(body).map_err(|error| SessionExecError {
            op: None,
            code: error.code,
        })?;
        let reject = |code: ErrorCode| SessionExecError { op: Some(op), code };
        let len = |index: usize| -> usize {
            let offset: usize = PREFIX_SIZE + 2 * index;
            body.get(offset..offset + 2)
                .map_or(0, |len| usize::from(u16::from_le_bytes([len[0], len[1]])))
        };
        let (path_len, args_len, env_len): (usize, usize, usize) = (len(0), len(1), len(2));
        if body.len() != HEADER_SIZE + path_len + args_len + env_len {
            return Err(reject(ErrorCode::InvalidMessage));
        }
        let text = |start: usize, len: usize| {
            ::core::str::from_utf8(&body[start..start + len])
                .map_err(|_| reject(ErrorCode::InvalidArgument))
        };
        let path: &str = text(HEADER_SIZE, path_len)?;
        let args: &str = text(HEADER_SIZE + path_len, args_len)?;
        let env: &str = text(HEADER_SIZE + path_len + args_len, env_len)?;
        let split = |tokens: &str| -> Vec<String> {
            match tokens {
                "" => Vec::new(),
                tokens => tokens.split(SEPARATOR).map(String::from).collect(),
            }
        };
        let (argv, envp): (Vec<String>, Vec<String>) = (split(args), split(env));
        check_limits(path, &argv, &envp).map_err(reject)?;
        Ok(Self {
            op,
            path: String::from(path),
            argv,
            envp,
        })
    }
}

impl SessionExecAssembler {
    /// Adds a part of an `EXEC` request, and returns the request once its last part arrived. A
    /// first part abandons the request in progress, if any. Fails, and abandons the request in
    /// progress, if the part does not follow the previous one, if the request has too many parts,
    /// or if the request breaks the limits of the protocol.
    pub fn push(
        &mut self,
        message: &SystemCallMessage,
    ) -> Result<Option<SessionExecRequest>, SessionExecError> {
        let part: SystemCallMessagePart = SystemCallMessagePart::from_bytes(message.payload);
        let (total_parts, part_number, size): (u16, u16, usize) =
            (part.total_parts, part.part_number, usize::from(part.payload_size));
        if part_number == 0 {
            self.body.clear();
            self.total_parts = total_parts;
        }
        let is_last: bool = part_number.checked_add(1) == Some(total_parts);
        if total_parts == 0
            || usize::from(total_parts) > SESSION_MAX_EXEC_PARTS
            || total_parts != self.total_parts
            || usize::from(part_number) * SystemCallMessagePart::PAYLOAD_SIZE != self.body.len()
            || size > SystemCallMessagePart::PAYLOAD_SIZE
            || (!is_last && size != SystemCallMessagePart::PAYLOAD_SIZE)
        {
            // A first part names its own request, and a later part the request in progress.
            let first: &[u8] = &part.payload[..size.min(SystemCallMessagePart::PAYLOAD_SIZE)];
            let op: Option<SessionOperationId> =
                decode_prefix(if part_number == 0 { first } else { &self.body }).ok();
            *self = Self::default();
            return Err(SessionExecError {
                op,
                code: ErrorCode::InvalidMessage,
            });
        }
        self.body.extend_from_slice(&part.payload[..size]);
        if !is_last {
            return Ok(None);
        }
        let body: Vec<u8> = ::core::mem::take(self).body;
        SessionExecRequest::decode(&body).map(Some)
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Builds a single-message session message to `receiver`. The kernel stamps the sender of the
/// messages of the guest, and the host sends its own as the kernel.
fn build_message(
    kind: SystemCallMessageKind,
    op: SessionOperationId,
    value: [u8; 4],
    receiver: MessageReceiver,
) -> Message {
    let mut payload: [u8; SystemCallMessage::PAYLOAD_SIZE] = [0; SystemCallMessage::PAYLOAD_SIZE];
    payload[..2].copy_from_slice(&SESSION_PROTOCOL_VERSION.to_le_bytes());
    payload[2..PREFIX_SIZE].copy_from_slice(&op.to_le_bytes());
    payload[PREFIX_SIZE..PREFIX_SIZE + value.len()].copy_from_slice(&value);
    let message: SystemCallMessage = SystemCallMessage::new(kind, payload);
    let sender: MessageSender = MessageSender::KERNEL;
    Message::new(sender, receiver, MessageType::Ikc, None, message.into_bytes())
}

/// Decodes the operation identifier and the value of a single-message session message.
fn decode_payload(payload: &[u8]) -> Result<(SessionOperationId, [u8; 4]), Error> {
    let op: SessionOperationId = decode_prefix(payload)?;
    let mut value: [u8; 4] = [0; 4];
    value.copy_from_slice(&payload[PREFIX_SIZE..PREFIX_SIZE + 4]);
    Ok((op, value))
}

/// Checks the protocol version at the start of a payload, and decodes the operation identifier
/// that follows it.
fn decode_prefix(payload: &[u8]) -> Result<SessionOperationId, Error> {
    match payload {
        [low, high, op0, op1, op2, op3, ..] => {
            if u16::from_le_bytes([*low, *high]) != SESSION_PROTOCOL_VERSION {
                let reason: &str = "unsupported session protocol version";
                return Err(Error::new(ErrorCode::ProtocolNotSupported, reason));
            }
            Ok(SessionOperationId::from_le_bytes([*op0, *op1, *op2, *op3]))
        },
        _ => Err(Error::new(ErrorCode::InvalidMessage, "session message is too short")),
    }
}

/// Checks that an `EXEC` request is within the limits of the protocol.
fn check_limits(path: &str, argv: &[String], envp: &[String]) -> Result<(), ErrorCode> {
    if path.len() > SESSION_MAX_PATH_LEN {
        return Err(ErrorCode::NameTooLong);
    }
    if path.is_empty() || path.contains(SEPARATOR) || argv.is_empty() {
        return Err(ErrorCode::InvalidArgument);
    }
    for (tokens, max_len) in [(argv, SESSION_MAX_ARGS_LEN), (envp, SESSION_MAX_ENV_LEN)] {
        if tokens
            .iter()
            .any(|token| token.is_empty() || token.contains(SEPARATOR))
        {
            return Err(ErrorCode::InvalidArgument);
        }
        // Each token but the last one is followed by a separator.
        let joined_len: usize =
            tokens.iter().map(String::len).sum::<usize>() + tokens.len().saturating_sub(1);
        if joined_len > max_len {
            return Err(ErrorCode::TooBig);
        }
    }
    Ok(())
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(test)]
mod tests;
