// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    errno::__errno_location,
    sys::socket::{
        self,
        SocketOption,
    },
};
use ::core::{
    cmp::min,
    ptr,
};
use ::sys::error::ErrorCode;
use ::sysapi::{
    ffi::{
        c_int,
        c_void,
    },
    sys_select::timeval,
    sys_socket::socklen_t,
};
use ::syslog::trace_syscall;

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Gets options on sockets. The `getsockopt()` function retrieves the current value of the option
/// `optname` at the protocol level `level` of the socket `sockfd`. The supported options are
/// `SO_BROADCAST`, `SO_ERROR`, `SO_KEEPALIVE`, `SO_LINGER`, `SO_RCVBUF`, `SO_RCVTIMEO`,
/// `SO_REUSEADDR`, `SO_SNDBUF`, `SO_SNDTIMEO`, and `SO_TYPE` at the `SOL_SOCKET` level,
/// `TCP_NODELAY` at the `IPPROTO_TCP` level, and `IPV6_V6ONLY` at the `IPPROTO_IPV6` level. Each
/// value is an `int`, except that of `SO_LINGER`, which is a `struct linger`, and those of
/// `SO_RCVTIMEO` and `SO_SNDTIMEO`, which are `struct timeval`s.
///
/// # Parameters
///
/// - `sockfd`: File descriptor of the socket for which to retrieve the option value.
/// - `level`: The protocol level at which the option resides (e.g., SOL_SOCKET for socket-level options).
/// - `optname`: The name of the option to retrieve (e.g., SO_REUSEADDR, SO_KEEPALIVE).
/// - `optval`: Pointer to the buffer where the option value will be stored. It may be NULL if
///   `*optlen` is zero.
/// - `optlen`: Pointer to the length of the option value. On input, it specifies the size of the
///   buffer pointed to by `optval`. On output, it contains the size of the value stored, which is
///   silently truncated to the size of the buffer.
///
/// # Returns
///
/// The `getsockopt()` function returns `0` on success. On error, it returns `-1` and sets `errno`
/// to indicate the error: `ENOPROTOOPT` if the option is not supported, or does not apply to the
/// socket, `EBADF` if `sockfd` is not a valid descriptor, `ENOTSOCK` if it is not a socket, and
/// `EFAULT` if `optlen` is NULL, or if `optval` is NULL while `*optlen` is not zero.
///
/// # Safety
///
/// This function is unsafe because it may dereference raw pointers and modify global state.
///
/// It is safe to call this function if and only if all the following conditions are met:
/// - If `optval` is not NULL, it points to a valid buffer of at least `*optlen` bytes.
/// - `optlen` points to a valid `socklen_t` value.
/// - `optval` and `optlen` remain valid for the duration of the function call.
/// - Access to `errno` is synchronized with other threads that may modify it.
///
#[unsafe(no_mangle)]
#[trace_syscall]
pub unsafe extern "C" fn getsockopt(
    sockfd: c_int,
    level: c_int,
    optname: c_int,
    optval: *mut c_void,
    optlen: *mut socklen_t,
) -> c_int {
    if optlen.is_null() || (optval.is_null() && *optlen != 0) {
        ::syslog::warn!("getsockopt(): invalid buffer (optval={optval:?}, optlen={optlen:?})");
        *__errno_location() = ErrorCode::BadAddress.get();
        return -1;
    }

    match socket::syscall::getsockopt(sockfd, level, optname) {
        Ok((option, value)) => {
            let timeout: timeval;
            let source: *const u8 = match option {
                SocketOption::ReceiveTimeout | SocketOption::SendTimeout => {
                    timeout = SocketOption::timeout_of(value);
                    ptr::from_ref(&timeout).cast::<u8>()
                },
                _ => value.as_ptr().cast::<u8>(),
            };
            let len: usize = min(*optlen as usize, option.size());
            if len > 0 {
                // SAFETY: `source` holds `option.size()` bytes, and the caller ensures that
                // `optval` is valid for writes of `*optlen` bytes.
                ptr::copy_nonoverlapping(source, optval.cast::<u8>(), len);
            }
            *optlen = len as socklen_t;
            0
        },
        Err(error) => {
            ::syslog::warn!(
                "getsockopt(): {error:?} (sockfd={sockfd:?}, level={level:?}, optname={optname:?})"
            );
            *__errno_location() = error.code.get();
            -1
        },
    }
}
