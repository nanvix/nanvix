// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    sys::socket::{
        message::{
            SocketOptionRequest,
            SocketOptionResponse,
        },
        SocketOption,
        SocketOptionValue,
    },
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
use ::sysapi::ffi::c_int;

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Gets an option of a socket.
///
/// # Parameters
///
/// - `sockfd`: File descriptor of the socket.
/// - `level`: Protocol level of the option.
/// - `name`: Name of the option.
///
/// # Returns
///
/// On success, this function returns the option and its value. On failure, it returns an error
/// instead.
///
pub fn getsockopt(
    sockfd: c_int,
    level: c_int,
    name: c_int,
) -> Result<(SocketOption, SocketOptionValue), Error> {
    ::syslog::trace!("getsockopt(): sockfd={sockfd:?}, level={level:?}, name={name:?}");
    let tid: ThreadIdentifier = ::sys::kcall::pm::__kcall_gettid()?;
    // Address networkd by the descriptor it assigned: the caller passes a flat descriptor.
    let sockfd: c_int = crate::fdtable::resolve_socket(sockfd, "getsockopt")?;
    let option: SocketOption = SocketOption::try_new(level, name)?;
    let value: SocketOptionValue =
        call(SocketOptionRequest::build(tid, sockfd, (level, name), None))?;
    Ok((option, value))
}

///
/// # Description
///
/// Sets an option of a socket.
///
/// # Parameters
///
/// - `sockfd`: File descriptor of the socket.
/// - `level`: Protocol level of the option.
/// - `name`: Name of the option.
/// - `value`: Reads the value to set the option to, once the option is known.
///
/// # Returns
///
/// On success, this function returns empty. On failure, it returns an error instead.
///
pub fn setsockopt(
    sockfd: c_int,
    level: c_int,
    name: c_int,
    value: impl FnOnce(SocketOption) -> Result<SocketOptionValue, Error>,
) -> Result<(), Error> {
    ::syslog::trace!("setsockopt(): sockfd={sockfd:?}, level={level:?}, name={name:?}");
    let tid: ThreadIdentifier = ::sys::kcall::pm::__kcall_gettid()?;
    // Address networkd by the descriptor it assigned: the caller passes a flat descriptor.
    let sockfd: c_int = crate::fdtable::resolve_socket(sockfd, "setsockopt")?;
    let option: SocketOption = SocketOption::try_new(level, name)?;
    let value: SocketOptionValue = option.check(value(option)?)?;
    call(SocketOptionRequest::build(tid, sockfd, (level, name), Some(value))).map(|_| ())
}

/// Sends the socket option request `request` to networkd, and returns the value of the option that
/// it answers with.
fn call(mut request: Message) -> Result<SocketOptionValue, Error> {
    let token: RequestToken = crate::rpc::send_request(&mut request)?;
    let response: Message = crate::rpc::recv_response(&token)?;
    if response.status != 0 {
        let error_code: ErrorCode = ErrorCode::try_from(response.status)?;
        return Err(Error::new(error_code, "socket option request failed"));
    }
    let message: SystemCallMessage = SystemCallMessage::try_from_bytes(response.payload)?;
    match message.kind() {
        SystemCallMessageKind::SocketOptionResponse => {
            Ok(SocketOptionResponse::from_bytes(message.payload).value())
        },
        _ => Err(Error::new(ErrorCode::InvalidMessage, "unexpected message header")),
    }
}
