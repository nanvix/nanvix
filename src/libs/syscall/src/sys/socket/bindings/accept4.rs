// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    errno::__errno_location,
    sys::socket::SocketFlags,
};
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
/// Accepts a connection on a socket, with socket creation flags. The `accept4()` function is
/// equivalent to `accept()`, except that the flags of the new file descriptor and of its open file
/// description are those that `flags` requests, which are set atomically: `SOCK_CLOEXEC` sets
/// `FD_CLOEXEC` and `SOCK_CLOFORK` sets `FD_CLOFORK` on the new file descriptor, and
/// `SOCK_NONBLOCK` sets `O_NONBLOCK` on its open file description. This is a cancellation point,
/// also when `flags` is not valid.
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
/// - `flags`: Bitwise OR of zero or more of `SOCK_CLOEXEC`, `SOCK_CLOFORK`, and `SOCK_NONBLOCK`.
///
/// # Returns
///
/// The `accept4()` function returns a non-negative file descriptor for the new socket on success.
/// On error, it returns `-1` and sets `errno` to indicate the error. If `flags` has another bit set,
/// or if `sockaddr` is not `NULL` but `len` is, it fails with `EINVAL` before it accepts a
/// connection.
///
/// # Safety
///
/// This function is unsafe because it may dereference raw pointers and modify global state.
///
/// It is safe to call this function if and only if all the following conditions are met:
/// - If `sockaddr` is not `NULL`, it must point to a valid socket address structure.
/// - If `sockaddr` is not `NULL`, `len` must not be `NULL` and must point to a valid `socklen_t`.
/// - If `sockaddr` is not `NULL`, the memory pointed to by `sockaddr` must be at least `*len` bytes
///   in size.
/// - `sockaddr` and `len` must remain valid for the duration of the function call.
/// - Access to `errno` is synchronized with other threads that may modify it.
///
#[unsafe(no_mangle)]
#[trace_syscall]
pub unsafe extern "C" fn accept4(
    sockfd: c_int,
    sockaddr: *mut sockaddr,
    len: *mut socklen_t,
    flags: c_int,
) -> c_int {
    crate::pthread::testcancel();

    let flags: SocketFlags = match SocketFlags::try_from(flags) {
        Ok(flags) => flags,
        Err(error) => {
            ::syslog::warn!("accept4(): {error:?} (sockfd={sockfd:?}, flags={flags:#x})");
            *__errno_location() = error.code.get();
            return -1;
        },
    };

    super::accept::accept_with_flags(sockfd, sockaddr, len, flags)
}
