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
        SocketOptionValue,
    },
};
use ::core::ptr;
use ::sys::error::{
    Error,
    ErrorCode,
};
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
/// Sets options on sockets. The `setsockopt()` function sets the option `optname` at the protocol
/// level `level` of the socket `sockfd` to the value pointed to by `optval`. The supported options
/// are `SO_BROADCAST`, `SO_KEEPALIVE`, `SO_LINGER`, `SO_RCVBUF`, `SO_RCVTIMEO`, `SO_REUSEADDR`,
/// `SO_SNDBUF`, and `SO_SNDTIMEO` at the `SOL_SOCKET` level, `TCP_NODELAY` at the `IPPROTO_TCP`
/// level, and `IPV6_V6ONLY` at the `IPPROTO_IPV6` level. Each value is an `int`, except that of
/// `SO_LINGER`, which is a `struct linger`, and those of `SO_RCVTIMEO` and `SO_SNDTIMEO`, which are
/// `struct timeval`s: a zero timeout lets calls wait for as long as they need, and so does one too
/// long to represent, as on Linux.
///
/// # Parameters
///
/// - `sockfd`: File descriptor of the socket on which to set the option.
/// - `level`: The protocol level at which the option resides (e.g., `SOL_SOCKET` for socket-level
///   options, `IPPROTO_TCP` for TCP-level options).
/// - `optname`: The name of the option to set (e.g., `SO_REUSEADDR`, `SO_KEEPALIVE`).
/// - `optval`: Pointer to the buffer containing the option value. The type and size of this buffer
///   depends on the specific option being set.
/// - `optlen`: Length of the option value buffer in bytes.
///
/// # Returns
///
/// The `setsockopt()` function returns `0` on success. On error, it returns `-1` and sets `errno`
/// to indicate the error: `ENOPROTOOPT` if the option is not supported, does not apply to the
/// socket, or is read-only, `EINVAL` if `optlen` is smaller than the size of the value, or if the
/// value is a negative size or timeout, or a timeout whose microseconds are not less than a
/// second, `EFAULT` if `optval` is NULL, `EBADF` if `sockfd` is not a valid descriptor, and
/// `ENOTSOCK` if it is not a socket.
///
/// # Safety
///
/// This function is unsafe because it may dereference raw pointers and modify global state.
///
/// It is safe to call this function if and only if all the following conditions are met:
/// - `optval` points to a valid buffer containing at least `optlen` bytes of data.
/// - `optval` remains valid for the duration of the function call.
/// - Access to `errno` is synchronized with other threads that may modify it.
///
#[unsafe(no_mangle)]
#[trace_syscall]
pub unsafe extern "C" fn setsockopt(
    sockfd: c_int,
    level: c_int,
    optname: c_int,
    optval: *const c_void,
    optlen: socklen_t,
) -> c_int {
    let read = |option: SocketOption| -> Result<SocketOptionValue, Error> {
        let size: usize = option.size();
        if (optlen as usize) < size {
            return Err(Error::new(ErrorCode::InvalidArgument, "option value is too short"));
        }
        if optval.is_null() {
            return Err(Error::new(ErrorCode::BadAddress, "option value is NULL"));
        }
        if let SocketOption::ReceiveTimeout | SocketOption::SendTimeout = option {
            // SAFETY: the caller ensures that `optval` is valid for reads of `optlen` bytes, at
            // least `size`, which is the size of a `timeval` structure.
            let timeout: timeval = unsafe { ptr::read_unaligned(optval.cast::<timeval>()) };
            return SocketOption::timeout_value(&timeout);
        }
        let mut value: SocketOptionValue = [0; 2];
        // SAFETY: the caller ensures that `optval` is valid for reads of `optlen` bytes, at least
        // `size`, and `value` holds `size` bytes.
        unsafe { ptr::copy_nonoverlapping(optval.cast::<u8>(), value.as_mut_ptr().cast(), size) };
        Ok(value)
    };

    match socket::syscall::setsockopt(sockfd, level, optname, read) {
        Ok(()) => 0,
        Err(error) => {
            ::syslog::warn!(
                "setsockopt(): {error:?} (sockfd={sockfd:?}, level={level:?}, optname={optname:?})"
            );
            *__errno_location() = error.code.get();
            -1
        },
    }
}
