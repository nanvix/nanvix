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
    sys_socket::{
        linger,
        sockopt_option_names::{
            SO_BROADCAST,
            SO_ERROR,
            SO_KEEPALIVE,
            SO_LINGER,
            SO_RCVBUF,
            SO_REUSEADDR,
            SO_SNDBUF,
            SO_TYPE,
        },
        SOL_SOCKET,
    },
};

//==================================================================================================
// Types
//==================================================================================================

/// Value of a socket option: an `int` in the first element, or the members of a `linger` structure
/// in their order.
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
    /// Whether a bind may reuse a local address (`SO_REUSEADDR`).
    ReuseAddress,
    /// Size of the send buffer, in bytes (`SO_SNDBUF`).
    SendBuffer,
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
            (SOL_SOCKET, SO_REUSEADDR) => Ok(Self::ReuseAddress),
            (SOL_SOCKET, SO_SNDBUF) => Ok(Self::SendBuffer),
            (SOL_SOCKET, SO_TYPE) => Ok(Self::Type),
            (IPPROTO_TCP, TCP_NODELAY) => Ok(Self::NoDelay),
            (IPPROTO_IPV6, IPV6_V6ONLY) => Ok(Self::V6Only),
            // TODO (#3799): support SO_RCVTIMEO and SO_SNDTIMEO.
            _ => {
                Err(Error::new(ErrorCode::ProtocolOptionNotAvailable, "unsupported socket option"))
            },
        }
    }

    ///
    /// # Description
    ///
    /// Returns the size of the value of the option in the buffer of a caller: a `linger` structure
    /// for `SO_LINGER`, and an `int` for every other option.
    ///
    pub fn size(&self) -> usize {
        match self {
            Self::Linger => mem::size_of::<linger>(),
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
    /// - [`ErrorCode::InvalidArgument`]: the value is a negative buffer size or linger timeout.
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
            Self::Broadcast
            | Self::KeepAlive
            | Self::NoDelay
            | Self::ReuseAddress
            | Self::V6Only => Ok([c_int::from(first != 0), 0]),
        }
    }
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(test)]
mod tests;
