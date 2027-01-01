// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    errno::__errno_location,
    sys::{
        socket,
        socket::SocketAddr,
    },
};
use ::sys::error::ErrorCode;
use ::sysapi::{
    ffi::c_int,
    sys_socket::{
        sockaddr,
        socklen_t,
    },
};
use ::syslog::trace_syscall;

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Connects a socket to a remote address. The `connect()` function attempts to make a connection
/// on socket `sockfd` to the address specified by `sockaddr`. If the socket is of type `SOCK_DGRAM`,
/// `connect()` specifies the peer with which the socket is to be associated; this address is that
/// to which datagrams are to be sent and is the only address from which datagrams are received.
/// If the socket is of type `SOCK_STREAM`, `connect()` attempts to make a connection to another
/// socket. This is a cancellation point.
///
/// # Parameters
///
/// - `sockfd`: File descriptor of the socket to connect.
/// - `sockaddr`: Pointer to a socket address structure that specifies the address to connect to.
/// - `len`: Size of the socket address structure pointed to by `sockaddr`.
///
/// # Returns
///
/// The `connect()` function returns `0` on success. On error, it returns `-1` and sets `errno` to
/// indicate the error. A caught signal that interrupts the wait for the connection makes it fail
/// with `EINTR`, unless its handler was installed with `SA_RESTART` and the socket has no send
/// timeout (`SO_SNDTIMEO`), which resumes the wait, as on Linux; the connection then goes on in the
/// background.
///
/// # Safety
///
/// This function is unsafe because it may dereference raw pointers and modify global state.
///
/// It is safe to call this function if and only if all the following conditions are met:
/// - `sockaddr` points to a valid socket address structure.
/// - `sockaddr` remains valid for the duration of the function call.
/// - The memory pointed to by `sockaddr` must be at least `len` bytes in size.
/// - Access to `errno` is synchronized with other threads that may modify it.
///
/// The bytes of the socket address that its family does not use, such as the padding of a
/// `sockaddr_in`, may be uninitialized.
///
#[unsafe(no_mangle)]
#[trace_syscall]
pub unsafe extern "C" fn connect(
    sockfd: c_int,
    sockaddr: *const sockaddr,
    len: socklen_t,
) -> c_int {
    crate::pthread::testcancel();

    // Check if `sockaddr` is valid.
    if sockaddr.is_null() {
        let reason: &str = "invalid socket address";
        ::syslog::warn!(
            "connect(): {reason} (sockfd={sockfd:?}, sockaddr={sockaddr:?}, len={len:?})"
        );
        *__errno_location() = ErrorCode::InvalidArgument.get();
        return -1;
    }

    // Check if `len` is valid.
    if len == 0 {
        let reason: &str = "invalid socket address length";
        ::syslog::warn!(
            "connect(): {reason} (sockfd={sockfd:?}, sockaddr={sockaddr:?}, len={len:?})"
        );
        *__errno_location() = ErrorCode::InvalidArgument.get();
        return -1;
    }

    // Attempt to read the socket address. It may hold uninitialized bytes, so it is read through
    // the raw pointer, up to `len` bytes, rather than through a reference.
    let sockaddr: SocketAddr = match SocketAddr::try_from_raw(sockaddr, len) {
        Ok(sockaddr) => sockaddr,
        Err(error) => {
            ::syslog::warn!(
                "connect(): {error:?} (sockfd={sockfd:?}, sockaddr={sockaddr:?}, len={len:?})"
            );
            *__errno_location() = error.code.get();
            return -1;
        },
    };

    // Attempt to connect the socket and check for errors.
    match socket::syscall::connect(sockfd, &sockaddr) {
        Ok(()) => 0,
        Err(error) => {
            ::syslog::warn!(
                "connect(): {error:?} (sockfd={sockfd:?}, sockaddr={sockaddr:?}, len={len:?})"
            );
            *__errno_location() = error.code.get();
            // The address, such as the path of a local socket, may own memory, which is released
            // before a canceled caller acts upon its request, from which it does not return.
            drop(sockaddr);
            let _ = crate::pthread::testcancel_if_interrupted::<()>(Err(error));
            -1
        },
    }
}
