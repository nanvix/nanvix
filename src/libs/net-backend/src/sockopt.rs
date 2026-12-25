// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Options of host sockets, as the guest gets and sets them with `getsockopt()` and
//! `setsockopt()`: with the values and layouts of the guest, translated for the host (see
//! [`SocketOption`]).

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    error::NetError,
    platform::{
        host_option,
        i32_to_raw,
        last_socket_error,
        raw_getsockopt,
        raw_linger,
        raw_setsockopt,
        RawLinger,
        SocklenT,
    },
    NetBackend,
};
use ::core::mem;
use ::log::error;
use ::sys::error::{
    errno_to_error_code,
    ErrorCode,
};
use ::syscall::sys::socket::{
    SocketOption,
    SocketOptionValue,
};

//==================================================================================================
// Socket Options
//==================================================================================================

impl NetBackend {
    ///
    /// # Description
    ///
    /// Reads the option `option` of the socket `sockfd` from the host, as the guest gets it: a flag
    /// as 0 or 1, and the pending error, which reading clears, as a guest error number.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::ProtocolOptionNotAvailable`]: the host does not apply `option`, or `option`
    ///   is `SO_LINGER`, whose value is not an `int`.
    /// - Any error that the host reports.
    ///
    pub fn get_option(
        &self,
        sockfd: i32,
        option: SocketOption,
    ) -> Result<SocketOptionValue, NetError> {
        let value: libc::c_int = match host_option(option) {
            Some(name) if option != SocketOption::Linger => self.int_option(sockfd, name)?,
            _ => return Err(NetError::Errno(ErrorCode::ProtocolOptionNotAvailable)),
        };
        Ok(match option {
            SocketOption::Error if value != 0 => [errno_to_error_code(value).get(), 0],
            SocketOption::Error
            | SocketOption::ReceiveBuffer
            | SocketOption::SendBuffer
            | SocketOption::Type => [value, 0],
            _ => [libc::c_int::from(value != 0), 0],
        })
    }

    ///
    /// # Description
    ///
    /// Sets the option `option` of the socket `sockfd` to `value`, which [`SocketOption::check`]
    /// accepted, on the host, unless the host does not apply the option.
    ///
    /// A nonzero linger timeout makes the final close of the socket block the thread that closes
    /// it, on a Linux host, and fail, on a Windows host, since the socket is non-blocking.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::InvalidArgument`]: the host cannot represent `value`.
    /// - Any error that the host reports.
    ///
    pub fn set_option(
        &self,
        sockfd: i32,
        option: SocketOption,
        value: SocketOptionValue,
    ) -> Result<(), NetError> {
        match (host_option(option), option) {
            (None, _) => Ok(()),
            (Some(name), SocketOption::Linger) => {
                let linger: RawLinger =
                    raw_linger(value).ok_or(NetError::Errno(ErrorCode::InvalidArgument))?;
                set(sockfd, name, &linger)
            },
            (Some(name), _) => set(sockfd, name, &value[0]),
        }
    }

    /// Reads the integer option `name` of the protocol level `level` of the socket `sockfd`.
    pub(crate) fn int_option(
        &self,
        sockfd: i32,
        (level, name): (libc::c_int, libc::c_int),
    ) -> Result<libc::c_int, NetError> {
        // A Windows host writes some flags, such as `TCP_NODELAY`, as a single byte.
        let mut value: libc::c_int = 0;
        let mut len: SocklenT = mem::size_of::<libc::c_int>() as SocklenT;
        let pointer: *mut libc::c_void = (&mut value as *mut libc::c_int).cast();
        // SAFETY: `value` is a valid integer of `len` bytes, and the host reports an invalid socket
        // as an error.
        match unsafe { raw_getsockopt(i32_to_raw(sockfd), level, name, pointer, &mut len) } {
            0 => Ok(value),
            _ => Err(option_error("getsockopt", name)),
        }
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Sets the option `name` of the protocol level `level` of the socket `sockfd` to `value` on the
/// host.
fn set<T>(
    sockfd: i32,
    (level, name): (libc::c_int, libc::c_int),
    value: &T,
) -> Result<(), NetError> {
    let len: SocklenT = mem::size_of::<T>() as SocklenT;
    let pointer: *const libc::c_void = (value as *const T).cast();
    // SAFETY: `value` is a valid value of `len` bytes, and the host reports an invalid socket as an
    // error.
    match unsafe { raw_setsockopt(i32_to_raw(sockfd), level, name, pointer, len) } {
        0 => Ok(()),
        _ => Err(option_error("setsockopt", name)),
    }
}

/// Returns the error of the failed host call `call` on the option `name`.
fn option_error(call: &str, name: libc::c_int) -> NetError {
    let errno: i32 = last_socket_error();
    error!("libc::{call}(): failed with errno={errno:?} (name={name})");
    NetError::Errno(errno_to_error_code(errno))
}

//==================================================================================================
// Tests
//==================================================================================================

#[cfg(test)]
mod test;
