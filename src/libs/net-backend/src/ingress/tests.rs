// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use ::sysapi::{
    netinet_in::{
        in6_addr,
        in_addr,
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

/// IPv4 loopback address.
const LOOPBACK: [u8; 4] = [127, 0, 0, 1];

/// IPv4 wildcard address.
const WILDCARD: [u8; 4] = [0, 0, 0, 0];

/// IPv4 address of a network interface of the host.
const LAN: [u8; 4] = [192, 168, 1, 10];

/// IPv6 loopback address.
const LOOPBACK6: [u8; 16] = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];

/// IPv6 wildcard address.
const WILDCARD6: [u8; 16] = [0; 16];

/// IPv4 loopback address, mapped to IPv6.
const MAPPED_LOOPBACK6: [u8; 16] = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff, 127, 0, 0, 1];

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

/// Returns the IPv6 address `octets` with `port`.
fn ipv6(octets: [u8; 16], port: u16) -> SocketAddress {
    SocketAddress::from(&sockaddr_in6 {
        sin6_len: size_of::<sockaddr_in6>() as u8,
        sin6_family: AF_INET6 as sa_family_t,
        sin6_port: port.to_be(),
        sin6_flowinfo: 0,
        sin6_addr: in6_addr { s6_addr: octets },
        sin6_scope_id: 0,
    })
}

/// Returns a Unix address.
fn unix() -> SocketAddress {
    SocketAddress::new(AF_UNIX as sa_family_t, b"s").expect("a Unix address should encode")
}

/// Returns whether `ingress` permits a UDP socket of `domain` to bind to `address`.
fn binds_udp(ingress: HostIngress, domain: AddressFamily, address: &SocketAddress) -> bool {
    ingress.permits_bind(domain, Some(Transport::Udp), address)
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[test]
fn parse_reads_every_policy() {
    assert_eq!(HostIngress::default(), HostIngress::Deny);
    for (value, ingress) in [
        ("deny", HostIngress::Deny),
        ("loopback", HostIngress::Loopback),
        ("any", HostIngress::Any),
        (" any ", HostIngress::Any),
    ] {
        assert_eq!(HostIngress::parse(value), Some(ingress), "{value}");
    }
    for value in ["", "Any", "all", "loopback-only", "127.0.0.1"] {
        assert_eq!(HostIngress::parse(value), None, "{value} should be rejected");
    }
}

#[test]
fn deny_exposes_no_endpoint() {
    let ingress: HostIngress = HostIngress::Deny;
    let inet: AddressFamily = AddressFamily::Inet;
    // No socket listens, not even on a loopback address.
    assert!(!ingress.permits_listen(inet, &ipv4(LOOPBACK, 8080)));
    assert!(!ingress.permits_listen(AddressFamily::Inet6, &ipv6(LOOPBACK6, 8080)));
    // No UDP socket binds to a port, but UDP sockets bind to the ephemeral port of any address.
    assert!(!binds_udp(ingress, inet, &ipv4(LOOPBACK, 53)));
    assert!(binds_udp(ingress, inet, &ipv4(WILDCARD, 0)));
    assert!(binds_udp(ingress, inet, &ipv4(LAN, 0)));
    // TCP sockets bind to any address and port, since they cannot listen.
    assert!(ingress.permits_bind(inet, Some(Transport::Tcp), &ipv4(WILDCARD, 8080)));
    // No Unix socket binds or listens.
    assert!(!ingress.permits_bind(AddressFamily::Unix, None, &unix()));
    assert!(!ingress.permits_listen(AddressFamily::Unix, &unix()));
}

#[test]
fn loopback_exposes_loopback_endpoints_only() {
    let ingress: HostIngress = HostIngress::Loopback;
    let (inet, inet6): (AddressFamily, AddressFamily) = (AddressFamily::Inet, AddressFamily::Inet6);
    // Sockets bound to a loopback address listen, and UDP sockets bind to a port of it.
    for (domain, local) in [
        (inet, ipv4(LOOPBACK, 8080)),
        (inet, ipv4([127, 1, 2, 3], 8080)),
        (inet6, ipv6(LOOPBACK6, 8080)),
    ] {
        assert!(ingress.permits_listen(domain, &local), "listen() on {local:?}");
        assert!(binds_udp(ingress, domain, &local), "bind() to {local:?}");
    }
    // Sockets bound to the wildcard address, to another address of the host, or to no address
    // (which listening binds to the wildcard address) do not listen.
    for (domain, local) in [
        (inet, ipv4(WILDCARD, 8080)),
        (inet, ipv4(LAN, 8080)),
        (inet, ipv4(WILDCARD, 0)),
        (inet6, ipv6(WILDCARD6, 8080)),
        (inet6, ipv6(MAPPED_LOOPBACK6, 8080)),
    ] {
        assert!(!ingress.permits_listen(domain, &local), "listen() on {local:?}");
    }
    // UDP sockets do not bind to a port of these addresses either, but bind to the ephemeral port
    // of any address.
    for (domain, local) in [
        (inet, ipv4(WILDCARD, 53)),
        (inet, ipv4(LAN, 53)),
        (inet6, ipv6(WILDCARD6, 53)),
        (inet6, ipv6(MAPPED_LOOPBACK6, 53)),
    ] {
        assert!(!binds_udp(ingress, domain, &local), "bind() to {local:?}");
    }
    assert!(binds_udp(ingress, inet, &ipv4(WILDCARD, 0)));
    assert!(binds_udp(ingress, inet6, &ipv6(WILDCARD6, 0)));
    // No Unix socket binds or listens.
    assert!(!ingress.permits_bind(AddressFamily::Unix, None, &unix()));
    assert!(!ingress.permits_listen(AddressFamily::Unix, &unix()));
}

#[test]
fn any_exposes_every_endpoint() {
    let ingress: HostIngress = HostIngress::Any;
    for (domain, local) in [
        (AddressFamily::Inet, ipv4(WILDCARD, 8080)),
        (AddressFamily::Inet, ipv4(LAN, 8080)),
        (AddressFamily::Inet6, ipv6(WILDCARD6, 8080)),
        (AddressFamily::Unix, unix()),
    ] {
        assert!(ingress.permits_listen(domain, &local), "listen() on {local:?}");
        assert!(binds_udp(ingress, domain, &local), "bind() to {local:?}");
    }
}

#[test]
fn sockets_without_ports_bind_under_every_policy() {
    for ingress in [HostIngress::Deny, HostIngress::Loopback, HostIngress::Any] {
        for local in [ipv4(WILDCARD, 0), ipv4(LAN, 0)] {
            assert!(ingress.permits_bind(AddressFamily::Inet, None, &local), "{ingress:?}");
        }
    }
}
