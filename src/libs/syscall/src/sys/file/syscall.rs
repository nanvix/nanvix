// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Client side of `flock()`, whose locks the VFS daemon keeps.
//!
//! The daemon locks every descriptor of its table, so the request names the descriptor by its
//! number. A request that may wait for its lock (see [`FileLockRequest::waits()`]) is parked in the
//! daemon like a blocking pipe read: the daemon grants the lock, or fails the request, with an
//! empty transfer followed by its response, so the thread blocks in a tagged pull, which the kernel
//! interrupts on signals and restarts under `SA_RESTART`. An interrupted request is cancelled,
//! unless the daemon answered it first. The daemon answers the other requests at once.

//==================================================================================================
// Imports
//==================================================================================================

use super::message::{
    FileLockRequest,
    FileLockResponse,
};
use crate::{
    rpc::SignalMaskGuard,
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
    pm::ThreadIdentifier,
};
use ::sysapi::ffi::c_int;

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Applies the operation `operation` (`LOCK_SH`, `LOCK_EX`, or `LOCK_UN`, with `LOCK_NB` or not)
/// to the lock of the open file description of descriptor `fd`.
///
/// # Errors
///
/// - [`ErrorCode::BadFile`]: `fd` is not an open descriptor.
/// - [`ErrorCode::InvalidArgument`]: `operation` is invalid.
/// - [`ErrorCode::TryAgain`]: The lock conflicts with another one, and `operation` has `LOCK_NB`.
/// - [`ErrorCode::Interrupted`]: A caught signal interrupted the wait for the lock.
/// - [`ErrorCode::LockNotAvailable`]: The thread waits for too many requests already.
pub fn flock(fd: c_int, operation: c_int) -> Result<(), Error> {
    let tid: ThreadIdentifier = ::sys::kcall::pm::__kcall_gettid()?;
    let kind: SystemCallMessageKind = SystemCallMessageKind::FileLockRequest;
    if !FileLockRequest::waits(operation) {
        let mut request: Message =
            FileLockRequest::build(tid, kind, fd, operation, RequestIdentifier::NONE);
        let token: RequestToken = crate::rpc::send_request(&mut request)?;
        let response: Message = crate::rpc::recv_response(&token)?;
        return parse_response(&response, SystemCallMessageKind::FileLockResponse).map(|_| ());
    }

    // Keep the signals that the thread could catch blocked until the kernel registers the pull that
    // waits for the grant, so that a signal that arrives meanwhile still interrupts the wait.
    let mut initial_epoch: Option<u32> = None;
    let signal_mask: SignalMaskGuard = SignalMaskGuard::block_all_since(&mut initial_epoch)?;
    let mut request: Message =
        FileLockRequest::build(tid, kind, fd, operation, RequestIdentifier::NONE);
    let token: RequestToken = crate::rpc::send_request(&mut request)?;
    let mut grant: [u8; 1] = [0];
    let cancel = || cancel_lock(tid, token.identifier());
    // SAFETY: `grant` is valid for writes of its length.
    unsafe {
        crate::rpc::wait_parked(
            &token,
            grant.as_mut_ptr(),
            grant.len(),
            Some(signal_mask),
            &mut initial_epoch,
            None,
            cancel,
        )
    }?;

    let response: Message = crate::rpc::recv_response(&token)?;
    parse_response(&response, SystemCallMessageKind::FileLockResponse).map(|_| ())
}

/// Cancels the request `target`, and returns whether the daemon still had it waiting.
fn cancel_lock(tid: ThreadIdentifier, target: RequestIdentifier) -> Result<bool, Error> {
    let kind: SystemCallMessageKind = SystemCallMessageKind::FileLockCancelRequest;
    let mut request: Message = FileLockRequest::build(tid, kind, -1, 0, target);
    let token: RequestToken = crate::rpc::send_request(&mut request)?;
    let response: Message = crate::rpc::recv_response(&token)?;
    Ok(parse_response(&response, SystemCallMessageKind::FileLockCancelResponse)? != 0)
}

/// Returns the value that a response of kind `expected` carries, or the error that it reports.
fn parse_response(response: &Message, expected: SystemCallMessageKind) -> Result<u32, Error> {
    let status: i32 = response.status;
    if status != 0 {
        let code: ErrorCode = ErrorCode::try_from(status).unwrap_or(ErrorCode::InvalidMessage);
        return Err(Error::new(code, "flock() failed"));
    }
    let message: SystemCallMessage = SystemCallMessage::try_from_bytes(response.payload)?;
    if message.kind() != expected {
        return Err(Error::new(ErrorCode::InvalidMessage, "unexpected flock() response"));
    }
    Ok(FileLockResponse::from_bytes(message.payload).value())
}
