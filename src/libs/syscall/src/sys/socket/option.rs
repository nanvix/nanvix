// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use ::core::mem;
use ::sys::error::{
    Error,
    ErrorCode,
};
use ::sysapi::{
    ffi::c_int,
    netinet_in::{
        sockopt_ipv6::IPV6_V6ONLY,
        sockopt_levels::{
            IPPROTO_IPV6,
            IPPROTO_TCP,
        },
    },
    netinet_tcp::socket_option_values::TCP_NODELAY,
    sys_select::timeval,
    sys_socket::{
        linger,
        sockopt_option_names::{
            SO_BROADCAST,
            SO_ERROR,
            SO_KEEPALIVE,
            SO_LINGER,
            SO_RCVBUF,
            SO_RCVTIMEO,
            SO_REUSEADDR,
            SO_SNDBUF,
            SO_SNDTIMEO,
            SO_TYPE,
        },
        SOL_SOCKET,
    },
    sys_types::{
        suseconds_t,
        time_t,
    },
};

//==================================================================================================
// Constants
//==================================================================================================

/// Number of microseconds in a second.
const MICROSECONDS_PER_SECOND: c_int = 1_000_000;

//==================================================================================================
// Types
//==================================================================================================

/// Value of a socket option: an `int` in the first element, the members of a `linger` structure in
/// their order, or the seconds and the microseconds of a timeout, zero for none.
pub type SocketOptionValue = [c_int; 2];

//==================================================================================================
// SocketOption
//==================================================================================================

///
/// # Description
///
/// A socket option that `getsockopt()` and `setsockopt()` support. They fail with `ENOPROTOOPT` for
/// any other option.
///
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SocketOption {
    /// Whether the socket may send datagrams to broadcast addresses (`SO_BROADCAST`).
    Broadcast,
    /// Pending error of the socket, which reading clears (`SO_ERROR`, read-only).
    Error,
    /// Whether the connection sends keep-alive probes (`SO_KEEPALIVE`).
    KeepAlive,
    /// How closing the socket handles the data that it did not send yet (`SO_LINGER`).
    Linger,
    /// Whether TCP sends small segments at once instead of coalescing them (`TCP_NODELAY`).
    NoDelay,
    /// Size of the receive buffer, in bytes (`SO_RCVBUF`).
    ReceiveBuffer,
    /// Time that a call that receives waits for data before it fails with `EAGAIN`
    /// (`SO_RCVTIMEO`).
    ReceiveTimeout,
    /// Whether a bind may reuse a local address (`SO_REUSEADDR`).
    ReuseAddress,
    /// Size of the send buffer, in bytes (`SO_SNDBUF`).
    SendBuffer,
    /// Time that a call that sends waits for room before it returns what it sent, or fails with
    /// `EAGAIN` (`SO_SNDTIMEO`).
    SendTimeout,
    /// Type of the socket (`SO_TYPE`, read-only).
    Type,
    /// Whether an IPv6 socket communicates over IPv6 only, without IPv4-mapped addresses
    /// (`IPV6_V6ONLY`).
    V6Only,
}

impl SocketOption {
    ///
    /// # Description
    ///
    /// Returns the option named `name` at the protocol level `level`.
    ///
    /// # Parameters
    ///
    /// - `level`: Protocol level of the option, such as `SOL_SOCKET`.
    /// - `name`: Name of the option, such as `SO_KEEPALIVE`.
    ///
    /// # Returns
    ///
    /// On success, this function returns the option. On failure, it returns an error instead.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::ProtocolOptionNotAvailable`]: the option is not supported.
    ///
    pub fn try_new(level: c_int, name: c_int) -> Result<Self, Error> {
        match (level, name) {
            (SOL_SOCKET, SO_BROADCAST) => Ok(Self::Broadcast),
            (SOL_SOCKET, SO_ERROR) => Ok(Self::Error),
            (SOL_SOCKET, SO_KEEPALIVE) => Ok(Self::KeepAlive),
            (SOL_SOCKET, SO_LINGER) => Ok(Self::Linger),
            (SOL_SOCKET, SO_RCVBUF) => Ok(Self::ReceiveBuffer),
            (SOL_SOCKET, SO_RCVTIMEO) => Ok(Self::ReceiveTimeout),
            (SOL_SOCKET, SO_REUSEADDR) => Ok(Self::ReuseAddress),
            (SOL_SOCKET, SO_SNDBUF) => Ok(Self::SendBuffer),
            (SOL_SOCKET, SO_SNDTIMEO) => Ok(Self::SendTimeout),
            (SOL_SOCKET, SO_TYPE) => Ok(Self::Type),
            (IPPROTO_TCP, TCP_NODELAY) => Ok(Self::NoDelay),
            (IPPROTO_IPV6, IPV6_V6ONLY) => Ok(Self::V6Only),
            _ => {
                Err(Error::new(ErrorCode::ProtocolOptionNotAvailable, "unsupported socket option"))
            },
        }
    }

    ///
    /// # Description
    ///
    /// Returns the size of the value of the option in the buffer of a caller: a `linger` structure
    /// for `SO_LINGER`, a `timeval` structure for `SO_RCVTIMEO` and `SO_SNDTIMEO`, and an `int` for
    /// every other option.
    ///
    pub fn size(&self) -> usize {
        match self {
            Self::Linger => mem::size_of::<linger>(),
            Self::ReceiveTimeout | Self::SendTimeout => mem::size_of::<timeval>(),
            _ => mem::size_of::<c_int>(),
        }
    }

    ///
    /// # Description
    ///
    /// Checks a value that `setsockopt()` sets the option to.
    ///
    /// # Parameters
    ///
    /// - `value`: Value to set the option to.
    ///
    /// # Returns
    ///
    /// On success, this function returns the value, with a flag (any nonzero value turns it on)
    /// turned into 0 or 1, and the unused element cleared. On failure, it returns an error instead.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::ProtocolOptionNotAvailable`]: the option is read-only.
    /// - [`ErrorCode::InvalidArgument`]: the value is a negative buffer size, linger timeout, or
    ///   timeout, or a timeout whose microseconds are not less than a second.
    ///
    pub fn check(&self, [first, second]: SocketOptionValue) -> Result<SocketOptionValue, Error> {
        match self {
            Self::Error | Self::Type => {
                Err(Error::new(ErrorCode::ProtocolOptionNotAvailable, "read-only socket option"))
            },
            Self::ReceiveBuffer | Self::SendBuffer if first < 0 => {
                Err(Error::new(ErrorCode::InvalidArgument, "negative buffer size"))
            },
            Self::ReceiveBuffer | Self::SendBuffer => Ok([first, 0]),
            Self::Linger if second < 0 => {
                Err(Error::new(ErrorCode::InvalidArgument, "negative linger timeout"))
            },
            Self::Linger => Ok([c_int::from(first != 0), second]),
            Self::ReceiveTimeout | Self::SendTimeout
                if first < 0 || !(0..MICROSECONDS_PER_SECOND).contains(&second) =>
            {
                Err(Error::new(ErrorCode::InvalidArgument, "invalid timeout"))
            },
            Self::ReceiveTimeout | Self::SendTimeout => Ok([first, second]),
            Self::Broadcast
            | Self::KeepAlive
            | Self::NoDelay
            | Self::ReuseAddress
            | Self::V6Only => Ok([c_int::from(first != 0), 0]),
        }
    }

    ///
    /// # Description
    ///
    /// Returns the value of `SO_RCVTIMEO` or `SO_SNDTIMEO` for `timeout`, which a caller passes to
    /// `setsockopt()`. As on Linux, a timeout too long for the value is no timeout, as one of zero.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::InvalidArgument`]: `timeout` is negative, or its microseconds are not less
    ///   than a second.
    ///
    pub fn timeout_value(timeout: &timeval) -> Result<SocketOptionValue, Error> {
        // `suseconds_t` is a `c_long`, which is already an `i64` on some x86_64 targets.
        #[cfg_attr(target_arch = "x86_64", allow(clippy::useless_conversion))]
        let microseconds: i64 = i64::from(timeout.tv_usec);
        let microseconds: Option<c_int> = c_int::try_from(microseconds)
            .ok()
            .filter(|microseconds| (0..MICROSECONDS_PER_SECOND).contains(microseconds));
        match (microseconds, c_int::try_from(timeout.tv_sec)) {
            (Some(microseconds), Ok(seconds)) if seconds >= 0 => Ok([seconds, microseconds]),
            (Some(_), Err(_)) if timeout.tv_sec > 0 => Ok([0, 0]),
            _ => Err(Error::new(ErrorCode::InvalidArgument, "invalid timeout")),
        }
    }

    ///
    /// # Description
    ///
    /// Returns the timeout that the value `value` of `SO_RCVTIMEO` or `SO_SNDTIMEO` holds, as
    /// `getsockopt()` reports it.
    ///
    pub fn timeout_of(value: SocketOptionValue) -> timeval {
        // `suseconds_t` is a `c_long`, which is an `int` on some targets.
        #[allow(clippy::useless_conversion)]
        let tv_usec: suseconds_t = suseconds_t::from(value[1]);
        timeval {
            tv_sec: time_t::from(value[0]),
            tv_usec,
        }
    }
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(test)]
mod tests;
