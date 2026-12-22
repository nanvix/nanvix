// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Recent destinations of the datagram sockets of the guest.
//!
//! A UDP socket receives the datagrams that any host sends to its port, so it is an endpoint that
//! the host reaches as soon as it is bound, which its first `sendto()` does implicitly. Under a
//! restrictive ingress policy (see [`::net_backend::HostIngress`]), the network daemon lets such a
//! socket receive only the replies to its own traffic, as a stateful firewall does: the datagrams
//! that come from the peer to which the socket is connected, or from a destination to which it is
//! sending or sent, among its [`MAX_DESTINATIONS`] most recent ones, unless the guest bound the
//! socket to an address at which the policy exposes it. A [`DestinationTable`] records them.

//==================================================================================================
// Imports
//==================================================================================================

use ::std::{
    collections::{
        HashMap,
        VecDeque,
    },
    net::Ipv6Addr,
    sync::{
        Mutex,
        MutexGuard,
        PoisonError,
    },
};
use ::sysapi::netinet_in::{
    sockaddr_in,
    sockaddr_in6,
};
use ::syscall::sys::socket::SocketAddress;

//==================================================================================================
// Constants
//==================================================================================================

/// Number of most recent destinations of a socket whose datagrams it receives.
pub const MAX_DESTINATIONS: usize = 64;

//==================================================================================================
// Peer
//==================================================================================================

/// Address and port of a destination, without the fields that a reply need not repeat, such as the
/// flow information of an IPv6 address, or its scope, unless it is a link-local one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Peer {
    /// IPv4 address (network-order octets) and port.
    V4([u8; 4], u16),
    /// IPv6 address, port, and scope of a link-local address (0 for any other address).
    V6([u8; 16], u16, u32),
}

impl Peer {
    /// Returns the peer of the IPv4 or IPv6 socket address `address`, or `None` for an address of
    /// another family. An IPv4-mapped IPv6 address, as which a dual-stack socket names an IPv4
    /// peer, names the IPv4 one.
    fn of(address: &SocketAddress) -> Option<Self> {
        if let Ok(address) = sockaddr_in::try_from(address) {
            // The address is in network byte order, so its bytes in memory are its octets.
            let octets: [u8; 4] = address.sin_addr.s_addr.to_ne_bytes();
            return Some(Self::V4(octets, u16::from_be(address.sin_port)));
        }
        let address: sockaddr_in6 = sockaddr_in6::try_from(address).ok()?;
        let ip: Ipv6Addr = Ipv6Addr::from(address.sin6_addr.s6_addr);
        let port: u16 = u16::from_be(address.sin6_port);
        if let Some(ip) = ip.to_ipv4_mapped() {
            return Some(Self::V4(ip.octets(), port));
        }
        // Hosts of different links may have the same link-local address.
        let scope: u32 = if ip.is_unicast_link_local() {
            address.sin6_scope_id
        } else {
            0
        };
        Some(Self::V6(ip.octets(), port, scope))
    }

    /// Returns the peer to which the host sends the datagrams addressed to `address` by a socket
    /// bound to the address that `local` returns, or `None` for an address of another family. An
    /// unspecified address names the local host, as on Linux, which sends to the IPv4 address to
    /// which the socket is bound, or else to the loopback address, and to `::1` for `::`. A
    /// link-local address without a scope names the link of the link-local address to which the
    /// socket is bound, if any, through which the host sends to it.
    fn to(address: &SocketAddress, local: impl FnOnce() -> Option<SocketAddress>) -> Option<Self> {
        match Self::of(address)? {
            Self::V4([0, 0, 0, 0], port) => {
                let bound: Option<[u8; 4]> = match local().as_ref().and_then(Self::of) {
                    Some(Self::V4(octets, _)) if octets != [0; 4] => Some(octets),
                    _ => None,
                };
                Some(Self::V4(bound.unwrap_or([127, 0, 0, 1]), port))
            },
            Self::V6(octets, port, _) if octets == [0; 16] => {
                Some(Self::V6(Ipv6Addr::LOCALHOST.octets(), port, 0))
            },
            Self::V6(octets, port, 0) if Ipv6Addr::from(octets).is_unicast_link_local() => {
                let scope: u32 = match local().as_ref().and_then(Self::of) {
                    Some(Self::V6(_, _, scope)) => scope,
                    _ => 0,
                };
                Some(Self::V6(octets, port, scope))
            },
            peer => Some(peer),
        }
    }
}

//==================================================================================================
// DestinationTable
//==================================================================================================

/// Sources from which a datagram socket admits datagrams.
#[derive(Default)]
struct Sources {
    /// Whether the socket admits every source, since the ingress policy exposes it.
    exposed: bool,
    /// Peer to which the socket is connected, which it admits however many destinations it has.
    peer: Option<Peer>,
    /// Recent destinations of the socket, the most recent last.
    recent: VecDeque<Peer>,
    /// Destinations to which the socket is sending, with the number of sends to each.
    pending: Vec<(Peer, usize)>,
}

impl Sources {
    /// Records `peer` as the most recent destination, which forgets the oldest destination if
    /// there are [`MAX_DESTINATIONS`] already.
    fn remember(&mut self, peer: Peer) {
        if let Some(index) = self.recent.iter().position(|known| *known == peer) {
            self.recent.remove(index);
        } else if self.recent.len() >= MAX_DESTINATIONS {
            self.recent.pop_front();
        }
        self.recent.push_back(peer);
    }
}

/// Recent destinations of the datagram sockets of the guest, and the sockets that the ingress
/// policy exposes, by host descriptor.
///
/// A socket must be pinned when it records a destination (see the `endpoint` module), so that its
/// descriptor names no other socket, and a new socket forgets the destinations that a closed one
/// with the same descriptor recorded.
#[derive(Default)]
pub struct DestinationTable {
    /// Sources of each socket.
    sockets: Mutex<HashMap<i32, Sources>>,
}

impl DestinationTable {
    /// Forgets the destinations of the socket of the descriptor `fd`, which the host has just
    /// created, or which the guest closed, and whether it is exposed.
    pub fn forget(&self, fd: i32) {
        self.sockets().remove(&fd);
    }

    /// Records whether the ingress policy exposes the socket of the descriptor `fd`, which then
    /// admits the datagrams of every source, and returns whether it exposed it before.
    pub fn expose(&self, fd: i32, exposed: bool) -> bool {
        let mut sockets: MutexGuard<'_, HashMap<i32, Sources>> = self.sockets();
        match sockets.get_mut(&fd) {
            Some(sources) => ::std::mem::replace(&mut sources.exposed, exposed),
            None => {
                if exposed {
                    sockets.entry(fd).or_default().exposed = true;
                }
                false
            },
        }
    }

    /// Records `address` as the peer to which the socket of the descriptor `fd`, bound to the
    /// address that `local` returns, connects (see [`Peer::to`]), or forgets its peer if `address`
    /// names none, as one that disconnects it does. Returns its previous peer, which
    /// [`DestinationTable::restore_peer`] restores if the connection fails.
    pub fn connect(
        &self,
        fd: i32,
        address: &SocketAddress,
        local: impl FnOnce() -> Option<SocketAddress>,
    ) -> Option<Peer> {
        let peer: Option<Peer> = Peer::to(address, local);
        ::std::mem::replace(&mut self.sockets().entry(fd).or_default().peer, peer)
    }

    /// Restores `peer` as the peer of the socket of the descriptor `fd`, after a connection to
    /// another one failed.
    pub fn restore_peer(&self, fd: i32, peer: Option<Peer>) {
        self.sockets().entry(fd).or_default().peer = peer;
    }

    /// Records `address` as a destination to which the socket of the descriptor `fd`, bound to the
    /// address that `local` returns, starts to send (see [`Peer::to`]), whose replies it admits
    /// while it sends. Returns the destination, if any, which [`DestinationTable::sent`] takes.
    pub fn send(
        &self,
        fd: i32,
        address: &SocketAddress,
        local: impl FnOnce() -> Option<SocketAddress>,
    ) -> Option<Peer> {
        let peer: Peer = Peer::to(address, local)?;
        let mut sockets: MutexGuard<'_, HashMap<i32, Sources>> = self.sockets();
        let pending: &mut Vec<(Peer, usize)> = &mut sockets.entry(fd).or_default().pending;
        match pending.iter_mut().find(|(known, _)| *known == peer) {
            Some((_, sends)) => *sends += 1,
            None => pending.push((peer, 1)),
        }
        Some(peer)
    }

    /// Ends a send of the socket of the descriptor `fd` to `peer`, which [`DestinationTable::send`]
    /// started. If the host `sent` the datagram, `peer` becomes the most recent destination of the
    /// socket, which forgets its oldest one if it has [`MAX_DESTINATIONS`] already; otherwise, the
    /// destinations of the socket stay as they were.
    pub fn sent(&self, fd: i32, peer: Peer, sent: bool) {
        let mut sockets: MutexGuard<'_, HashMap<i32, Sources>> = self.sockets();
        let Some(sources) = sockets.get_mut(&fd) else {
            return;
        };
        if let Some(index) = sources.pending.iter().position(|(known, _)| *known == peer) {
            sources.pending[index].1 -= 1;
            if sources.pending[index].1 == 0 {
                sources.pending.swap_remove(index);
            }
        }
        if sent {
            sources.remember(peer);
        }
    }

    /// Returns whether the socket of the descriptor `fd` admits a datagram from `source`: whether
    /// it is exposed, or `source` is its peer, one of its recent destinations, or a destination to
    /// which it is sending.
    pub fn admits(&self, fd: i32, source: &SocketAddress) -> bool {
        let source: Option<Peer> = Peer::of(source);
        self.sockets().get(&fd).is_some_and(|sources| {
            sources.exposed
                || source.is_some_and(|peer| {
                    sources.peer == Some(peer)
                        || sources.recent.contains(&peer)
                        || sources.pending.iter().any(|(known, _)| *known == peer)
                })
        })
    }

    /// Locks the destinations.
    fn sockets(&self) -> MutexGuard<'_, HashMap<i32, Sources>> {
        // Every update leaves the table consistent before it can panic.
        self.sockets.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(test)]
mod tests;
