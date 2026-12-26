// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Host endpoints owned by the network daemon.
//!
//! The network daemon creates every host socket that the guest uses, and the guest names them by
//! the host descriptor. The [`EndpointTable`] records each of them with the effective properties
//! (domain, socket type, and protocol) that it was created with, from its creation by `socket()`,
//! `socketpair()`, or `accept()` until its final close. Duplicates need no entries of their own:
//! `vfsd` shares one endpoint among all duplicates of a socket descriptor, including the ones that
//! `fork()` inherits, and closes the endpoint only when the last of them is closed.
//!
//! Every call on the host descriptor of an endpoint pins the endpoint until the call returns (see
//! [`SocketTable`]). A call on a descriptor that is not in the table fails with `EBADF`, which
//! keeps the guest away from host descriptors that the network daemon did not create, and from a
//! descriptor that the host reuses after the guest closed it. A call that cannot complete at once
//! waits on its host socket, which is non-blocking, and closing the endpoint ends that wait: the
//! calls in flight on it fail with `EBADF` promptly on every host, whatever they wait for, and its
//! host descriptor is closed when the last of them returns.

//==================================================================================================
// Imports
//==================================================================================================

use ::net_backend::{
    Transport,
    table::{
        PinnedSocket,
        SocketTable,
    },
};
use ::syscall::{
    netinet::in_::Protocol,
    sys::socket::{
        AddressFamily,
        SocketOptionValue,
        SocketType,
    },
};

//==================================================================================================
// EndpointInfo
//==================================================================================================

///
/// # Description
///
/// Effective properties of a host endpoint, with the socket options that the network daemon records
/// for it (see the `dispatch::sockopt` module).
///
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EndpointInfo {
    /// Communication domain.
    domain: AddressFamily,
    /// Socket type, without socket creation flags.
    typ: SocketType,
    /// Effective protocol.
    protocol: Protocol,
    /// Whether the guest enabled `SO_REUSEADDR`.
    reuse_address: bool,
    /// Members of the `linger` structure that the guest set with `SO_LINGER`.
    linger: SocketOptionValue,
    /// Seconds and microseconds of the timeout that the guest set with `SO_RCVTIMEO`, zero for
    /// none.
    receive_timeout: SocketOptionValue,
    /// Seconds and microseconds of the timeout that the guest set with `SO_SNDTIMEO`, zero for
    /// none.
    send_timeout: SocketOptionValue,
}

impl EndpointInfo {
    ///
    /// # Description
    ///
    /// Creates the properties of an endpoint from the arguments that created it.
    ///
    /// The default protocol of an Internet socket is resolved to the protocol that the host uses
    /// for its type: TCP for a stream socket and UDP for a datagram socket.
    ///
    /// # Parameters
    ///
    /// - `domain`: Communication domain.
    /// - `typ`: Socket type, without socket creation flags.
    /// - `protocol`: Requested protocol.
    ///
    /// # Returns
    ///
    /// The properties of the endpoint.
    ///
    pub fn new(domain: AddressFamily, typ: SocketType, protocol: Protocol) -> Self {
        let protocol: Protocol = match (domain, typ, protocol) {
            (AddressFamily::Inet | AddressFamily::Inet6, SocketType::Stream, Protocol::Ip) => {
                Protocol::Tcp
            },
            (AddressFamily::Inet | AddressFamily::Inet6, SocketType::Datagram, Protocol::Ip) => {
                Protocol::Udp
            },
            _ => protocol,
        };
        Self {
            domain,
            typ,
            protocol,
            reuse_address: false,
            linger: [0, 0],
            receive_timeout: [0, 0],
            send_timeout: [0, 0],
        }
    }

    /// Returns the communication domain of the endpoint.
    pub fn domain(&self) -> AddressFamily {
        self.domain
    }

    /// Returns the type of the endpoint.
    pub fn typ(&self) -> SocketType {
        self.typ
    }

    /// Returns whether the guest enabled `SO_REUSEADDR` on the endpoint.
    pub fn reuse_address(&self) -> bool {
        self.reuse_address
    }

    /// Records whether the guest enabled `SO_REUSEADDR` on the endpoint.
    pub fn set_reuse_address(&mut self, reuse_address: bool) {
        self.reuse_address = reuse_address;
    }

    /// Returns the members of the `linger` structure that the guest set with `SO_LINGER`.
    pub fn linger(&self) -> SocketOptionValue {
        self.linger
    }

    /// Records the members of the `linger` structure that the guest set with `SO_LINGER`.
    pub fn set_linger(&mut self, linger: SocketOptionValue) {
        self.linger = linger;
    }

    /// Returns the seconds and the microseconds of the timeout that the guest set with
    /// `SO_RCVTIMEO`, zero for none.
    pub fn receive_timeout(&self) -> SocketOptionValue {
        self.receive_timeout
    }

    /// Records the seconds and the microseconds of the timeout that the guest set with
    /// `SO_RCVTIMEO`, zero for none.
    pub fn set_receive_timeout(&mut self, timeout: SocketOptionValue) {
        self.receive_timeout = timeout;
    }

    /// Returns the seconds and the microseconds of the timeout that the guest set with
    /// `SO_SNDTIMEO`, zero for none.
    pub fn send_timeout(&self) -> SocketOptionValue {
        self.send_timeout
    }

    /// Records the seconds and the microseconds of the timeout that the guest set with
    /// `SO_SNDTIMEO`, zero for none.
    pub fn set_send_timeout(&mut self, timeout: SocketOptionValue) {
        self.send_timeout = timeout;
    }

    ///
    /// # Description
    ///
    /// Returns the transport of the endpoint: TCP for an Internet stream socket that uses TCP, and
    /// UDP for an Internet datagram socket that uses UDP.
    ///
    /// # Returns
    ///
    /// The transport of the endpoint, or `None` if it is neither a TCP nor a UDP socket, such as a
    /// raw socket, which has no ports.
    ///
    pub fn transport(&self) -> Option<Transport> {
        match (self.domain, self.typ, self.protocol) {
            (AddressFamily::Inet | AddressFamily::Inet6, SocketType::Stream, Protocol::Tcp) => {
                Some(Transport::Tcp)
            },
            (AddressFamily::Inet | AddressFamily::Inet6, SocketType::Datagram, Protocol::Udp) => {
                Some(Transport::Udp)
            },
            _ => None,
        }
    }
}

//==================================================================================================
// EndpointTable
//==================================================================================================

/// Host endpoints that the network daemon created for the guest, by host descriptor.
pub type EndpointTable = SocketTable<EndpointInfo>;

/// An endpoint that a call pinned with [`SocketTable::pin`].
pub type PinnedEndpoint<'a> = PinnedSocket<'a, EndpointInfo>;

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(test)]
mod tests;
