// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use ::sysapi::{
    netinet_in::{
        in_addr,
        in6_addr,
    },
    sys_socket::{
        sa_family_t,
        socket_address_family::{
            AF_INET,
            AF_INET6,
            AF_UNIX,
        },
    },
};

//==================================================================================================
// Helpers
//==================================================================================================

/// Descriptor of the socket of the tests.
const FD: i32 = 3;

/// Returns the IPv4 address `octets` with `port`.
fn ipv4(octets: [u8; 4], port: u16) -> SocketAddress {
    SocketAddress::from(&sockaddr_in {
        sin_len: size_of::<sockaddr_in>() as u8,
        sin_family: AF_INET as sa_family_t,
        sin_port: port.to_be(),
        sin_addr: in_addr {
            s_addr: u32::from_ne_bytes(octets),
        },
        sin_zero: [0; 8],
    })
}

/// Returns the IPv6 address `octets` with `port`, flow information `flowinfo`, and scope `scope`.
fn ipv6(octets: [u8; 16], port: u16, flowinfo: u32, scope: u32) -> SocketAddress {
    SocketAddress::from(&sockaddr_in6 {
        sin6_len: size_of::<sockaddr_in6>() as u8,
        sin6_family: AF_INET6 as sa_family_t,
        sin6_port: port.to_be(),
        sin6_flowinfo: flowinfo,
        sin6_addr: in6_addr { s6_addr: octets },
        sin6_scope_id: scope,
    })
}

/// Records `address` as a destination of the socket `fd` of `table`, bound to the address that
/// `local` returns, as a `sendto()` that sends to it does.
fn record(
    table: &DestinationTable,
    fd: i32,
    address: &SocketAddress,
    local: impl FnOnce() -> Option<SocketAddress>,
) {
    if let Some(peer) = table.send(fd, address, local) {
        table.sent(fd, peer, true);
    }
}

/// Returns the address of the destination of index `index`, among many distinct ones.
fn nth(index: usize) -> SocketAddress {
    let index: u16 = u16::try_from(index).expect("the index should fit a port");
    ipv4([192, 0, 2, 1], 1000 + index)
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[test]
fn destinations_are_recorded_per_socket_and_forgotten() {
    let table: DestinationTable = DestinationTable::default();
    let peer: SocketAddress = ipv4([127, 0, 0, 1], 53);
    assert!(!table.admits(FD, &peer));
    record(&table, FD, &peer, || None);
    assert!(table.admits(FD, &peer));
    // Only the address and the port that the socket sent to are replies, of that socket only.
    assert!(!table.admits(FD, &ipv4([127, 0, 0, 1], 54)));
    assert!(!table.admits(FD, &ipv4([127, 0, 0, 2], 53)));
    assert!(!table.admits(FD + 1, &peer));
    table.forget(FD);
    assert!(!table.admits(FD, &peer));
}

#[test]
fn exposed_sockets_admit_every_source_until_bound_elsewhere_or_forgotten() {
    let table: DestinationTable = DestinationTable::default();
    let stranger: SocketAddress = ipv4([192, 0, 2, 1], 9);
    assert!(!table.expose(FD, true), "the socket was not exposed");
    assert!(table.admits(FD, &stranger));
    assert!(!table.admits(FD + 1, &stranger), "only the exposed socket admits every source");
    assert!(table.expose(FD, false), "the socket was exposed");
    assert!(!table.admits(FD, &stranger), "a socket bound elsewhere is no longer exposed");
    table.expose(FD, true);
    table.forget(FD);
    assert!(!table.admits(FD, &stranger));
}

#[test]
fn the_peer_is_admitted_however_many_destinations_the_socket_has() {
    let table: DestinationTable = DestinationTable::default();
    let peer: SocketAddress = ipv4([127, 0, 0, 1], 53);
    table.connect(FD, &peer, || None);
    for index in 0..=MAX_DESTINATIONS {
        record(&table, FD, &nth(index), || None);
    }
    assert!(table.admits(FD, &peer), "the peer should outlive the recent destinations");
    // An address of another family names no peer, as the one of a disconnection does not.
    let unix: SocketAddress =
        SocketAddress::new(AF_UNIX as sa_family_t, b"s").expect("a Unix address should encode");
    table.connect(FD, &unix, || None);
    assert!(!table.admits(FD, &peer), "a disconnected socket should forget its peer");
}

#[test]
fn a_failed_connection_restores_the_peer() {
    let table: DestinationTable = DestinationTable::default();
    let peer: SocketAddress = ipv4([127, 0, 0, 1], 53);
    let other: SocketAddress = ipv4([127, 0, 0, 1], 54);
    assert_eq!(table.connect(FD, &peer, || None), None);
    let previous: Option<Peer> = table.connect(FD, &other, || None);
    assert!(table.admits(FD, &other) && !table.admits(FD, &peer));
    table.restore_peer(FD, previous);
    assert!(table.admits(FD, &peer) && !table.admits(FD, &other));
}

#[test]
fn unspecified_destinations_name_the_local_host() {
    let table: DestinationTable = DestinationTable::default();
    // A socket that is not bound to an IPv4 address sends to the loopback address.
    record(&table, FD, &ipv4([0; 4], 53), || Some(ipv4([0; 4], 1000)));
    assert!(table.admits(FD, &ipv4([127, 0, 0, 1], 53)));
    // A socket that is bound to one sends to it.
    record(&table, FD + 1, &ipv4([0; 4], 53), || Some(ipv4([192, 0, 2, 7], 1000)));
    assert!(table.admits(FD + 1, &ipv4([192, 0, 2, 7], 53)));
    assert!(!table.admits(FD + 1, &ipv4([127, 0, 0, 1], 53)));
    // The unspecified IPv6 address names the IPv6 loopback address.
    let mut loopback: [u8; 16] = [0; 16];
    loopback[15] = 1;
    record(&table, FD + 2, &ipv6([0; 16], 53, 0, 0), || None);
    assert!(table.admits(FD + 2, &ipv6(loopback, 53, 0, 0)));
}

#[test]
fn only_the_most_recent_destinations_are_kept() {
    let table: DestinationTable = DestinationTable::default();
    for index in 0..MAX_DESTINATIONS {
        record(&table, FD, &nth(index), || None);
    }
    // Recording a known destination again makes it the most recent one.
    record(&table, FD, &nth(0), || None);
    record(&table, FD, &nth(MAX_DESTINATIONS), || None);
    assert!(table.admits(FD, &nth(0)));
    assert!(!table.admits(FD, &nth(1)), "the oldest destination should be forgotten");
    for index in 2..=MAX_DESTINATIONS {
        assert!(table.admits(FD, &nth(index)), "destination {index}");
    }
}

#[test]
fn replies_need_not_repeat_ipv6_flow_and_scope() {
    let table: DestinationTable = DestinationTable::default();
    let mut loopback: [u8; 16] = [0; 16];
    loopback[15] = 1;
    record(&table, FD, &ipv6(loopback, 53, 7, 1), || None);
    assert!(table.admits(FD, &ipv6(loopback, 53, 0, 0)));
    assert!(!table.admits(FD, &ipv6(loopback, 54, 7, 1)));
    // Addresses of other families name no destination.
    let unix: SocketAddress =
        SocketAddress::new(AF_UNIX as sa_family_t, b"s").expect("a Unix address should encode");
    record(&table, FD, &unix, || None);
    assert!(!table.admits(FD, &unix));
}

#[test]
fn only_completed_sends_record_destinations() {
    let table: DestinationTable = DestinationTable::default();
    for index in 0..MAX_DESTINATIONS {
        record(&table, FD, &nth(index), || None);
    }
    let failed: SocketAddress = nth(MAX_DESTINATIONS);
    let first: Peer = table
        .send(FD, &failed, || None)
        .expect("an IPv4 destination");
    let second: Peer = table
        .send(FD, &failed, || None)
        .expect("an IPv4 destination");
    assert!(table.admits(FD, &failed), "a destination is admitted while the socket sends to it");
    table.sent(FD, first, false);
    assert!(table.admits(FD, &failed), "a destination is admitted while another send goes on");
    table.sent(FD, second, false);
    assert!(!table.admits(FD, &failed), "a failed send should leave no destination");
    assert!(table.admits(FD, &nth(0)), "a failed send should evict no destination");
    let sent: Peer = table
        .send(FD, &failed, || None)
        .expect("an IPv4 destination");
    table.sent(FD, sent, true);
    assert!(table.admits(FD, &failed) && !table.admits(FD, &nth(0)));
}

#[test]
fn link_local_peers_keep_their_scope() {
    let table: DestinationTable = DestinationTable::default();
    let mut link_local: [u8; 16] = [0; 16];
    link_local[..2].copy_from_slice(&[0xfe, 0x80]);
    link_local[15] = 1;
    record(&table, FD, &ipv6(link_local, 53, 0, 2), || None);
    assert!(table.admits(FD, &ipv6(link_local, 53, 0, 2)));
    assert!(!table.admits(FD, &ipv6(link_local, 53, 0, 3)), "another link has other hosts");
    // A socket bound to a link-local address sends to one without a scope through its link.
    let mut bound: [u8; 16] = link_local;
    bound[15] = 2;
    record(&table, FD + 1, &ipv6(link_local, 53, 0, 0), || Some(ipv6(bound, 1000, 0, 2)));
    assert!(table.admits(FD + 1, &ipv6(link_local, 53, 0, 2)));
    assert!(!table.admits(FD + 1, &ipv6(link_local, 53, 0, 3)), "another link has other hosts");
}

#[test]
fn ipv4_mapped_addresses_name_ipv4_peers() {
    let table: DestinationTable = DestinationTable::default();
    let mut mapped: [u8; 16] = [0; 16];
    mapped[10..].copy_from_slice(&[0xff, 0xff, 127, 0, 0, 1]);
    // A dual-stack socket that sends to an IPv4 address receives the replies from the mapped one.
    record(&table, FD, &ipv4([127, 0, 0, 1], 53), || None);
    assert!(table.admits(FD, &ipv6(mapped, 53, 0, 0)));
    // One that connects to a mapped address may receive them from the IPv4 one too.
    table.connect(FD + 1, &ipv6(mapped, 54, 0, 0), || None);
    assert!(table.admits(FD + 1, &ipv4([127, 0, 0, 1], 54)));
}
