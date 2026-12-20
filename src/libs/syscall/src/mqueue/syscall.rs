// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Client side of the message queues, which the VFS daemon keeps.
//!
//! The daemon names each open message queue description of a process by the descriptor that
//! `mq_open()` returns, so the library keeps no state of its own. `mq_send()` pushes its message
//! after its request, and `mq_receive()` pulls the message that the daemon pushes once it has one
//! for it. A send that finds its queue full and a receive that finds no message wait in the daemon,
//! as blocking pipe operations, while the thread blocks in a tagged pull, which the kernel bounds
//! with the deadline of `mq_timedsend()` or `mq_timedreceive()` and interrupts on signals (see
//! [`crate::rpc::wait_parked()`]).

//==================================================================================================
// Imports
//==================================================================================================

use super::message::{
    queue_name,
    MessageQueueOpenRequest,
    MessageQueueRequest,
    MessageQueueResponse,
    MessageQueueUnlinkRequest,
};
use crate::{
    message::MessagePartitioner,
    rpc::SignalMaskGuard,
    SystemCallMessage,
    SystemCallMessageKind,
};
use ::alloc::{
    string::ToString,
    vec::Vec,
};
use ::core::time::Duration;
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    ipc::{
        Message,
        RequestIdentifier,
        RequestToken,
    },
    pm::ThreadIdentifier,
    time::SystemTime,
};
use ::sysapi::{
    fcntl::file_status_flags::O_NONBLOCK,
    ffi::{
        c_int,
        c_long,
        c_uint,
    },
    mqueue::{
        mq_attr,
        mqd_t,
        MQ_MAXMSG_DEFAULT,
        MQ_MSGSIZE_DEFAULT,
        MQ_MSGSIZE_MAX,
    },
};

//==================================================================================================
// Constants
//==================================================================================================

/// Maximum time that a send waits for the daemon to take its message.
const MESSAGE_PUSH_TIMEOUT: Duration = Duration::from_secs(1);

/// Maximum number of times that a send that the daemon dropped is submitted again, as a write.
const MAX_DROPPED_SEND_RETRIES: usize = 3;

/// One bulk transfer carries any message: a message has at most `MQ_MSGSIZE_MAX` bytes.
const _: () = assert!(
    MQ_MSGSIZE_MAX <= (::sys::ipc::SG_BULK_MAX_SEGMENTS as usize - 1) * ::arch::mem::PAGE_SIZE
);

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Opens the message queue `name` with `oflag`, creating it with `attributes`, its maximum number
/// of messages and their maximum size, or with the defaults if `oflag` has `O_CREAT`.
pub fn mq_open(
    name: &str,
    oflag: c_int,
    attributes: Option<(c_long, c_long)>,
) -> Result<mqd_t, Error> {
    // `c_long` is `i32` on x86, which the conversions widen, but `i64` on x86_64.
    #[cfg_attr(target_arch = "x86_64", allow(clippy::useless_conversion))]
    let (max_messages, message_size): (i64, i64) = match attributes {
        Some((max_messages, message_size)) => (i64::from(max_messages), i64::from(message_size)),
        None => (MQ_MAXMSG_DEFAULT as i64, MQ_MSGSIZE_DEFAULT as i64),
    };
    let request: MessageQueueOpenRequest = MessageQueueOpenRequest {
        oflag,
        max_messages,
        message_size,
        name: queue_name(name)?.to_string(),
    };
    let tid: ThreadIdentifier = ::sys::kcall::pm::__kcall_gettid()?;
    let mut requests: Vec<Message> =
        request.into_parts(tid, crate::VFS_DESTINATION, crate::VFS_MESSAGE_TYPE)?;
    let token: RequestToken = crate::rpc::send_requests(&mut requests)?;
    let response: Message = crate::rpc::recv_response(&token)?;
    let [descriptor, ..]: [u32; 4] =
        parse_response(&response, SystemCallMessageKind::MessageQueueOpenResponse)?;
    mqd_t::try_from(descriptor)
        .map_err(|_| Error::new(ErrorCode::InvalidMessage, "message queue descriptor is invalid"))
}

/// Closes the message queue descriptor `mqd`.
pub fn mq_close(mqd: mqd_t) -> Result<(), Error> {
    let request: MessageQueueRequest = MessageQueueRequest::new(mqd, 0, 0, 0);
    let kind: SystemCallMessageKind = SystemCallMessageKind::MessageQueueCloseRequest;
    call(kind, request, SystemCallMessageKind::MessageQueueCloseResponse).map(|_| ())
}

/// Removes the name of the message queue `name`.
pub fn mq_unlink(name: &str) -> Result<(), Error> {
    let request: MessageQueueUnlinkRequest = MessageQueueUnlinkRequest {
        name: queue_name(name)?.to_string(),
    };
    let tid: ThreadIdentifier = ::sys::kcall::pm::__kcall_gettid()?;
    let mut requests: Vec<Message> =
        request.into_parts(tid, crate::VFS_DESTINATION, crate::VFS_MESSAGE_TYPE)?;
    let token: RequestToken = crate::rpc::send_requests(&mut requests)?;
    let response: Message = crate::rpc::recv_response(&token)?;
    parse_response(&response, SystemCallMessageKind::MessageQueueUnlinkResponse).map(|_| ())
}

/// Returns the attributes of the message queue of `mqd`, and then sets the `O_NONBLOCK` flag of
/// its description to the one of `flags`, if any.
pub fn mq_attributes(mqd: mqd_t, flags: Option<c_long>) -> Result<mq_attr, Error> {
    let (kind, expected): (SystemCallMessageKind, SystemCallMessageKind) = match flags {
        Some(_) => (
            SystemCallMessageKind::MessageQueueSetAttrRequest,
            SystemCallMessageKind::MessageQueueSetAttrResponse,
        ),
        None => (
            SystemCallMessageKind::MessageQueueGetAttrRequest,
            SystemCallMessageKind::MessageQueueGetAttrResponse,
        ),
    };
    let nonblock: bool = flags.is_some_and(|flags| (flags & c_long::from(O_NONBLOCK)) != 0);
    let request: MessageQueueRequest =
        MessageQueueRequest::new(mqd, 0, 0, if nonblock { O_NONBLOCK } else { 0 });
    let values: [u32; 4] = call(kind, request, expected)?;
    let [flags, max_messages, message_size, messages]: [c_long; 4] = values.map(|value| {
        // The attributes of a queue are bounded by `MQ_MAXMSG_MAX` and `MQ_MSGSIZE_MAX`.
        value as c_long
    });
    Ok(mq_attr {
        mq_flags: flags,
        mq_maxmsg: max_messages,
        mq_msgsize: message_size,
        mq_curmsgs: messages,
    })
}

/// Sends `message` with priority `priority` on the message queue of `mqd`, waiting for room until
/// the real-time clock reaches `deadline`, if any.
///
/// # Errors
///
/// - [`ErrorCode::Interrupted`]: A caught signal interrupted the call.
/// - [`ErrorCode::OperationTimedOut`]: The call timed out.
pub fn mq_send(
    mqd: mqd_t,
    message: &[u8],
    priority: c_uint,
    deadline: Option<SystemTime>,
) -> Result<(), Error> {
    // SAFETY: `message` is valid for reads of `message.len()` bytes.
    unsafe { mq_send_raw(mqd, message.as_ptr(), message.len(), priority, deadline) }
}

/// Sends the message of `len` bytes at `message`, as [`mq_send()`] does. The kernel copies the
/// bytes without interpreting them, so they may be uninitialized, such as the padding of a C
/// structure.
///
/// # Safety
///
/// `message` must be valid for reads of `len` bytes until the call returns.
pub unsafe fn mq_send_raw(
    mqd: mqd_t,
    message: *const u8,
    len: usize,
    priority: c_uint,
    deadline: Option<SystemTime>,
) -> Result<(), Error> {
    let tid: ThreadIdentifier = ::sys::kcall::pm::__kcall_gettid()?;
    let length: u32 = u32::try_from(len).unwrap_or(u32::MAX);
    // A longer message fits no queue, so the daemon takes at most a byte of it.
    let payload_len: usize = len.min(MQ_MSGSIZE_MAX);
    let mut initial_epoch: Option<u32> = None;
    let mut retries: usize = 0;
    let (token, signal_mask): (RequestToken, SignalMaskGuard) = loop {
        let signal_mask: SignalMaskGuard = SignalMaskGuard::block_all_since(&mut initial_epoch)?;
        let request: MessageQueueRequest = MessageQueueRequest::new(mqd, length, priority, 0);
        let mut request: Message =
            request.build(tid, SystemCallMessageKind::MessageQueueSendRequest);
        let token: RequestToken = crate::rpc::send_request(&mut request)?;
        if payload_len == 0 {
            break (token, signal_mask);
        }
        // The signals that the thread could catch stay blocked until the wait for room, so that
        // the handler of a signal that arrives meanwhile runs only there, which ends the wait, or
        // restarts it with its deadline under `SA_RESTART`.
        // SAFETY: the caller guarantees that `message` is valid for reads of `len` bytes, and
        // `payload_len` is at most `len`.
        match unsafe {
            ::sys::kcall::ipc::__kcall_push_tagged_timed_raw(
                crate::VFS_PUSH_PULL_PID,
                crate::VFS_PUSH_PULL_TID,
                message,
                payload_len,
                token.identifier(),
                Some(MESSAGE_PUSH_TIMEOUT),
            )
        } {
            Ok(()) => break (token, signal_mask),
            // The daemon took no byte of the message and dropped the request, which may thus be
            // submitted again, as a write (see `crate::unistd::write()`).
            Err(error)
                if error.code == ErrorCode::OperationTimedOut
                    && deadline
                        .map(crate::rpc::time_left)
                        .is_none_or(|left| left.is_ok_and(|left| !left.is_zero()))
                    && retries < MAX_DROPPED_SEND_RETRIES =>
            {
                retries += 1;
            },
            Err(error) => return Err(error),
        }
    };

    let mut completion: [u8; 1] = [0];
    // SAFETY: `completion` is valid for writes of its length.
    unsafe {
        crate::rpc::wait_parked(
            &token,
            completion.as_mut_ptr(),
            completion.len(),
            Some(signal_mask),
            &mut initial_epoch,
            deadline,
            || withdraw(tid, token.identifier()),
        )
    }?;
    let response: Message = crate::rpc::recv_response(&token)?;
    parse_response(&response, SystemCallMessageKind::MessageQueueSendResponse).map(|_| ())
}

/// Receives the oldest message of the highest priority of the message queue of `mqd` into
/// `buffer`, waiting for one until the real-time clock reaches `deadline`, if any. Returns the
/// length and the priority of the message.
///
/// # Errors
///
/// - [`ErrorCode::Interrupted`]: A caught signal interrupted the call.
/// - [`ErrorCode::OperationTimedOut`]: The call timed out.
pub fn mq_receive(
    mqd: mqd_t,
    buffer: &mut [u8],
    deadline: Option<SystemTime>,
) -> Result<(usize, c_uint), Error> {
    // SAFETY: `buffer` is valid for writes of `buffer.len()` bytes.
    unsafe { mq_receive_raw(mqd, buffer.as_mut_ptr(), buffer.len(), deadline) }
}

/// Receives a message into the `len` bytes at `buffer`, as [`mq_receive()`] does. The buffer is
/// only written, so it may be uninitialized.
///
/// # Safety
///
/// `buffer` must be valid for writes of `len` bytes until the call returns.
pub unsafe fn mq_receive_raw(
    mqd: mqd_t,
    buffer: *mut u8,
    len: usize,
    deadline: Option<SystemTime>,
) -> Result<(usize, c_uint), Error> {
    let tid: ThreadIdentifier = ::sys::kcall::pm::__kcall_gettid()?;
    let length: u32 = u32::try_from(len).unwrap_or(u32::MAX);
    let mut initial_epoch: Option<u32> = None;
    let signal_mask: SignalMaskGuard = SignalMaskGuard::block_all_since(&mut initial_epoch)?;
    let request: MessageQueueRequest = MessageQueueRequest::new(mqd, length, 0, 0);
    let mut request: Message =
        request.build(tid, SystemCallMessageKind::MessageQueueReceiveRequest);
    let token: RequestToken = crate::rpc::send_request(&mut request)?;

    // A pull needs a buffer, even for an empty message, and one bulk transfer carries any message.
    let mut empty: [u8; 1] = [0];
    let (target, target_len): (*mut u8, usize) = match len {
        0 => (empty.as_mut_ptr(), empty.len()),
        _ => (buffer, len.min(MQ_MSGSIZE_MAX)),
    };
    // SAFETY: `target` is either `empty`, of `target_len` bytes, or `buffer`, which the caller
    // guarantees to be valid for writes of `len` bytes, with `target_len` at most `len`.
    let received: usize = unsafe {
        crate::rpc::wait_parked(
            &token,
            target,
            target_len,
            Some(signal_mask),
            &mut initial_epoch,
            deadline,
            || withdraw(tid, token.identifier()),
        )
    }?;
    let response: Message = crate::rpc::recv_response(&token)?;
    let [count, priority, ..]: [u32; 4] =
        parse_response(&response, SystemCallMessageKind::MessageQueueReceiveResponse)?;
    if usize::try_from(count) != Ok(received) {
        return Err(Error::new(ErrorCode::InvalidMessage, "message length mismatch"));
    }
    Ok((received, priority))
}

/// Withdraws the waiting send or receive `target`, and returns whether the daemon withdrew it: a
/// receive that a queued message is reserved for takes the message instead.
fn withdraw(tid: ThreadIdentifier, target: RequestIdentifier) -> Result<bool, Error> {
    let request: MessageQueueRequest = MessageQueueRequest::targeting(u64::from(target.raw()));
    let mut request: Message = request.build(tid, SystemCallMessageKind::MessageQueueCancelRequest);
    let token: RequestToken = crate::rpc::send_request(&mut request)?;
    let response: Message = crate::rpc::recv_response(&token)?;
    let [cancelled, ..]: [u32; 4] =
        parse_response(&response, SystemCallMessageKind::MessageQueueCancelResponse)?;
    Ok(cancelled != 0)
}

/// Sends `request` with kind `kind`, and returns the values of its response, of kind `expected`.
fn call(
    kind: SystemCallMessageKind,
    request: MessageQueueRequest,
    expected: SystemCallMessageKind,
) -> Result<[u32; 4], Error> {
    let tid: ThreadIdentifier = ::sys::kcall::pm::__kcall_gettid()?;
    let mut request: Message = request.build(tid, kind);
    let token: RequestToken = crate::rpc::send_request(&mut request)?;
    let response: Message = crate::rpc::recv_response(&token)?;
    parse_response(&response, expected)
}

/// Returns the values that a response of kind `expected` carries, or the error that it reports.
fn parse_response(response: &Message, expected: SystemCallMessageKind) -> Result<[u32; 4], Error> {
    let status: i32 = response.status;
    if status != 0 {
        let code: ErrorCode = ErrorCode::try_from(status).unwrap_or(ErrorCode::InvalidMessage);
        return Err(Error::new(code, "message queue operation failed"));
    }
    let message: SystemCallMessage = SystemCallMessage::try_from_bytes(response.payload)?;
    if message.kind() != expected {
        return Err(Error::new(ErrorCode::InvalidMessage, "unexpected message queue response"));
    }
    Ok(MessageQueueResponse::from_bytes(message.payload).values())
}
