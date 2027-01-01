// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    sys::socket::{
        message::{
            ConnectSocketRequest,
            ConnectSocketResponse,
        },
        SocketAddr,
        SocketAddress,
    },
    SystemCallMessage,
    SystemCallMessageKind,
};
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    ipc::Message,
    pm::ThreadIdentifier,
};
use ::sysapi::ffi::c_int;

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Connects a socket.
///
/// # Parameters
///
/// - `sockfd`: File descriptor of the socket.
/// - `sockaddr`: Address of the socket.
///
/// # Returns
///
/// The `connect()` function returns empty on success. On error, it returns an error.
///
pub fn connect(sockfd: c_int, sockaddr: &SocketAddr) -> Result<(), Error> {
    ::syslog::trace!("connect(): fd={:?}, sockaddr={:?}", sockfd, sockaddr);

    let tid: ThreadIdentifier = ::sys::kcall::pm::__kcall_gettid()?;

    let address: SocketAddress = SocketAddress::try_from(sockaddr)?;

    // Address networkd by the descriptor it assigned: the caller passes a flat descriptor.
    let sockfd = crate::fdtable::resolve_socket(sockfd, "connect")?;

    // Build request and send it, and receive the response, unless a caught signal cancels the call
    // first. The connection then goes on in the background, as it does once the send timeout
    // expires, which fails the call with `EINPROGRESS`, or with `EAGAIN` while a Unix socket waits
    // for room in the backlog of its listener.
    let mut request: Message = ConnectSocketRequest::build(tid, sockfd, &address);
    let timed_out: &[ErrorCode] = &[ErrorCode::OperationInProgress, ErrorCode::TryAgain];
    let response: Message = super::cancel::call(tid, sockfd, &mut request, None, timed_out)?;

    // Check whether system call succeeded or not.
    if response.status != 0 {
        // System call failed, parse error code and return it.
        let error_code: ErrorCode = ErrorCode::try_from(response.status)?;
        ::syslog::warn!("connect(): failed ({:?})", error_code);
        Err(Error::new(error_code, "connect() failed"))
    } else {
        // System call succeeded, parse response.
        let message: SystemCallMessage = SystemCallMessage::try_from_bytes(response.payload)?;
        // Response was successfully parsed.
        match message.kind() {
            // Response was successfully parsed.
            SystemCallMessageKind::ConnectSocketResponse => {
                let _response: ConnectSocketResponse =
                    ConnectSocketResponse::from_bytes(message.payload);
                Ok(())
            },
            // Invalid response.
            _ => Err(Error::new(ErrorCode::InvalidMessage, "unexpected message header")),
        }
    }
}
