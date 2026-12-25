// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use super::message::ResourceLimitMessage;
use crate::{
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
        RequestToken,
    },
    pm::ThreadIdentifier,
};
use ::sysapi::{
    ffi::c_int,
    sys_resource::rlimit,
};

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Gets the soft and hard limits of the calling process on a resource whose limits the VFS daemon
/// keeps: the limits on open files (`RLIMIT_NOFILE`).
///
/// # Errors
///
/// - [`ErrorCode::InvalidArgument`]: The VFS daemon does not keep the limits on `resource`.
///
pub fn getrlimit(resource: c_int) -> Result<rlimit, Error> {
    resource_limits(resource, None)
}

///
/// # Description
///
/// Sets the soft and hard limits of the calling process on a resource whose limits the VFS daemon
/// keeps (see [`getrlimit()`]). Either limit may be lowered, and the soft limit may be raised up to
/// the hard limit, which cannot be raised.
///
/// # Errors
///
/// - [`ErrorCode::InvalidArgument`]: The VFS daemon does not keep the limits on `resource`, or the
///   soft limit exceeds the hard limit.
/// - [`ErrorCode::OperationNotPermitted`]: The hard limit exceeds the current one.
///
pub fn setrlimit(resource: c_int, limits: rlimit) -> Result<(), Error> {
    resource_limits(resource, Some(limits)).map(|_| ())
}

/// Gets the limits of the calling process on `resource` from the VFS daemon, after it sets them to
/// `limits` if given.
fn resource_limits(resource: c_int, limits: Option<rlimit>) -> Result<rlimit, Error> {
    let tid: ThreadIdentifier = ::sys::kcall::pm::__kcall_gettid()?;
    let mut request: Message = ResourceLimitMessage::new(resource, limits).request(tid);
    let token: RequestToken = crate::rpc::send_request(&mut request)?;

    let response: Message = crate::rpc::recv_response(&token)?;
    if response.status != 0 {
        let error_code: ErrorCode = ErrorCode::try_from(response.status)?;
        return Err(Error::new(error_code, "resource limit request failed"));
    }

    let message: SystemCallMessage = SystemCallMessage::try_from_bytes(response.payload)?;
    match ResourceLimitMessage::from_bytes(message.payload).limits() {
        Some(limits) if message.kind() == SystemCallMessageKind::ResourceLimitResponse => {
            Ok(limits)
        },
        _ => Err(Error::new(ErrorCode::InvalidMessage, "unexpected resource limit response")),
    }
}
