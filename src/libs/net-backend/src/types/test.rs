// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use crate::platform::{
    AF_INET,
    AF_INET6,
    AF_UNIX,
    IPPROTO_IP,
    IPPROTO_TCP,
    IPPROTO_UDP,
    SHUT_RD,
    SHUT_RDWR,
    SHUT_WR,
    SOCK_DGRAM,
    SOCK_RAW,
    SOCK_SEQPACKET,
    SOCK_STREAM,
};
use ::sysapi::netinet_in::message_flags::{
    MSG_OOB,
    MSG_PEEK,
};

// ---- LibcSocketDomain -----------------------------------------------------------------------

/// Tests that `AddressFamily::Inet` maps to the platform `AF_INET` constant.
#[test]
fn try_from_nanvix_inet_domain() {
    let domain: LibcSocketDomain = LibcSocketDomain::try_from_nanvix(AddressFamily::Inet)
        .expect("Inet domain conversion should succeed");
    assert_eq!(domain.inner() as i32, AF_INET, "Inet should map to AF_INET");
}

/// Tests that `AddressFamily::Inet6` maps to the platform `AF_INET6` constant.
#[test]
fn try_from_nanvix_inet6_domain() {
    let domain: LibcSocketDomain = LibcSocketDomain::try_from_nanvix(AddressFamily::Inet6)
        .expect("Inet6 domain conversion should succeed");
    assert_eq!(domain.inner() as i32, AF_INET6, "Inet6 should map to AF_INET6");
}

/// Tests that `AddressFamily::Unix` maps to the platform `AF_UNIX` constant.
#[test]
fn try_from_nanvix_unix_domain() {
    let domain: LibcSocketDomain = LibcSocketDomain::try_from_nanvix(AddressFamily::Unix)
        .expect("Unix domain conversion should succeed");
    assert_eq!(domain.inner() as i32, AF_UNIX, "Unix should map to AF_UNIX");
}

/// Tests that `AddressFamily::Unspec` is rejected with `InvalidArgument`.
#[test]
fn try_from_nanvix_unspec_domain_rejected() {
    let result: Result<LibcSocketDomain, _> =
        LibcSocketDomain::try_from_nanvix(AddressFamily::Unspec);
    assert!(result.is_err(), "Unspec should be rejected");
}

// ---- LibcSocketType -------------------------------------------------------------------------

/// Tests that `SocketType::Stream` maps to `SOCK_STREAM`.
#[test]
fn from_nanvix_stream_type() {
    let typ: LibcSocketType = LibcSocketType::from_nanvix(SocketType::Stream);
    assert_eq!(typ.inner(), SOCK_STREAM, "Stream should map to SOCK_STREAM");
}

/// Tests that `SocketType::Datagram` maps to `SOCK_DGRAM`.
#[test]
fn from_nanvix_datagram_type() {
    let typ: LibcSocketType = LibcSocketType::from_nanvix(SocketType::Datagram);
    assert_eq!(typ.inner(), SOCK_DGRAM, "Datagram should map to SOCK_DGRAM");
}

/// Tests that `SocketType::Raw` maps to `SOCK_RAW`.
#[test]
fn from_nanvix_raw_type() {
    let typ: LibcSocketType = LibcSocketType::from_nanvix(SocketType::Raw);
    assert_eq!(typ.inner(), SOCK_RAW, "Raw should map to SOCK_RAW");
}

/// Tests that `SocketType::SeqPacket` maps to `SOCK_SEQPACKET`.
#[test]
fn from_nanvix_seqpacket_type() {
    let typ: LibcSocketType = LibcSocketType::from_nanvix(SocketType::SeqPacket);
    assert_eq!(typ.inner(), SOCK_SEQPACKET, "SeqPacket should map to SOCK_SEQPACKET");
}

// ---- LibcSocketProtocol ---------------------------------------------------------------------

/// Tests that `Protocol::Ip` maps to `IPPROTO_IP`.
#[test]
fn from_nanvix_ip_protocol() {
    let proto: LibcSocketProtocol = LibcSocketProtocol::from_nanvix(Protocol::Ip);
    assert_eq!(proto.inner(), IPPROTO_IP, "Ip should map to IPPROTO_IP");
}

/// Tests that `Protocol::Tcp` maps to `IPPROTO_TCP`.
#[test]
fn from_nanvix_tcp_protocol() {
    let proto: LibcSocketProtocol = LibcSocketProtocol::from_nanvix(Protocol::Tcp);
    assert_eq!(proto.inner(), IPPROTO_TCP, "Tcp should map to IPPROTO_TCP");
}

/// Tests that `Protocol::Udp` maps to `IPPROTO_UDP`.
#[test]
fn from_nanvix_udp_protocol() {
    let proto: LibcSocketProtocol = LibcSocketProtocol::from_nanvix(Protocol::Udp);
    assert_eq!(proto.inner(), IPPROTO_UDP, "Udp should map to IPPROTO_UDP");
}

// ---- LibcSocketAddress ----------------------------------------------------------------------

/// Returns a complete IPv6 socket address, with every field set.
fn ipv6() -> SocketAddress {
    SocketAddress::from(&sockaddr_in6 {
        sin6_len: mem::size_of::<sockaddr_in6>() as u8,
        sin6_family: socket_address_family::AF_INET6 as sa_family_t,
        sin6_port: 8080u16.to_be(),
        sin6_flowinfo: 0x000a_bcdeu32.to_be(),
        sin6_addr: in6_addr {
            s6_addr: [
                0x20, 0x01, 0x0d, 0xb8, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12,
            ],
        },
        sin6_scope_id: 7,
    })
}

/// Returns the address that the host gets for `address`, and the address that the guest gets back
/// from the host for it.
fn round_trip(address: &SocketAddress) -> (LibcSocketAddress, SocketAddress) {
    let host: LibcSocketAddress =
        LibcSocketAddress::try_from(address).expect("the address should convert to the host");
    let guest: SocketAddress =
        SocketAddress::try_from(&host).expect("the address should convert back to the guest");
    (host, guest)
}

/// Tests that an IPv4 address reaches the host as a `sockaddr_in` of the host, with its family,
/// port, and address, and returns unchanged.
#[test]
fn ipv4_address_converts_to_host_and_back() {
    let address: SocketAddress = crate::test::loopback(80);
    let (host, guest): (LibcSocketAddress, SocketAddress) = round_trip(&address);
    assert_eq!(host.length() as usize, mem::size_of::<SockaddrIn>(), "the host length");
    let addr: SockaddrIn = host.load();
    assert_eq!(i32::from(addr.sin_family), AF_INET, "the host family");
    assert_eq!(addr.sin_port, 80u16.to_be(), "the port");
    assert_eq!(addr.sin_addr.s_addr.to_ne_bytes(), [127, 0, 0, 1], "the address");
    assert_eq!(guest, address, "the address should round trip");
}

/// Tests that a complete IPv6 address reaches the host as a `sockaddr_in6` of the host, with its
/// family, port, address bytes, flow information, scope identifier, and length, and returns
/// unchanged.
#[test]
fn ipv6_address_converts_to_host_and_back() {
    let address: SocketAddress = ipv6();
    let (host, guest): (LibcSocketAddress, SocketAddress) = round_trip(&address);
    assert_eq!(host.length() as usize, mem::size_of::<SockaddrIn6>(), "the host length");
    let addr: SockaddrIn6 = host.load();
    assert_eq!(i32::from(addr.sin6_family), AF_INET6, "the host family");
    assert_eq!(addr.sin6_port, 8080u16.to_be(), "the port");
    assert_eq!(addr.sin6_flowinfo, 0x000a_bcdeu32.to_be(), "the flow information");
    assert_eq!(addr.sin6_addr.s6_addr[..4], [0x20, 0x01, 0x0d, 0xb8], "the address");
    assert_eq!(addr.sin6_scope_id, 7, "the scope identifier");
    assert_eq!(guest, address, "the address should round trip");
    assert_eq!(guest.length(), mem::size_of::<sockaddr_in6>(), "the length should round trip");
}

/// Tests that a Unix address reaches the host as a `sockaddr_un` of the host with its actual
/// length, and returns unchanged.
#[test]
fn unix_address_converts_to_host_and_back() {
    let path: &[u8] = b"bin/n/socket";
    let address: SocketAddress =
        SocketAddress::new(socket_address_family::AF_UNIX as sa_family_t, path)
            .expect("the address should encode");
    let (host, guest): (LibcSocketAddress, SocketAddress) = round_trip(&address);
    let offset: usize = mem::offset_of!(SockaddrUn, sun_path);
    assert_eq!(host.length() as usize, offset + path.len(), "the host length");
    let addr: SockaddrUn = host.load();
    assert_eq!(i32::from(addr.sun_family), AF_UNIX, "the host family");
    let host_path: Vec<u8> = addr.sun_path.iter().map(|c| *c as u8).collect();
    assert_eq!(host_path[..path.len()], *path, "the path");
    assert_eq!(host_path[path.len()], 0, "the path should end");
    assert_eq!(guest, address, "the address should round trip");
}

/// Tests that the guest gets the unspecified address when the host reports no address.
#[test]
fn missing_host_address_converts_to_unspecified() {
    let mut empty: LibcSocketAddress = LibcSocketAddress::empty();
    let unspecified: SocketAddress = SocketAddress::try_from(&empty).expect("it should convert");
    assert_eq!(unspecified, SocketAddress::UNSPECIFIED, "an unspecified family names no address");

    *empty.length_mut() = 0;
    let unspecified: SocketAddress = SocketAddress::try_from(&empty).expect("it should convert");
    assert_eq!(unspecified, SocketAddress::UNSPECIFIED, "no length names no address");
}

/// Tests that a host address too short for its family, or of an unsupported family, fails to
/// convert.
#[test]
fn malformed_host_addresses_do_not_convert() {
    let address: SocketAddress = ipv6();
    let (mut host, _): (LibcSocketAddress, SocketAddress) = round_trip(&address);
    *host.length_mut() -= 1;
    let error: Error = SocketAddress::try_from(&host).expect_err("a short address is malformed");
    assert_eq!(error.code, ErrorCode::InvalidArgument);

    // SAFETY: the address is plain data.
    let mut unsupported: SockaddrIn = unsafe { mem::zeroed() };
    unsupported.sin_family = 0x7f;
    let host: LibcSocketAddress =
        LibcSocketAddress::store(unsupported, mem::size_of_val(&unsupported));
    let error: Error = SocketAddress::try_from(&host).expect_err("the family is not supported");
    assert_eq!(error.code, ErrorCode::AddressFamilyNotSupported);
}

/// Tests that the guest gets a host Unix path longer than a Nanvix Unix address holds truncated, as
/// a call truncates an address longer than the buffer of the caller.
#[test]
fn long_host_unix_path_is_truncated() {
    // SAFETY: the address is plain data, in which zeros are an empty path.
    let mut addr: SockaddrUn = unsafe { mem::zeroed() };
    addr.sun_family = AF_UNIX as SaFamilyT;
    let path: &[u8] = b"/tmp/a/path/longer/than/sun_path";
    for (c, byte) in addr.sun_path.iter_mut().zip(path) {
        *c = *byte as libc::c_char;
    }
    let length: usize = mem::offset_of!(SockaddrUn, sun_path) + path.len() + 1;
    let host: LibcSocketAddress = LibcSocketAddress::store(addr, length);
    let guest: SocketAddress = SocketAddress::try_from(&host).expect("the address should convert");
    assert_eq!(guest.data(), &path[..SUNPATHLEN], "the path should be truncated");
}

// ---- LibcShutdownReason ---------------------------------------------------------------------

/// Tests that `Shutdown::Read` maps to `SHUT_RD`.
#[test]
fn shutdown_read_maps_to_shut_rd() {
    let reason: LibcShutdownReason = LibcShutdownReason::from(Shutdown::Read);
    assert_eq!(reason.inner(), SHUT_RD, "Read should map to SHUT_RD");
}

/// Tests that `Shutdown::Write` maps to `SHUT_WR`.
#[test]
fn shutdown_write_maps_to_shut_wr() {
    let reason: LibcShutdownReason = LibcShutdownReason::from(Shutdown::Write);
    assert_eq!(reason.inner(), SHUT_WR, "Write should map to SHUT_WR");
}

/// Tests that `Shutdown::ReadWrite` maps to `SHUT_RDWR`.
#[test]
fn shutdown_readwrite_maps_to_shut_rdwr() {
    let reason: LibcShutdownReason = LibcShutdownReason::from(Shutdown::ReadWrite);
    assert_eq!(reason.inner(), SHUT_RDWR, "ReadWrite should map to SHUT_RDWR");
}

// ---- LibcMessageFlags -----------------------------------------------------------------------

/// Tests that zero flags convert to zero platform flags.
#[test]
fn message_flags_zero() {
    let flags: LibcMessageFlags =
        LibcMessageFlags::try_from_nanvix(0).expect("zero flags should succeed");
    assert_eq!(flags.inner(), 0, "zero input should produce zero output");
}

/// Tests that `MSG_PEEK` converts to the platform equivalent.
#[test]
fn message_flags_peek() {
    let flags: LibcMessageFlags =
        LibcMessageFlags::try_from_nanvix(MSG_PEEK).expect("MSG_PEEK should succeed");
    assert_ne!(flags.inner(), 0, "MSG_PEEK should produce a non-zero flag");
}

/// Tests that combined `MSG_PEEK | MSG_OOB` converts successfully.
#[test]
fn message_flags_combined() {
    let input: i32 = MSG_PEEK | MSG_OOB;
    let flags: LibcMessageFlags =
        LibcMessageFlags::try_from_nanvix(input).expect("combined flags should succeed");
    assert_ne!(flags.inner(), 0, "combined flags should produce non-zero output");
}

/// Tests that an unrecognized flag bit is rejected.
#[test]
fn message_flags_unknown_rejected() {
    let result: Result<LibcMessageFlags, _> = LibcMessageFlags::try_from_nanvix(0x4000_0000);
    assert!(result.is_err(), "unknown flag bits should be rejected");
}
