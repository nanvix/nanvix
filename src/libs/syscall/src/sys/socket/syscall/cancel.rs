// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    poll::socket_message::PollSocketResponse,
    rpc::SignalMaskGuard,
    sys::socket::message::SocketCancel,
    SystemCallMessage,
    SystemCallMessageKind,
};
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
    pm::{
        ProcessIdentifier,
        ThreadIdentifier,
    },
};
use ::sysapi::{
    ffi::c_int,
    netinet_in::message_flags::MSG_DONTWAIT,
};

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Sends `request`, a networkd call that can wait, such as an `accept()`, and receives its response.
/// If a caught signal interrupts the wait, cancels the call, unless the handler of the signal was
/// installed with `SA_RESTART` and no timeout of the socket bounds the call, as networkd captured
/// it when the call started: the wait then goes on, as on Linux. A call whose timeout expired while
/// the handler ran fails with `Interrupted` too, as on Linux, where the signal ends the wait first.
///
/// Signals stay blocked from before the request is sent, or from when `signal_mask` blocked them,
/// until the first receive of its response restores them atomically, so that a signal delivered in
/// between interrupts that receive. A handler that runs between two receives of the wait ends it
/// (see [`crate::rpc::recv_response_reporting_restart_after`]), but one that runs once a handler
/// installed with `SA_RESTART` returned, before the wait goes on, does not end it, as on Linux,
/// where it runs before the call restarts, unless a cancellation request is pending then.
///
/// # Parameters
///
/// - `tid`: Thread identifier of the calling thread.
/// - `sockfd`: networkd descriptor of the call, for diagnostics.
/// - `request`: Request of the call.
/// - `signal_mask`: Signals that an earlier step blocked, given only for a waiting poll, which
///   consumes nothing: an interruption fails it even if it completed first.
/// - `timed_out`: Errors with which networkd answers the call once its timeout expired.
///
/// # Returns
///
/// The response of the call, unless the cancellation came before the call completed, which networkd
/// then does not answer: the call fails with `Interrupted` instead.
///
pub(super) fn call(
    tid: ThreadIdentifier,
    sockfd: c_int,
    request: &mut Message,
    signal_mask: Option<SignalMaskGuard>,
    timed_out: &[ErrorCode],
) -> Result<Message, Error> {
    // SAFETY: the call has no payload.
    unsafe { call_pushing(tid, sockfd, request, None, signal_mask, timed_out) }
}

/// Returns the errors with which networkd answers a send with `flags` once its timeout expired: none
/// if the send does not wait (`MSG_DONTWAIT`).
pub(super) fn send_timed_out(flags: c_int) -> &'static [ErrorCode] {
    if flags & MSG_DONTWAIT == 0 {
        &[ErrorCode::TryAgain]
    } else {
        &[]
    }
}

///
/// # Description
///
/// Does what [`call`] does for a call whose payload follows its request, such as a `send()`, and
/// pushes the `len` bytes at `buffer` after the request, with signals still blocked. The push does
/// not wait, as the kernel hands it to the host at once, so the payload precedes the cancellation,
/// if any. The kernel copies the bytes without interpreting them, so they may be uninitialized,
/// such as the padding of a C structure.
///
/// # Parameters
///
/// - `tid`: Thread identifier of the calling thread.
/// - `sockfd`: networkd descriptor of the call, for diagnostics.
/// - `request`: Request of the call.
/// - `buffer`: Start of the payload of the call.
/// - `len`: Length of the payload, in bytes.
/// - `timed_out`: Errors with which networkd answers the call once its timeout expired.
///
/// # Returns
///
/// The response of the call, unless the cancellation came before the call sent any byte, which
/// networkd then does not answer: the call fails with `Interrupted` instead. A send that the
/// cancellation stopped after its first bytes is answered with their count.
///
/// # Safety
///
/// `buffer` must be valid for reads of `len` bytes until the call returns.
///
pub(super) unsafe fn call_with_raw_payload(
    tid: ThreadIdentifier,
    sockfd: c_int,
    request: &mut Message,
    buffer: *const u8,
    len: usize,
    timed_out: &[ErrorCode],
) -> Result<Message, Error> {
    // SAFETY: the caller guarantees that `buffer` is valid for reads of `len` bytes.
    unsafe { call_pushing(tid, sockfd, request, Some((buffer, len)), None, timed_out) }
}

/// Sends `request`, followed by `payload`, the start and the length of the bytes to push, if any,
/// with signals blocked, since `signal_mask` blocked them if given, and receives the response of
/// the call, which it cancels if a caught signal interrupts the wait (see [`call`]).
///
/// # Safety
///
/// The bytes of `payload`, if any, must be valid for reads until the call returns.
unsafe fn call_pushing(
    tid: ThreadIdentifier,
    sockfd: c_int,
    request: &mut Message,
    payload: Option<(*const u8, usize)>,
    signal_mask: Option<SignalMaskGuard>,
    timed_out: &[ErrorCode],
) -> Result<Message, Error> {
    let polls: bool = signal_mask.is_some();
    let mut signal_mask: SignalMaskGuard = match signal_mask {
        Some(signal_mask) => signal_mask,
        None => SignalMaskGuard::block_all()?,
    };
    let mut initial_epoch: Option<u32> = Some(signal_mask.epoch());
    let token: RequestToken = crate::rpc::send_request(request)?;
    if let Some((buffer, len)) = payload {
        // SAFETY: the caller guarantees that `buffer` is valid for reads of `len` bytes.
        unsafe {
            ::sys::kcall::ipc::__kcall_push_tagged_raw(
                ProcessIdentifier::KERNEL,
                ThreadIdentifier::KERNEL,
                buffer,
                len,
                token.identifier(),
            )
        }?;
    }
    // Whether a handler installed with `SA_RESTART` interrupted the wait, which went on.
    let mut restarted: bool = false;
    let error: Error = loop {
        let wait: Result<Message, Error> = crate::rpc::recv_response_reporting_restart_after(
            &token,
            signal_mask,
            &mut initial_epoch,
        );
        match wait {
            // A handler installed with `SA_RESTART` interrupted the wait, which goes on, unless a
            // timeout of the socket bounds the call, which networkd then cancels, as networkd
            // captured that timeout when the call started. Signals stay blocked until the wait goes
            // on, so that none is missed meanwhile.
            Err(error) if error.code == ErrorCode::RestartRequested => {
                // The request is outstanding, so a failure cancels it, as an interruption does.
                let blocked: SignalMaskGuard = match SignalMaskGuard::block_all() {
                    Ok(blocked) => blocked,
                    Err(error) => break error,
                };
                // A pending cancellation request ends the call as an interruption does, so that the
                // thread acts upon it, as the C libraries of Linux do if it comes before a restart.
                if crate::pthread::cancellation_pending() {
                    break Error::new(ErrorCode::Interrupted, "cancellation requested");
                }
                if cancel(tid, sockfd, token.identifier(), true)? {
                    return Err(Error::new(ErrorCode::Interrupted, "interrupted timed call"));
                }
                // The call goes on, or completed: its answer comes, or came, as usual.
                restarted = true;
                initial_epoch = Some(blocked.epoch());
                signal_mask = blocked;
            },
            Err(error) if error.code == ErrorCode::Interrupted => break error,
            // A timed poll that completed while the handler ran consumed nothing, and fails as an
            // interrupted poll does, as without `SA_RESTART`, and so does a call whose timeout
            // expired meanwhile.
            Ok(response)
                if restarted
                    && ((polls && is_timed_poll(&response)) || times_out(&response, timed_out)) =>
            {
                return Err(Error::new(ErrorCode::Interrupted, "interrupted timed call"));
            },
            result => return result,
        }
    };
    if cancel(tid, sockfd, token.identifier(), false)? {
        return Err(error);
    }
    let response: Message = crate::rpc::recv_response(&token)?;
    // A poll consumed nothing, so the interruption fails it all the same, as it fails a call whose
    // timeout expired while the handler ran.
    if polls || times_out(&response, timed_out) {
        return Err(error);
    }
    Ok(response)
}

/// Tells whether `response` fails with one of the `timed_out` errors, with which networkd answers a
/// call once its timeout expired.
fn times_out(response: &Message, timed_out: &[ErrorCode]) -> bool {
    response.status != 0
        && ErrorCode::try_from(response.status).is_ok_and(|code| timed_out.contains(&code))
}

/// Tells whether `response` answers a poll that a timeout bounds, which then reports what is left of
/// it (see [`PollSocketResponse::left`]).
fn is_timed_poll(response: &Message) -> bool {
    response.status == 0
        && SystemCallMessage::try_from_bytes(response.payload).is_ok_and(|message| {
            message.kind() == SystemCallMessageKind::PollSocketResponse
                && PollSocketResponse::from_bytes(message.payload)
                    .left()
                    .is_some()
        })
}

/// Cancels the networkd call `target` of the calling thread, or, if `if_timed`, only if a timeout of
/// the socket bounds the call, and returns whether the cancellation came before the call completed.
/// If the cancellation cannot be sent, or networkd refuses it, the call goes on, and its response
/// must be drained.
fn cancel(
    tid: ThreadIdentifier,
    sockfd: c_int,
    target: RequestIdentifier,
    if_timed: bool,
) -> Result<bool, Error> {
    let mut request: Message = SocketCancel::build_request_with(tid, sockfd, target, if_timed);
    let token: RequestToken = match crate::rpc::send_request(&mut request) {
        Ok(token) => token,
        Err(error) => {
            ::syslog::warn!(
                "cancel(): failed to send a cancellation (sockfd={sockfd}, request_id={}, \
                 error={error:?})",
                target.raw()
            );
            return Ok(false);
        },
    };
    let response: Message = crate::rpc::recv_response(&token)?;
    if response.status != 0 {
        ::syslog::warn!(
            "cancel(): networkd refused a cancellation (sockfd={sockfd}, request_id={}, status={})",
            target.raw(),
            { response.status }
        );
        return Ok(false);
    }
    let message: SystemCallMessage = SystemCallMessage::try_from_bytes(response.payload)?;
    if message.kind() != SystemCallMessageKind::SocketCancelResponse {
        return Err(Error::new(
            ErrorCode::InvalidMessage,
            "unexpected socket cancellation response",
        ));
    }
    Ok(SocketCancel::cancelled(&message.payload))
}
