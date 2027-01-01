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
    ffi::{
        c_int,
        c_void,
    },
    sys_socket::{
        sockaddr,
        socklen_t,
    },
    sys_types::{
        c_size_t,
        c_ssize_t,
    },
};
use ::syslog::trace_syscall;

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Sends data to a specific address on a socket. The `sendto()` function sends data on a socket and
/// allows the application to specify the destination address. This function is typically used with
/// connectionless sockets (such as UDP) where each message can be sent to a different destination.
/// For connection-oriented sockets, the destination address is usually ignored since the connection
/// determines the peer. The `sendto()` function may block if the socket send buffer is full, unless
/// the socket is configured for non-blocking operation. This is a cancellation point.
///
/// # Parameters
///
/// - `sockfd`: File descriptor of the socket on which to send data.
/// - `buf`: Pointer to the buffer containing the data to be sent.
/// - `len`: Number of bytes to send from the buffer. A length of `0` is valid and results in
///   sending a zero-length message.
/// - `flags`: Flags that modify the behavior of the send operation (e.g., MSG_DONTWAIT,
///   MSG_NOSIGNAL).
/// - `sockaddr`: Pointer to a socket address structure specifying the destination address.  Can be
///   NULL for connected sockets.
/// - `addrlen`: Size of the socket address structure pointed to by `sockaddr`. Ignored if
///   `sockaddr` is NULL.
///
/// # Returns
///
/// The `sendto()` function returns the number of bytes sent on success. On error, it returns `-1`
/// and sets `errno` to indicate the error. The number of bytes sent may be less than the
/// requested amount if the socket send buffer becomes full. A caught signal that interrupts the
/// wait for room in the send buffer makes it fail with `EINTR` if it sent nothing, and return the
/// number of bytes that it sent otherwise, unless its handler was installed with `SA_RESTART` and
/// the socket has no send timeout (`SO_SNDTIMEO`), which resumes the wait, as on Linux. A datagram
/// is sent whole or not at all.
///
/// # Safety
///
/// This function is unsafe because it may dereference raw pointers and modify global state.
///
/// It is safe to call this function if and only if all the following conditions are met:
/// - `buf` points to a valid buffer containing at least `len` bytes of data.
/// - `buf` remains valid for the duration of the function call.
/// - If `sockaddr` is not NULL, it points to a valid socket address structure.
/// - If `sockaddr` is not NULL, the memory pointed to by `sockaddr` must be at least `addrlen`
///   bytes.
/// - `sockaddr` remains valid for the duration of the function call.
/// - Access to `errno` is synchronized with other threads that may modify it.
///
/// The bytes of the socket address that its family does not use, such as the padding of a
/// `sockaddr_in`, may be uninitialized.
///
#[unsafe(no_mangle)]
#[trace_syscall]
pub unsafe extern "C" fn sendto(
    sockfd: c_int,
    buf: *const c_void,
    len: c_size_t,
    flags: c_int,
    sockaddr: *const sockaddr,
    addrlen: socklen_t,
) -> c_ssize_t {
    crate::pthread::testcancel();

    // Check if `buf` is valid.
    if buf.is_null() {
        ::syslog::warn!(
            "sendto(): invalid buffer (sockfd={sockfd:?}, buf={buf:?}, len={len:?}, \
             flags={flags:?})"
        );
        *__errno_location() = ErrorCode::InvalidArgument.get();
        return -1;
    }

    // NOTE: `len` is not validated here. POSIX permits zero-length datagrams, but the
    // syscall path (`send`/`sendto`) currently rejects empty buffers with EINVAL.

    // Check if `flags` is valid.
    if flags != 0 {
        ::syslog::warn!(
            "sendto(): unsupported flags (sockfd={sockfd:?}, buf={buf:?}, len={len:?}, \
             flags={flags:?})"
        );
        *__errno_location() = ErrorCode::InvalidArgument.get();
        return -1;
    }

    // Attempt to convert `len` to `usize`.
    let len: usize = match len.try_into() {
        Ok(len) => len,
        Err(_error) => {
            ::syslog::warn!(
                "sendto(): failed to convert length (sockfd={sockfd:?}, buf={buf:?}, len={len:?}, \
                 flags={flags:?})"
            );
            *__errno_location() = ErrorCode::InvalidArgument.get();
            return -1;
        },
    };

    // The buffer may hold uninitialized bytes, such as the padding of a structure, so it is passed
    // on as a raw pointer rather than as a slice.
    let data: *const u8 = buf.cast::<u8>();

    // When no destination address is supplied, `sendto()` behaves like `send()`.
    let result: Result<usize, ::sys::error::Error> = if sockaddr.is_null() {
        unsafe { socket::syscall::send_raw(sockfd, data, len, flags) }
    } else {
        // Check if `addrlen` covers a full `sockaddr`.
        if (addrlen as usize) < ::core::mem::size_of::<sockaddr>() {
            ::syslog::warn!(
                "sendto(): invalid socket address length (sockfd={sockfd:?}, \
                 sockaddr={sockaddr:?}, addrlen={addrlen:?})"
            );
            *__errno_location() = ErrorCode::InvalidArgument.get();
            return -1;
        }

        // Attempt to read the socket address. It may hold uninitialized bytes, so it is read
        // through the raw pointer, up to `addrlen` bytes, rather than through a reference.
        let sockaddr: SocketAddr = match SocketAddr::try_from_raw(sockaddr, addrlen) {
            Ok(sockaddr) => sockaddr,
            Err(error) => {
                ::syslog::warn!(
                    "sendto(): {error:?} (sockfd={sockfd:?}, sockaddr={sockaddr:?}, \
                     addrlen={addrlen:?})"
                );
                *__errno_location() = error.code.get();
                return -1;
            },
        };

        unsafe { socket::syscall::sendto_raw(sockfd, data, len, flags, &sockaddr) }
    };

    // Check for errors.
    match crate::pthread::testcancel_if_interrupted(result) {
        Ok(bytes_sent) => match bytes_sent.try_into() {
            Ok(bytes_sent) => bytes_sent,
            Err(_error) => {
                ::syslog::warn!(
                    "sendto(): failed to convert bytes sent (sockfd={sockfd:?}, buf={buf:?}, \
                     len={len:?}, flags={flags:?})"
                );
                *__errno_location() = ErrorCode::ValueOutOfRange.get();
                -1
            },
        },
        Err(error) => {
            ::syslog::warn!(
                "sendto(): {error:?} (sockfd={sockfd:?}, len={len:?}, flags={flags:?})"
            );
            *__errno_location() = error.code.get();
            -1
        },
    }
}
