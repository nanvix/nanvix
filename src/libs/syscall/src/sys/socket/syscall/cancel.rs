// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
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
use ::sysapi::ffi::c_int;

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Sends `request`, a networkd call that can wait, such as an `accept()`, and receives its response.
/// If a caught signal whose handler was installed without `SA_RESTART` interrupts the wait, cancels
/// the call.
///
/// Signals stay blocked from before the request is sent, or from when `signal_mask` blocked them,
/// until the first receive of its response restores them atomically, so that a signal delivered in
/// between interrupts that receive, which restarts if the handler was installed with `SA_RESTART`.
/// A handler that runs between two receives of the wait ends it (see
/// [`crate::rpc::recv_response_interruptible_after`]).
///
/// # Parameters
///
/// - `tid`: Thread identifier of the calling thread.
/// - `sockfd`: networkd descriptor of the call, for diagnostics.
/// - `request`: Request of the call.
/// - `signal_mask`: Signals that an earlier step blocked, given only for a waiting poll, which
///   consumes nothing: an interruption fails it even if it completed first.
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
) -> Result<Message, Error> {
    // SAFETY: the call has no payload.
    unsafe { call_pushing(tid, sockfd, request, None, signal_mask) }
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
) -> Result<Message, Error> {
    // SAFETY: the caller guarantees that `buffer` is valid for reads of `len` bytes.
    unsafe { call_pushing(tid, sockfd, request, Some((buffer, len)), None) }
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
) -> Result<Message, Error> {
    let polls: bool = signal_mask.is_some();
    let signal_mask: SignalMaskGuard = match signal_mask {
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
    // TODO (#3904): a call that has a timeout should fail with `EINTR` after a handler installed
    // with `SA_RESTART`, as on Linux, instead of going on.
    match crate::rpc::recv_response_interruptible_after(&token, signal_mask, &mut initial_epoch) {
        Err(error) if error.code == ErrorCode::Interrupted => {
            if cancel(tid, sockfd, token.identifier())? {
                return Err(error);
            }
            let response: Message = crate::rpc::recv_response(&token)?;
            // A poll consumed nothing, so the interruption fails it all the same.
            (!polls).then_some(response).ok_or(error)
        },
        result => result,
    }
}

/// Cancels the networkd call `target` of the calling thread, and returns whether the cancellation
/// came before the call completed. If the cancellation cannot be sent, or networkd refuses it, the
/// call goes on, and its response must be drained.
fn cancel(tid: ThreadIdentifier, sockfd: c_int, target: RequestIdentifier) -> Result<bool, Error> {
    let mut request: Message = SocketCancel::build_request(tid, sockfd, target);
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
