// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use ::std::net::Ipv6Addr;
use ::windows_sys::Win32::Networking::WinSock::{
    IpDadStateDuplicate,
    IpDadStateInvalid,
    IpDadStateTentative,
    IN6_ADDR,
    IN6_ADDR_0,
    IN_ADDR,
    IN_ADDR_0,
    NL_DAD_STATE,
    SOCKADDR_IN,
    SOCKADDR_IN6,
};

// ---- Boolean helpers ------------------------------------------------------------------------

/// Tests that `is_interrupted` returns true for `WSAEINTR`.
#[test]
fn is_interrupted_true_for_wsaeintr() {
    assert!(is_interrupted(winsock::WSAEINTR), "WSAEINTR should be detected as interrupted");
}

/// Tests that `is_interrupted` returns false for zero.
#[test]
fn is_interrupted_false_for_zero() {
    assert!(!is_interrupted(0), "zero should not be interrupted");
}

/// Tests that `socket_failed` returns true for `INVALID_SOCKET`.
#[test]
fn socket_failed_true_for_invalid() {
    assert!(socket_failed(INVALID_SOCKET), "INVALID_SOCKET should indicate failure");
}

/// Tests that `socket_failed` returns false for a valid handle.
#[test]
fn socket_failed_false_for_valid() {
    assert!(!socket_failed(3), "valid handle should not indicate failure");
}

// ---- Handle conversion ----------------------------------------------------------------------

/// Tests that `raw_to_i32` / `i32_to_raw` roundtrips on Windows.
#[test]
fn handle_conversion_roundtrip() {
    let original: i32 = 42;
    let raw: RawSocket = i32_to_raw(original);
    let back: i32 = raw_to_i32(raw);
    assert_eq!(back, original, "handle roundtrip should be identity");
}

// ---- Interface addresses --------------------------------------------------------------------

/// Returns a row of the table of unicast addresses for the IPv4 address `octets`, in the duplicate
/// address detection state `state`.
fn address_row(octets: [u8; 4], state: NL_DAD_STATE) -> MIB_UNICASTIPADDRESS_ROW {
    let address: SOCKADDR_IN = SOCKADDR_IN {
        sin_family: WINSOCK_AF_INET,
        sin_addr: IN_ADDR {
            S_un: IN_ADDR_0 {
                S_addr: u32::from_ne_bytes(octets),
            },
        },
        ..Default::default()
    };
    MIB_UNICASTIPADDRESS_ROW {
        Address: SOCKADDR_INET { Ipv4: address },
        DadState: state,
        ..Default::default()
    }
}

/// Tests that only the addresses that the host uses lead to it: not a tentative address, which it
/// does not use yet, nor a duplicate one, which another host owns, nor an invalid one.
#[test]
fn owned_addresses_exclude_unconfirmed_ones() {
    let rows: [MIB_UNICASTIPADDRESS_ROW; 5] = [
        address_row([10, 0, 0, 1], IpDadStatePreferred),
        address_row([10, 0, 0, 2], IpDadStateTentative),
        address_row([10, 0, 0, 3], IpDadStateDuplicate),
        address_row([10, 0, 0, 4], IpDadStateDeprecated),
        address_row([10, 0, 0, 5], IpDadStateInvalid),
    ];
    let owned: [IpAddr; 2] = [IpAddr::from([10, 0, 0, 1]), IpAddr::from([10, 0, 0, 4])];
    assert_eq!(owned_addresses(&rows), owned);
}

/// Returns a row of the table of unicast addresses for the IPv6 address `octets`, in the duplicate
/// address detection state `state`.
fn ipv6_address_row(octets: [u8; 16], state: NL_DAD_STATE) -> MIB_UNICASTIPADDRESS_ROW {
    let address: SOCKADDR_IN6 = SOCKADDR_IN6 {
        sin6_family: WINSOCK_AF_INET6,
        sin6_addr: IN6_ADDR {
            u: IN6_ADDR_0 { Byte: octets },
        },
        ..Default::default()
    };
    MIB_UNICASTIPADDRESS_ROW {
        Address: SOCKADDR_INET { Ipv6: address },
        DadState: state,
        ..Default::default()
    }
}

/// Tests that the IPv6 addresses that the host uses lead to it along with the IPv4 ones, which
/// duplicate address detection confirms in the same way.
#[test]
fn owned_addresses_include_ipv6_ones() {
    let loopback: Ipv6Addr = Ipv6Addr::LOCALHOST;
    let link_local: Ipv6Addr = "fe80::1".parse().expect("a valid address");
    let tentative: Ipv6Addr = "fe80::2".parse().expect("a valid address");
    let rows: [MIB_UNICASTIPADDRESS_ROW; 4] = [
        ipv6_address_row(loopback.octets(), IpDadStatePreferred),
        address_row([10, 0, 0, 1], IpDadStatePreferred),
        ipv6_address_row(link_local.octets(), IpDadStateDeprecated),
        ipv6_address_row(tentative.octets(), IpDadStateTentative),
    ];
    let owned: [IpAddr; 3] = [
        IpAddr::V6(loopback),
        IpAddr::from([10, 0, 0, 1]),
        IpAddr::V6(link_local),
    ];
    assert_eq!(owned_addresses(&rows), owned);
}

/// Tests that the host registers the callback of a watch of its addresses, which takes the changes
/// without waiting, and that dropping the watch cancels the registration.
#[test]
fn address_watch_registers_its_callback() {
    let mut watch: AddressWatch = AddressWatch::new().expect("the host should watch its addresses");
    // An address may change meanwhile, so whether one did is not checked.
    let _: bool = watch.take();
    drop(watch);
}
