// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use crate::{
    netinet::in_::{
        Ipv4Addr,
        Ipv6Addr,
    },
    sys::socket::sockaddr,
};

//==================================================================================================
// Helpers
//==================================================================================================

/// Returns a complete IPv6 socket address, with every field set.
fn ipv6() -> sockaddr_in6 {
    sockaddr_in6 {
        sin6_len: mem::size_of::<sockaddr_in6>() as u8,
        sin6_family: AF_INET6 as sa_family_t,
        sin6_port: 8080u16.to_be(),
        sin6_flowinfo: 0x000a_bcdeu32.to_be(),
        sin6_addr: in6_addr {
            s6_addr: [
                0x20, 0x01, 0x0d, 0xb8, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12,
            ],
        },
        sin6_scope_id: 0x0102_0304,
    }
}

/// Returns the bytes of the complete IPv6 socket address that follow its length and its family.
fn ipv6_data() -> [u8; SocketAddress::SIZE - HEADER_SIZE] {
    let [_, _, data @ ..] = SocketAddress::from(&ipv6()).to_bytes();
    data
}

/// Returns the encoded socket address with the length `len`, the family `family`, and zeros.
fn encoded(len: u8, family: c_int) -> [u8; SocketAddress::SIZE] {
    let mut bytes: [u8; SocketAddress::SIZE] = [0; SocketAddress::SIZE];
    bytes[0] = len;
    bytes[1] = family as u8;
    bytes
}

/// Returns the error code that `error` maps to.
fn code(error: SocketAddressError) -> ErrorCode {
    Error::from(error).code
}

//==================================================================================================
// Unit Tests
//==================================================================================================

/// Tests that a complete IPv6 socket address fits, and that its encoding is the image of a Nanvix
/// `sockaddr_in6`, with the scope identifier in little-endian byte order.
#[test]
fn ipv6_encoding_is_the_image_of_sockaddr_in6() {
    assert_eq!(SocketAddress::SIZE, 28, "a complete IPv6 socket address should fit");

    let bytes: [u8; SocketAddress::SIZE] = SocketAddress::from(&ipv6()).to_bytes();
    assert_eq!(bytes[..2], [28, AF_INET6 as u8], "the length and the family should lead");
    assert_eq!(bytes[2..4], 8080u16.to_be_bytes(), "the port should be in network byte order");
    assert_eq!(bytes[4..8], 0x000a_bcdeu32.to_be_bytes(), "the flow information should follow");
    assert_eq!(bytes[8..24], ipv6().sin6_addr.s6_addr, "the address bytes should follow");
    assert_eq!(bytes[24..], 0x0102_0304u32.to_le_bytes(), "the scope identifier should end it");
}

/// Tests that a complete IPv6 socket address round-trips through its encoding without truncation.
#[test]
fn ipv6_round_trips_without_truncation() {
    let address: SocketAddress = SocketAddress::from(&ipv6());
    let decoded: SocketAddress =
        SocketAddress::try_from_bytes(address.to_bytes()).expect("the address should decode");
    assert_eq!(decoded, address, "the address should round trip");
    assert_eq!(decoded.length(), mem::size_of::<sockaddr_in6>(), "the length should be kept");

    let addr: sockaddr_in6 = sockaddr_in6::try_from(&decoded).expect("the address is IPv6");
    let expected: sockaddr_in6 = ipv6();
    assert_eq!(addr.sin6_len, expected.sin6_len, "the length should round trip");
    assert_eq!(addr.sin6_family, expected.sin6_family, "the family should round trip");
    assert_eq!(addr.sin6_port, expected.sin6_port, "the port should round trip");
    assert_eq!(addr.sin6_flowinfo, expected.sin6_flowinfo, "the flow should round trip");
    assert_eq!(addr.sin6_addr.s6_addr, expected.sin6_addr.s6_addr, "the address should round trip");
    assert_eq!(addr.sin6_scope_id, expected.sin6_scope_id, "the scope should round trip");
}

/// Tests that an IPv4 address keeps the encoding of the generic `sockaddr` that messages carried
/// before, and round-trips.
#[test]
fn ipv4_keeps_its_encoding_and_round_trips() {
    let addr: SocketAddr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new([192, 168, 1, 1]), 80));
    let address: SocketAddress = SocketAddress::try_from(&addr).expect("the address should encode");
    let legacy: sockaddr = sockaddr::try_from(&addr).expect("the address should fit");

    let bytes: [u8; SocketAddress::SIZE] = address.to_bytes();
    assert_eq!(bytes[..2], [legacy.sa_len, legacy.sa_family], "the header should be unchanged");
    assert_eq!(bytes[HEADER_SIZE..16], legacy.sa_data, "the address bytes should be unchanged");
    assert!(bytes[16..].iter().all(|byte| *byte == 0), "zeros should follow the address");

    let decoded: SocketAddress =
        SocketAddress::try_from_bytes(bytes).expect("the address should decode");
    assert_eq!(SocketAddr::try_from(&decoded).ok(), Some(addr), "the address should round trip");
}

/// Tests that a Unix address keeps the encoding of the generic `sockaddr` that messages carried
/// before, and that named and unnamed Unix addresses round-trip.
#[test]
fn unix_keeps_its_encoding_and_round_trips() {
    let addr: SocketAddr = SocketAddr::Unix(SocketAddrUnix::new("/tmp/socket"));
    let address: SocketAddress = SocketAddress::try_from(&addr).expect("the address should encode");
    let legacy: sockaddr = sockaddr::try_from(&addr).expect("the address should fit");

    let bytes: [u8; SocketAddress::SIZE] = address.to_bytes();
    assert_eq!(bytes[..2], [legacy.sa_len, legacy.sa_family], "the header should be unchanged");
    assert_eq!(bytes[HEADER_SIZE..16], legacy.sa_data, "the path should be unchanged");
    let decoded: SocketAddress =
        SocketAddress::try_from_bytes(bytes).expect("the address should decode");
    assert_eq!(SocketAddr::try_from(&decoded).ok(), Some(addr), "the address should round trip");

    let unnamed: SocketAddress =
        SocketAddress::new(AF_UNIX as sa_family_t, &[]).expect("an unnamed address is valid");
    assert_eq!(unnamed.length(), HEADER_SIZE, "an unnamed address has no path");
    assert_eq!(
        SocketAddr::try_from(&unnamed).ok(),
        Some(SocketAddr::Unix(SocketAddrUnix::new(""))),
        "an unnamed address should have an empty path"
    );
}

/// Tests that a Unix path too long for `sockaddr_un` is rejected instead of truncated.
#[test]
fn unix_path_too_long_is_rejected() {
    let addr: SocketAddr = SocketAddr::Unix(SocketAddrUnix::new("/tmp/socket.long"));
    let error: Error = SocketAddress::try_from(&addr).expect_err("the path should not fit");
    assert_eq!(error.code, ErrorCode::NameTooLong);
}

/// Tests that a Unix address keeps its length through `sockaddr_un`: an unnamed or short address
/// does not take the bytes past its length, and a `sockaddr_un` whose length is not valid is
/// rejected.
#[test]
fn unix_keeps_its_length_through_sockaddr_un() {
    let full: [u8; SUNPATHLEN] = [b'a'; SUNPATHLEN];
    for path in [&b""[..], &b"ab"[..], &full[..]] {
        let address: SocketAddress =
            SocketAddress::new(AF_UNIX as sa_family_t, path).expect("the address is valid");
        let mut addr: sockaddr_un = sockaddr_un::try_from(&address).expect("the address is Unix");
        assert_eq!(usize::from(addr.sun_len), address.length(), "the length should be kept");
        // A byte past the length is not part of the address.
        if let Some(c) = addr.sun_path.get_mut(path.len()) {
            *c = b'x' as c_char;
        }
        let decoded: Result<SocketAddress, SocketAddressError> = SocketAddress::try_from(&addr);
        assert_eq!(decoded, Ok(address), "a path of {} bytes should round trip", path.len());
    }

    let address: SocketAddress =
        SocketAddress::new(AF_UNIX as sa_family_t, b"ab").expect("the address is valid");
    let mut addr: sockaddr_un = sockaddr_un::try_from(&address).expect("the address is Unix");
    for len in [0, 1, mem::size_of::<sockaddr_un>() as u8 + 1] {
        addr.sun_len = len;
        let expected: SocketAddressError = SocketAddressError::InvalidLength {
            family: AF_UNIX as sa_family_t,
            length: usize::from(len),
        };
        assert_eq!(SocketAddress::try_from(&addr), Err(expected), "length {len}");
    }
}

/// Tests that an empty encoding decodes to the unspecified address, which the guest does not
/// interpret.
#[test]
fn unspecified_address_decodes_but_is_not_interpreted() {
    let decoded: SocketAddress =
        SocketAddress::try_from_bytes(encoded(0, AF_UNSPEC)).expect("the address should decode");
    assert_eq!(decoded, SocketAddress::UNSPECIFIED);
    assert!(decoded.data().is_empty(), "the unspecified address has no bytes");
    let error: Error = SocketAddr::try_from(&decoded).expect_err("it names no socket");
    assert_eq!(error.code, ErrorCode::AddressFamilyNotSupported);
}

/// Tests that the guest interprets an IPv6 address with every field, and that the address
/// round-trips through its interpretation.
#[test]
fn ipv6_is_interpreted_with_every_field() {
    let address: SocketAddress = SocketAddress::from(&ipv6());
    let addr: SocketAddr = SocketAddr::try_from(&address).expect("IPv6 should be interpreted");
    let expected: SocketAddrV6 =
        SocketAddrV6::new(Ipv6Addr::new(ipv6().sin6_addr.s6_addr), 8080, 0x000a_bcde, 0x0102_0304);
    assert_eq!(addr, SocketAddr::V6(expected), "every field should be interpreted");
    assert_eq!(SocketAddress::try_from(&addr).ok(), Some(address), "the address should round trip");
}

/// Tests that an address does not convert to the structure of another family.
#[test]
fn addresses_do_not_convert_to_other_families() {
    let address: SocketAddress = SocketAddress::from(&ipv6());
    let unsupported: SocketAddressError =
        SocketAddressError::UnsupportedFamily(AF_INET6 as sa_family_t);
    assert_eq!(sockaddr_in::try_from(&address).err(), Some(unsupported));
    assert_eq!(sockaddr_un::try_from(&address).err(), Some(unsupported));
}

/// Tests that encodings whose length is short, oversized, or otherwise not valid for their family
/// are rejected with `EINVAL`, and that unsupported families are rejected with `EAFNOSUPPORT`.
#[test]
fn malformed_encodings_are_rejected() {
    let invalid_lengths: [(u8, c_int); 9] = [
        (2, AF_UNSPEC),
        (0, AF_INET),
        (15, AF_INET),
        (17, AF_INET),
        (27, AF_INET6),
        (29, AF_INET6),
        (1, AF_UNIX),
        (17, AF_UNIX),
        (u8::MAX, AF_UNIX),
    ];
    for (len, family) in invalid_lengths {
        let error: SocketAddressError = SocketAddress::try_from_bytes(encoded(len, family))
            .expect_err("the length should be rejected");
        let expected: SocketAddressError = SocketAddressError::InvalidLength {
            family: family as sa_family_t,
            length: usize::from(len),
        };
        assert_eq!(error, expected, "length {len} of family {family}");
        assert_eq!(code(error), ErrorCode::InvalidArgument, "length {len} of family {family}");
    }

    for family in [3, AF_INET6 + 1, 0xff] {
        let error: SocketAddressError = SocketAddress::try_from_bytes(encoded(16, family))
            .expect_err("the family should be rejected");
        assert_eq!(error, SocketAddressError::UnsupportedFamily(family as sa_family_t));
        assert_eq!(code(error), ErrorCode::AddressFamilyNotSupported, "family {family}");
    }
}

/// Tests that a decoded address ignores the bytes past its length, so that it holds zeros there.
#[test]
fn bytes_past_the_length_are_ignored() {
    let mut bytes: [u8; SocketAddress::SIZE] = [0xff; SocketAddress::SIZE];
    bytes[0] = 4;
    bytes[1] = AF_UNIX as u8;
    let decoded: SocketAddress =
        SocketAddress::try_from_bytes(bytes).expect("the address should decode");
    assert_eq!(decoded.data(), [0xff, 0xff], "the path should be kept");
    assert_eq!(decoded.to_bytes()[4..], [0; SocketAddress::SIZE - 4], "zeros should follow it");
}

/// Tests that an address built from its bytes must have a length that is valid for its family.
#[test]
fn new_checks_the_length() {
    let address: SocketAddress = SocketAddress::new(AF_INET6 as sa_family_t, &ipv6_data())
        .expect("a complete IPv6 address is valid");
    assert_eq!(address, SocketAddress::from(&ipv6()), "the address should match its image");

    let path: [u8; SUNPATHLEN + 1] = [b'a'; SUNPATHLEN + 1];
    let too_long: SocketAddressError = SocketAddressError::InvalidLength {
        family: AF_UNIX as sa_family_t,
        length: HEADER_SIZE + path.len(),
    };
    assert_eq!(SocketAddress::new(AF_UNIX as sa_family_t, &path), Err(too_long));
    let too_short: SocketAddressError = SocketAddressError::InvalidLength {
        family: AF_INET as sa_family_t,
        length: HEADER_SIZE + 4,
    };
    assert_eq!(SocketAddress::new(AF_INET as sa_family_t, &[0; 4]), Err(too_short));
}

/// Tests that an address of any family, the unspecified one included, can be rebuilt from its
/// family and its bytes, and that the unspecified address has no bytes.
#[test]
fn new_rebuilds_addresses_from_their_bytes() {
    let addresses: [SocketAddress; 3] = [
        SocketAddress::UNSPECIFIED,
        SocketAddress::from(&ipv6()),
        SocketAddress::new(AF_UNIX as sa_family_t, b"ab").expect("the address is valid"),
    ];
    for address in addresses {
        let rebuilt: Result<SocketAddress, SocketAddressError> =
            SocketAddress::new(address.family(), address.data());
        assert_eq!(rebuilt, Ok(address), "the address should be rebuilt");
    }

    let not_empty: SocketAddressError = SocketAddressError::InvalidLength {
        family: AF_UNSPEC as sa_family_t,
        length: HEADER_SIZE + 1,
    };
    assert_eq!(SocketAddress::new(AF_UNSPEC as sa_family_t, &[0]), Err(not_empty));
}
