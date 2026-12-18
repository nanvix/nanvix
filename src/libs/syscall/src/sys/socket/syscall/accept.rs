// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    sys::socket::{
        message::{
            AcceptSocketRequest,
            AcceptSocketResponse,
        },
        SocketAddr,
        SocketFlags,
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

/// Accepts a connection on the listening socket `sockfd`, with no socket creation flags.
pub fn accept(sockfd: c_int) -> Result<(c_int, SocketAddr), Error> {
    accept_with_flags(sockfd, SocketFlags::default())
}

///
/// # Description
///
/// Accepts a connection on the listening socket `sockfd`, with socket creation flags. The
/// descriptor of the accepted socket is created with the per-descriptor flags and the open file
/// status flags that `flags` requests.
///
/// # Parameters
///
/// - `sockfd`: Descriptor of the listening socket.
/// - `flags`: Socket creation flags.
///
/// # Returns
///
/// On success, the descriptor of the accepted socket and the address of its peer are returned. On
/// failure, an error is returned instead.
///
pub fn accept_with_flags(sockfd: c_int, flags: SocketFlags) -> Result<(c_int, SocketAddr), Error> {
    let tid: ThreadIdentifier = ::sys::kcall::pm::__kcall_gettid()?;

    // Address `networkd` by the descriptor it assigned to the listening socket: the caller passes a
    // flat descriptor, which resolves to the backend (`networkd`) fd.
    let backend_fd: c_int = crate::fdtable::resolve_socket(sockfd, "accept")?;

    // Build request and send it.
    let mut request: Message = AcceptSocketRequest::build(tid, backend_fd);
    let token: RequestToken = crate::rpc::send_request(&mut request)?;

    // Receive response.
    let response: Message = crate::rpc::recv_response(&token)?;

    // Check whether system call succeeded or not.
    if response.status != 0 {
        // System call failed, parse error code and return it.
        match ErrorCode::try_from(response.status) {
            Ok(error_code) => Err(Error::new(error_code, "failed to accept a connection")),
            Err(e) => Err(e),
        }
    } else {
        // System call succeeded, parse response.
        match SystemCallMessage::try_from_bytes(response.payload) {
            // Response was successfully parsed.
            Ok(message) => match message.kind() {
                // Response was successfully parsed.
                SystemCallMessageKind::AcceptSocketResponse => {
                    let response: AcceptSocketResponse =
                        AcceptSocketResponse::from_bytes(message.payload);
                    let remote_fd: c_int = response.sockfd;
                    let sockaddr: SocketAddr = SocketAddr::try_from(&response.address()?)?;

                    // `networkd` created the accepted endpoint (the remote fd); `vfsd` allocates the
                    // application-visible flat descriptor that routes to it, with the requested
                    // flags in place.
                    if remote_fd < 0 {
                        Ok((remote_fd, sockaddr))
                    } else {
                        let fd: c_int = super::register_socket_slot(remote_fd, flags)?;
                        Ok((fd, sockaddr))
                    }
                },
                // Response was not successfully parsed.
                _ => Err(Error::new(ErrorCode::InvalidMessage, "unexpected message header")),
            },
            // Response was not successfully parsed.
            Err(_) => Err(Error::new(ErrorCode::InvalidMessage, "invalid response")),
        }
    }
}
