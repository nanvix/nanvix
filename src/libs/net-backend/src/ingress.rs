// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Host ingress policy for guest network endpoints.
//!
//! Guest sockets are host sockets that the network daemon creates on behalf of the guest. So a
//! guest that listens on a TCP socket, or binds a UDP or a Unix socket, exposes an endpoint that
//! host processes can reach, and the local network as well if the endpoint is bound to the wildcard
//! address or to an address of a network interface of the host. The ingress policy decides which
//! of these endpoints the daemon lets the guest expose, independently of the egress policy (see
//! [`crate::HostFilter`]).
//!
//! Sockets that the guest only uses to connect or to send keep working under every policy: their
//! implicit binds take an ephemeral port, and the replies that they receive come back through
//! them. A UDP socket on an ephemeral port receives the datagrams of any host, though, so the
//! network daemon delivers to it only the replies to its traffic, unless the guest bound it to an
//! address at which the policy exposes it (see [`HostIngress::permits_listen`]).

//==================================================================================================
// Imports
//==================================================================================================

use crate::filter::Transport;
use ::sysapi::netinet_in::{
    sockaddr_in,
    sockaddr_in6,
};
use ::syscall::sys::socket::{
    AddressFamily,
    SocketAddress,
};

//==================================================================================================
// HostIngress
//==================================================================================================

///
/// # Description
///
/// Guest endpoints that the host can reach.
///
/// An endpoint is a TCP socket that listens, a UDP socket bound to a port, which receives the
/// datagrams that anyone sends to it, or a Unix socket bound to a path, which host processes can
/// connect or send to. A TCP socket can bind to any address and port, since only listening makes it
/// reachable, and a UDP socket can bind to the ephemeral port (0), as its implicit bind does when
/// it connects or sends first.
///
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HostIngress {
    /// The guest cannot expose any endpoint: `listen()` fails, and so does `bind()` of a UDP
    /// socket to a port other than 0 or of a Unix socket.
    #[default]
    Deny,
    /// The guest can expose TCP and UDP endpoints bound to a loopback address (`127.0.0.0/8` or
    /// `::1`), which only the local host reaches, but no other endpoint: one bound to the wildcard
    /// address, to an address of a network interface of the host, or to a Unix path.
    Loopback,
    /// The guest can expose every endpoint, as without an ingress policy.
    Any,
}

impl HostIngress {
    /// Textual forms of the policies, as [`HostIngress::parse`] reads them.
    pub const SYNTAX: &'static str = "deny|loopback|any";

    ///
    /// # Description
    ///
    /// Parses a policy: `deny`, `loopback`, or `any`.
    ///
    /// # Returns
    ///
    /// The policy, or `None` if `value` names none.
    ///
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "deny" => Some(Self::Deny),
            "loopback" => Some(Self::Loopback),
            "any" => Some(Self::Any),
            _ => None,
        }
    }

    ///
    /// # Description
    ///
    /// Returns whether a socket may bind to `address`.
    ///
    /// # Parameters
    ///
    /// - `domain`: Communication domain of the socket.
    /// - `transport`: Transport of the socket, or `None` if it is neither a TCP nor a UDP socket.
    /// - `address`: Address to bind to.
    ///
    /// # Returns
    ///
    /// Whether the policy permits the bind.
    ///
    pub fn permits_bind(
        &self,
        domain: AddressFamily,
        transport: Option<Transport>,
        address: &SocketAddress,
    ) -> bool {
        if *self == Self::Any {
            return true;
        }
        match (domain, transport) {
            // Only listening makes a TCP socket reachable, which `permits_listen()` checks.
            (AddressFamily::Inet | AddressFamily::Inet6, Some(Transport::Tcp)) => true,
            // A UDP socket receives the datagrams sent to its port, unless it is the ephemeral one.
            (AddressFamily::Inet | AddressFamily::Inet6, Some(Transport::Udp)) => {
                match ip_endpoint(address) {
                    Some((_, 0)) => true,
                    Some((loopback, _)) => *self == Self::Loopback && loopback,
                    None => false,
                }
            },
            // Sockets without ports, such as raw sockets, are not endpoints that a bind exposes.
            (AddressFamily::Inet | AddressFamily::Inet6, None) => true,
            // A Unix socket bound to a path is reachable by the processes of the host.
            _ => false,
        }
    }

    ///
    /// # Description
    ///
    /// Returns whether a socket bound to `local` may listen.
    ///
    /// Listening on an unbound socket binds it to the wildcard address, so `local`, the address of
    /// an unbound socket, is not a loopback address.
    ///
    /// # Parameters
    ///
    /// - `domain`: Communication domain of the socket.
    /// - `local`: Address to which the socket is bound.
    ///
    /// # Returns
    ///
    /// Whether the policy permits the socket to listen.
    ///
    pub fn permits_listen(&self, domain: AddressFamily, local: &SocketAddress) -> bool {
        match self {
            Self::Deny => false,
            Self::Loopback => {
                matches!(domain, AddressFamily::Inet | AddressFamily::Inet6)
                    && ip_endpoint(local).is_some_and(|(loopback, _)| loopback)
            },
            Self::Any => true,
        }
    }
}

/// Returns whether the IPv4 or IPv6 address `address` is a loopback address (`127.0.0.0/8` or
/// `::1`), along with its port, or `None` if it is not an IPv4 or IPv6 address.
fn ip_endpoint(address: &SocketAddress) -> Option<(bool, u16)> {
    if let Ok(addr) = sockaddr_in::try_from(address) {
        // The address and the port are in network byte order, so their bytes are in that order.
        let loopback: bool = addr.sin_addr.s_addr.to_ne_bytes()[0] == 127;
        return Some((loopback, u16::from_be(addr.sin_port)));
    }
    if let Ok(addr) = sockaddr_in6::try_from(address) {
        let mut loopback: [u8; 16] = [0; 16];
        loopback[15] = 1;
        return Some((addr.sin6_addr.s6_addr == loopback, u16::from_be(addr.sin6_port)));
    }
    None
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(test)]
mod tests;
