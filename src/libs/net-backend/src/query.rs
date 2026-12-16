// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    error::NetError,
    platform::{
        i32_to_raw,
        is_interrupted,
        last_socket_error,
    },
    types::LibcSocketAddress,
    NetBackend,
};
use ::log::{
    debug,
    error,
};
use ::sys::error::{
    errno_to_error_code,
    ErrorCode,
};
use ::syscall::sys::socket::SocketAddress;

//==================================================================================================
// Query Operations
//==================================================================================================

impl NetBackend {
    /// Gets the address of the peer connected to a socket.
    pub fn getpeername(&self, sockfd: i32) -> Result<SocketAddress, NetError> {
        let mut address: LibcSocketAddress = LibcSocketAddress::empty();

        debug!("libc::getpeername(): sockfd={sockfd:?}");

        let raw = i32_to_raw(sockfd);
        match unsafe { libc::getpeername(raw, address.as_mut_ptr(), address.length_mut()) } {
            -1 => {
                let errno: i32 = last_socket_error();
                if is_interrupted(errno) {
                    return Err(NetError::Interrupted);
                }
                error!("libc::getpeername(): failed with errno={errno:?}");
                let error: ErrorCode = errno_to_error_code(errno);
                Err(NetError::Errno(error))
            },
            _ => SocketAddress::try_from(&address).map_err(|e| NetError::Errno(e.code)),
        }
    }

    /// Gets the local address of a socket.
    pub fn getsockname(&self, sockfd: i32) -> Result<SocketAddress, NetError> {
        let mut address: LibcSocketAddress = LibcSocketAddress::empty();

        debug!("libc::getsockname(): sockfd={sockfd:?}");

        let raw = i32_to_raw(sockfd);
        match unsafe { libc::getsockname(raw, address.as_mut_ptr(), address.length_mut()) } {
            -1 => {
                let errno: i32 = last_socket_error();
                if is_interrupted(errno) {
                    return Err(NetError::Interrupted);
                }
                error!("libc::getsockname(): failed with errno={errno:?}");
                let error: ErrorCode = errno_to_error_code(errno);
                Err(NetError::Errno(error))
            },
            _ => SocketAddress::try_from(&address).map_err(|e| NetError::Errno(e.code)),
        }
    }
}
