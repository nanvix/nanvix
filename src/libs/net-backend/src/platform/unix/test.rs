// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;

// ---- Boolean helpers ------------------------------------------------------------------------

/// Tests that `is_interrupted` returns true for `EINTR`.
#[test]
fn is_interrupted_true_for_eintr() {
    assert!(is_interrupted(libc::EINTR), "EINTR should be detected as interrupted");
}

/// Tests that `is_interrupted` returns false for zero.
#[test]
fn is_interrupted_false_for_zero() {
    assert!(!is_interrupted(0), "zero should not be interrupted");
}

/// Tests that `socket_failed` returns true for `INVALID_SOCKET` (-1).
#[test]
fn socket_failed_true_for_invalid() {
    assert!(socket_failed(INVALID_SOCKET), "INVALID_SOCKET should indicate failure");
}

/// Tests that `socket_failed` returns false for a valid fd.
#[test]
fn socket_failed_false_for_valid() {
    assert!(!socket_failed(3), "valid fd should not indicate failure");
}

// ---- Handle conversion ----------------------------------------------------------------------

/// Tests that `raw_to_i32` / `i32_to_raw` roundtrips on Unix.
#[test]
fn handle_conversion_roundtrip() {
    let original: i32 = 42;
    let raw: RawSocket = i32_to_raw(original);
    let back: i32 = raw_to_i32(raw);
    assert_eq!(back, original, "handle roundtrip should be identity");
}

// ---- Local host -----------------------------------------------------------------------------

/// Tests that the listing keeps unicast addresses only: no multicast group or broadcast address.
#[test]
fn multicast_and_broadcast_addresses_are_not_unicast() {
    let unicast = |addr: &str| is_unicast(addr.parse().expect("a valid address"));
    assert!(unicast("10.0.0.1") && !unicast("224.0.0.1") && !unicast("255.255.255.255"));
    assert!(unicast("::1") && unicast("fe80::1") && !unicast("ff02::1"));
}

/// Tests that the host notifies the changes of its addresses to a watch, which takes them without
/// blocking.
#[test]
fn address_watch_takes_changes_without_blocking() {
    let mut watch: AddressWatch = AddressWatch::new().expect("the host should watch its addresses");
    // An address may change meanwhile, so whether one did is not checked.
    let _: bool = watch.take();
}

/// Tests that the host delivers traffic to the loopback address and to the address from which it
/// sends to a remote destination to itself, and not traffic to a multicast destination, and that it
/// takes the protocol and the port of the traffic, which its routing rules may match.
#[test]
fn local_delivery_follows_the_routes_of_the_host() {
    let loopback: IpAddr = IpAddr::from([127, 0, 0, 1]);
    assert_eq!(delivers_locally(loopback, None), Ok(true));
    for transport in [Transport::Tcp, Transport::Udp] {
        assert_eq!(delivers_locally(loopback, Some((transport, 8080))), Ok(true));
    }
    // Connecting a UDP socket sends nothing: it only picks the route and the source address.
    let socket: ::std::net::UdpSocket =
        ::std::net::UdpSocket::bind("0.0.0.0:0").expect("the host should bind a UDP socket");
    if let (Ok(()), Ok(::std::net::SocketAddr::V4(source))) =
        (socket.connect("192.0.2.1:9"), socket.local_addr())
    {
        assert_eq!(delivers_locally(IpAddr::V4(*source.ip()), None), Ok(true), "{source}");
    }
    // Whatever the routes of the host are, the route of Linux to a multicast destination, if any,
    // has the multicast type, so it is not a local one. A unicast address may route locally on any
    // host, even one that no interface has (`ip route add local 192.0.2.1 dev lo`).
    assert_eq!(delivers_locally(IpAddr::from([224, 0, 0, 251]), None), Ok(false));
}

/// Tests that the host delivers traffic to `::1` to itself, for every transport, and not traffic to
/// an IPv6 multicast destination. The test does nothing on a host without IPv6.
#[test]
fn local_delivery_follows_the_ipv6_routes_of_the_host() {
    if ::std::net::UdpSocket::bind("[::1]:0").is_err() {
        eprintln!("skipping the test: the host has no IPv6 loopback address");
        return;
    }
    let multicast: IpAddr = "ff02::fb".parse().expect("a valid address");
    assert_eq!(delivers_locally(multicast, None), Ok(false));
    let loopback: IpAddr = IpAddr::V6(::std::net::Ipv6Addr::LOCALHOST);
    assert_eq!(delivers_locally(loopback, None), Ok(true));
    for transport in [Transport::Tcp, Transport::Udp] {
        assert_eq!(delivers_locally(loopback, Some((transport, 8080))), Ok(true));
    }
}
