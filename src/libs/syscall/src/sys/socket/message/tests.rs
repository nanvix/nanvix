// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use crate::{
    netinet::in_::{
        Ipv4Addr,
        Protocol,
        SocketAddrV4,
    },
    sys::{
        socket::{
            AddressFamily,
            Shutdown,
            SocketAddr,
            SocketAddress,
            SocketType,
        },
        un::SocketAddrUnix,
    },
    SystemCallMessage,
};
use ::alloc::vec::Vec;
use ::sys::{
    ipc::Message,
    pm::ThreadIdentifier,
};
use ::sysapi::sys_socket::{
    sa_family_t,
    socket_address_family::AF_INET6,
    socket_shutdown_how::SHUT_RDWR,
};

//==================================================================================================
// Helpers
//==================================================================================================

/// Value that no enum field of a socket request encodes.
const INVALID: c_int = 0x7f7f_7f7f;

/// Thread that builds the requests of the tests.
const TID: i32 = 7;

/// Decoded domain, type, and protocol of a socket creation request.
type SocketArguments =
    (Result<AddressFamily, ErrorCode>, Result<SocketType, ErrorCode>, Result<Protocol, ErrorCode>);

/// Returns the payload of the system call message that `message` carries.
fn payload_of(message: Message) -> [u8; SystemCallMessage::PAYLOAD_SIZE] {
    SystemCallMessage::try_from_bytes(message.payload)
        .expect("a built request should carry a valid system call message")
        .payload
}

/// Returns a payload that starts with `fields` and is zero-filled otherwise.
fn payload(fields: &[u8]) -> [u8; SystemCallMessage::PAYLOAD_SIZE] {
    let mut payload: [u8; SystemCallMessage::PAYLOAD_SIZE] = [0; SystemCallMessage::PAYLOAD_SIZE];
    payload[..fields.len()].copy_from_slice(fields);
    payload
}

/// Encodes the domain, type, and protocol of a socket creation request, as laid out on the wire.
fn socket_fields(domain: c_int, typ: c_int, protocol: c_int) -> Vec<u8> {
    [domain, typ, protocol]
        .iter()
        .flat_map(|field| field.to_ne_bytes())
        .collect()
}

/// Decodes `payload` as a [`CreateSocketRequest`].
fn decode_socket(payload: [u8; SystemCallMessage::PAYLOAD_SIZE]) -> SocketArguments {
    let request: CreateSocketRequest = CreateSocketRequest::from_bytes(payload);
    (
        request.domain().map_err(|error| error.code),
        request.typ().map_err(|error| error.code),
        request.protocol().map_err(|error| error.code),
    )
}

/// Decodes `payload` as a [`CreateSocketPairRequest`].
fn decode_socketpair(payload: [u8; SystemCallMessage::PAYLOAD_SIZE]) -> SocketArguments {
    let request: CreateSocketPairRequest = CreateSocketPairRequest::from_bytes(payload);
    (
        request.domain().map_err(|error| error.code),
        request.typ().map_err(|error| error.code),
        request.protocol().map_err(|error| error.code),
    )
}

//==================================================================================================
// Socket Creation Requests
//==================================================================================================

/// Tests that both socket creation requests decode the arguments that they were built with, from
/// the same wire layout as before: native-endian `c_int` domain, type, and protocol.
#[test]
fn socket_creation_requests_round_trip_on_unchanged_wire_format() {
    let tid: ThreadIdentifier = ThreadIdentifier::from(TID);
    let socket: Message =
        CreateSocketRequest::build(tid, AddressFamily::Inet, SocketType::Datagram, Protocol::Udp);
    let socketpair: Message =
        CreateSocketPairRequest::build(tid, AddressFamily::Unix, SocketType::Stream, Protocol::Ip);

    let socket: [u8; SystemCallMessage::PAYLOAD_SIZE] = payload_of(socket);
    let socketpair: [u8; SystemCallMessage::PAYLOAD_SIZE] = payload_of(socketpair);

    assert_eq!(
        socket[..3 * size_of::<c_int>()],
        socket_fields(
            AddressFamily::Inet as c_int,
            SocketType::Datagram as c_int,
            Protocol::Udp as c_int
        )[..],
        "socket() arguments should keep their wire layout"
    );
    assert_eq!(
        decode_socket(socket),
        (Ok(AddressFamily::Inet), Ok(SocketType::Datagram), Ok(Protocol::Udp)),
        "socket() arguments should round trip"
    );
    assert_eq!(
        socketpair[..3 * size_of::<c_int>()],
        socket_fields(
            AddressFamily::Unix as c_int,
            SocketType::Stream as c_int,
            Protocol::Ip as c_int
        )[..],
        "socketpair() arguments should keep their wire layout"
    );
    assert_eq!(
        decode_socketpair(socketpair),
        (Ok(AddressFamily::Unix), Ok(SocketType::Stream), Ok(Protocol::Ip)),
        "socketpair() arguments should round trip"
    );
}

/// Tests that both socket creation requests reject an out-of-range value in each enum field with
/// `EINVAL`, and still decode the other fields.
#[test]
fn socket_creation_requests_reject_out_of_range_fields() {
    let domain: c_int = AddressFamily::Inet as c_int;
    let typ: c_int = SocketType::Stream as c_int;
    let protocol: c_int = Protocol::Tcp as c_int;

    for decode in [decode_socket, decode_socketpair] {
        assert_eq!(
            decode(payload(&socket_fields(INVALID, typ, protocol))),
            (Err(ErrorCode::InvalidArgument), Ok(SocketType::Stream), Ok(Protocol::Tcp)),
            "an invalid domain should be rejected"
        );
        assert_eq!(
            decode(payload(&socket_fields(domain, INVALID, protocol))),
            (Ok(AddressFamily::Inet), Err(ErrorCode::InvalidArgument), Ok(Protocol::Tcp)),
            "an invalid socket type should be rejected"
        );
        assert_eq!(
            decode(payload(&socket_fields(domain, typ, -1))),
            (Ok(AddressFamily::Inet), Ok(SocketType::Stream), Err(ErrorCode::InvalidArgument)),
            "an invalid protocol should be rejected"
        );
    }
}

//==================================================================================================
// Shutdown Requests
//==================================================================================================

/// Tests that a shutdown request decodes the operation that it was built with, from the same wire
/// layout as before: a native-endian `i32` descriptor followed by a `SHUT_*` byte.
#[test]
fn shutdown_request_round_trips_on_unchanged_wire_format() {
    let tid: ThreadIdentifier = ThreadIdentifier::from(TID);
    let payload: [u8; SystemCallMessage::PAYLOAD_SIZE] =
        payload_of(ShutdownSocketRequest::build(tid, 5, Shutdown::ReadWrite));
    assert_eq!(payload[..4], 5i32.to_ne_bytes(), "the descriptor should keep its wire layout");
    assert_eq!(payload[4], SHUT_RDWR as u8, "the operation should be encoded as a SHUT_* byte");

    for how in [Shutdown::Read, Shutdown::Write, Shutdown::ReadWrite] {
        let request: ShutdownSocketRequest = ShutdownSocketRequest::from_bytes(payload_of(
            ShutdownSocketRequest::build(tid, 5, how),
        ));
        assert_eq!({ request.sockfd }, 5, "the descriptor should round trip");
        assert_eq!(
            request.how().map_err(|error| error.code),
            Ok(how),
            "the operation should round trip"
        );
    }
}

/// Tests that a shutdown request rejects an out-of-range operation with `EINVAL`.
#[test]
fn shutdown_request_rejects_out_of_range_operation() {
    for how in [3u8, u8::MAX] {
        let mut fields: Vec<u8> = 5i32.to_ne_bytes().to_vec();
        fields.push(how);
        let request: ShutdownSocketRequest = ShutdownSocketRequest::from_bytes(payload(&fields));
        assert_eq!(
            request.how().map_err(|error| error.code),
            Err(ErrorCode::InvalidArgument),
            "operation {how} should be rejected"
        );
    }
}

//==================================================================================================
// Address-Bearing Messages
//==================================================================================================

/// Decoder of the address that a message carries.
type AddressDecoder = fn([u8; SystemCallMessage::PAYLOAD_SIZE]) -> Result<SocketAddress, Error>;

/// Returns a complete IPv6 socket address, whose bytes are all nonzero, so that a truncation would
/// show.
fn ipv6_address() -> SocketAddress {
    let data: [u8; SocketAddress::SIZE - 2] = ::core::array::from_fn(|i| i as u8 + 1);
    SocketAddress::new(AF_INET6 as sa_family_t, &data).expect("a complete IPv6 address is valid")
}

/// Returns every address-bearing message built with `address`, with the decoder of its address.
fn address_messages(address: &SocketAddress) -> [(&'static str, Message, AddressDecoder); 7] {
    let tid: ThreadIdentifier = ThreadIdentifier::from(TID);
    [
        ("bind", BindSocketRequest::build(tid, 5, address), |payload| {
            BindSocketRequest::from_bytes(payload).address()
        }),
        ("connect", ConnectSocketRequest::build(tid, 5, address), |payload| {
            ConnectSocketRequest::from_bytes(payload).address()
        }),
        ("sendto", SendToSocketRequest::build(tid, 5, 0, address), |payload| {
            SendToSocketRequest::from_bytes(payload).address()
        }),
        ("accept", AcceptSocketResponse::build(tid, 6, address), |payload| {
            AcceptSocketResponse::from_bytes(payload).address()
        }),
        ("getpeername", GetPeerNameResponse::build(tid, address), |payload| {
            GetPeerNameResponse::from_bytes(payload).address()
        }),
        ("getsockname", GetSockNameResponse::build(tid, address), |payload| {
            GetSockNameResponse::from_bytes(payload).address()
        }),
        ("recvfrom", ReceiveFromSocketResponse::build(tid, 4, address, false), |payload| {
            ReceiveFromSocketResponse::from_bytes(payload).address()
        }),
    ]
}

/// Tests that every address-bearing message carries a complete IPv6 socket address, an IPv4
/// address, and a Unix address, and decodes them unchanged.
#[test]
fn address_bearing_messages_round_trip_addresses_without_truncation() {
    let ipv4: SocketAddr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new([127, 0, 0, 1]), 80));
    let unix: SocketAddr = SocketAddr::Unix(SocketAddrUnix::new("bin/n/socket"));
    let addresses: [SocketAddress; 3] = [
        ipv6_address(),
        SocketAddress::try_from(&ipv4).expect("the IPv4 address should encode"),
        SocketAddress::try_from(&unix).expect("the Unix address should encode"),
    ];
    for address in addresses {
        for (name, message, decode) in address_messages(&address) {
            let payload: [u8; SystemCallMessage::PAYLOAD_SIZE] = payload_of(message);
            assert!(
                payload
                    .windows(SocketAddress::SIZE)
                    .any(|bytes| bytes == address.to_bytes()),
                "{name}() should carry the complete address {address:?}"
            );
            assert_eq!(
                decode(payload).map_err(|error| error.code),
                Ok(address),
                "{name}() should round trip {address:?}"
            );
        }
    }
}

/// Tests that the fields next to the address keep their values.
#[test]
fn address_bearing_messages_keep_their_other_fields() {
    let tid: ThreadIdentifier = ThreadIdentifier::from(TID);
    let address: SocketAddress = ipv6_address();
    let bind: BindSocketRequest =
        BindSocketRequest::from_bytes(payload_of(BindSocketRequest::build(tid, 5, &address)));
    assert_eq!({ bind.sockfd }, 5, "bind() should keep the descriptor");
    let connect: ConnectSocketRequest =
        ConnectSocketRequest::from_bytes(payload_of(ConnectSocketRequest::build(tid, 6, &address)));
    assert_eq!({ connect.sockfd }, 6, "connect() should keep the descriptor");
    let sendto: SendToSocketRequest = SendToSocketRequest::from_bytes(payload_of(
        SendToSocketRequest::build(tid, 7, 0x40, &address),
    ));
    assert_eq!(({ sendto.sockfd }, { sendto.flags }), (7, 0x40), "sendto() should keep its fields");
    let accept: AcceptSocketResponse =
        AcceptSocketResponse::from_bytes(payload_of(AcceptSocketResponse::build(tid, 8, &address)));
    assert_eq!({ accept.sockfd }, 8, "accept() should keep the descriptor");
    let recvfrom: ReceiveFromSocketResponse = ReceiveFromSocketResponse::from_bytes(payload_of(
        ReceiveFromSocketResponse::build(tid, 1234, &address, false),
    ));
    assert_eq!({ recvfrom.count }, 1234, "recvfrom() should keep the count");
}

/// Tests that every address-bearing message rejects an address whose length is not valid for its
/// family with `EINVAL`, and an address of an unsupported family with `EAFNOSUPPORT`.
#[test]
fn address_bearing_messages_reject_malformed_addresses() {
    let address: SocketAddress = ipv6_address();
    for (name, message, decode) in address_messages(&address) {
        let payload: [u8; SystemCallMessage::PAYLOAD_SIZE] = payload_of(message);
        let offset: usize = payload
            .windows(SocketAddress::SIZE)
            .position(|bytes| bytes == address.to_bytes())
            .expect("the message should carry the address");

        let mut short: [u8; SystemCallMessage::PAYLOAD_SIZE] = payload;
        short[offset] -= 1;
        assert_eq!(
            decode(short).map_err(|error| error.code),
            Err(ErrorCode::InvalidArgument),
            "{name}() should reject a short address"
        );

        let mut unsupported: [u8; SystemCallMessage::PAYLOAD_SIZE] = payload;
        unsupported[offset + 1] = 3;
        assert_eq!(
            decode(unsupported).map_err(|error| error.code),
            Err(ErrorCode::AddressFamilyNotSupported),
            "{name}() should reject an unsupported family"
        );
    }
}

//==================================================================================================
// Socket Option Requests
//==================================================================================================

/// Tests that socket option requests and responses round trip their fields, and that a request
/// gets an option unless it carries a value to set it to.
#[test]
fn socket_option_messages_round_trip() {
    use crate::sys::socket::SocketOption;
    use ::sysapi::sys_socket::{
        sockopt_option_names::SO_LINGER,
        SOL_SOCKET,
    };

    let tid: ThreadIdentifier = ThreadIdentifier::from(TID);
    let get: SocketOptionRequest = SocketOptionRequest::from_bytes(payload_of(
        SocketOptionRequest::build(tid, 5, (SOL_SOCKET, SO_LINGER), None),
    ));
    assert_eq!({ get.sockfd }, 5, "the request should keep the descriptor");
    assert_eq!(get.option().ok(), Some(SocketOption::Linger), "the request should name SO_LINGER");
    assert_eq!(get.value(), None, "a request without a value should get the option");
    let set: SocketOptionRequest = SocketOptionRequest::from_bytes(payload_of(
        SocketOptionRequest::build(tid, 5, (SOL_SOCKET, SO_LINGER), Some([1, 30])),
    ));
    assert_eq!(set.value(), Some([1, 30]), "a request with a value should set the option");
    let unsupported: SocketOptionRequest = SocketOptionRequest::from_bytes(payload_of(
        SocketOptionRequest::build(tid, 5, (SOL_SOCKET, INVALID), None),
    ));
    assert_eq!(
        unsupported.option().map_err(|error| error.code),
        Err(ErrorCode::ProtocolOptionNotAvailable),
        "an unsupported option should be rejected"
    );
    let response: SocketOptionResponse =
        SocketOptionResponse::from_bytes(payload_of(SocketOptionResponse::build(tid, [1, 30])));
    assert_eq!(response.value(), [1, 30], "the response should keep the value");
}
