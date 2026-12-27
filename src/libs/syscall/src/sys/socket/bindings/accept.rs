// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    errno::__errno_location,
    sys::socket::SocketFlags,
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
/// Accepts a connection on a socket. The `accept()` function extracts the first connection request
/// on the queue of pending connections for the listening socket, `sockfd`, creates a new connected
/// socket, and returns a new file descriptor referring to that socket. The newly created socket is
/// not in the listening state. The original socket `sockfd` is unaffected by this call. This is a
/// cancellation point.
///
/// # Parameters
///
/// - `sockfd`: File descriptor of the listening socket.
/// - `sockaddr`: Pointer to a socket address structure where the address of the connecting entity
///   will be stored. If this is `NULL`, no address information is returned.
/// - `len`: Pointer to the size of the socket address structure. On input, it specifies the size
///   of the structure pointed to by `sockaddr`. On output, it contains the actual size of the
///   address returned. If `sockaddr` is `NULL`, this parameter is ignored and may be `NULL`. An
///   address larger than the structure is truncated to its size, and its actual size, which then
///   exceeds the size of the structure, is still returned.
///
/// # Returns
///
/// The `accept()` function returns a non-negative file descriptor for the new socket on success.
/// On error, it returns `-1` and sets `errno` to indicate the error. A caught signal that interrupts
/// the wait for a connection makes it fail with `EINTR`, unless its handler was installed with
/// `SA_RESTART` and the socket has no receive timeout (`SO_RCVTIMEO`), which resumes the wait, as
/// on Linux; a connection accepted before the interruption took effect is returned instead. If
/// `sockaddr` is not `NULL` but `len` is, it fails with `EINVAL` before it accepts a connection.
///
/// # Safety
///
/// This function is unsafe because it may dereference raw pointers and modify global state.
///
/// It is safe to call this function if and only if all the following conditions are met:
/// - If `sockaddr` is not `NULL`, it must point to a valid socket address structure.
/// - If `sockaddr` is not `NULL`, `len` must not be `NULL` and must point to a valid `socklen_t`.
/// - If `sockaddr` is not `NULL`, the memory pointed to by `sockaddr` must be at least `*len` bytes in size.
/// - `sockaddr` and `len` must remain valid for the duration of the function call.
/// - Access to `errno` is synchronized with other threads that may modify it.
///
#[unsafe(no_mangle)]
#[trace_syscall]
pub unsafe extern "C" fn accept(
    sockfd: c_int,
    sockaddr: *mut sockaddr,
    len: *mut socklen_t,
) -> c_int {
    crate::pthread::testcancel();
    accept_with_flags(sockfd, sockaddr, len, SocketFlags::default())
}

///
/// # Description
///
/// Accepts a connection on the listening socket `sockfd`, creating the descriptor of the accepted
/// socket with the socket creation flags `flags`, and stores the address of its peer in `sockaddr`
/// and `len`, if requested. This is the body of `accept()` and `accept4()`, which check for a
/// cancellation request on entry: it acts upon a request that ends its wait.
///
/// # Returns
///
/// The descriptor of the accepted socket on success. On error, `-1` is returned and `errno` is set
/// to indicate the error.
///
/// # Safety
///
/// The caller must ensure the conditions that `accept()` requires.
///
pub(super) unsafe fn accept_with_flags(
    sockfd: c_int,
    sockaddr: *mut sockaddr,
    len: *mut socklen_t,
    flags: SocketFlags,
) -> c_int {
    // The address of the peer is stored only with the size of its buffer, so check it before a
    // connection is accepted.
    if !sockaddr.is_null() && len.is_null() {
        ::syslog::warn!(
            "accept(): invalid length pointer (sockfd={sockfd:?}, sockaddr={sockaddr:?}, \
             len={len:?})"
        );
        *__errno_location() = ErrorCode::InvalidArgument.get();
        return -1;
    }

    // Accept connection and check for errors.
    match crate::pthread::testcancel_if_interrupted(crate::sys::socket::syscall::accept_with_flags(
        sockfd, flags,
    )) {
        Ok((fd, peer)) => {
            // Store the address of the peer, if requested, truncated to the size of the buffer.
            if !sockaddr.is_null() {
                // SAFETY: the caller ensures that `len` is valid, and that the first `*len` bytes
                // at `sockaddr` are valid for writes.
                if let Err(error) = unsafe { peer.store_raw(sockaddr, len) } {
                    ::syslog::warn!("accept(): {error:?} (sockfd={sockfd:?}, fd={fd:?})");
                    // The connection cannot be returned without the address of its peer.
                    if let Err(error) = crate::unistd::syscall::close(fd) {
                        ::syslog::warn!("accept(): {error:?} (fd={fd:?})");
                    }
                    *__errno_location() = error.code.get();
                    return -1;
                }
            }

            fd
        },
        Err(error) => {
            ::syslog::warn!(
                "accept(): {error:?} (sockfd={sockfd:?}, sockaddr={sockaddr:?}, len={len:?})"
            );
            *__errno_location() = error.code.get();
            -1
        },
    }
}
