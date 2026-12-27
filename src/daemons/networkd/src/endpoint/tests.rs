// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;

//==================================================================================================
// Unit Tests
//==================================================================================================

/// Tests that the default protocol of an Internet socket resolves to the protocol of its type, and
/// that any other protocol is kept.
#[test]
fn info_resolves_default_protocol() {
    let cases: [(AddressFamily, SocketType, Protocol, Protocol); 6] = [
        (AddressFamily::Inet, SocketType::Stream, Protocol::Ip, Protocol::Tcp),
        (AddressFamily::Inet, SocketType::Datagram, Protocol::Ip, Protocol::Udp),
        (AddressFamily::Inet6, SocketType::Stream, Protocol::Ip, Protocol::Tcp),
        (AddressFamily::Inet, SocketType::Datagram, Protocol::Udp, Protocol::Udp),
        (AddressFamily::Inet, SocketType::Raw, Protocol::Ip, Protocol::Ip),
        (AddressFamily::Unix, SocketType::Stream, Protocol::Ip, Protocol::Ip),
    ];
    for (domain, typ, protocol, effective) in cases {
        assert_eq!(
            EndpointInfo::new(domain, typ, protocol),
            EndpointInfo {
                domain,
                typ,
                protocol: effective,
                reuse_address: false,
                linger: [0, 0],
                receive_timeout: [0, 0],
                send_timeout: [0, 0],
            },
            "{domain:?}/{typ:?}/{protocol:?} should use protocol {effective:?}"
        );
    }
}
