// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use ::syscall::sys::socket::message::CreateSocketResponse;

//==================================================================================================
// Helpers
//==================================================================================================

/// Value that no enum field of a socket request encodes.
const INVALID: i32 = 0x7f7f_7f7f;

/// Thread that issues the requests of the tests.
const TID: i32 = 7;

/// Returns the sender of the requests of the tests.
fn source() -> MessageSender {
    MessageSender::new(ProcessIdentifier::from(TID), ThreadIdentifier::from(TID))
}

/// Builds a request of `kind` whose payload starts with `fields` and is zero-filled otherwise.
fn request(kind: SystemCallMessageKind, fields: &[u8]) -> SystemCallMessage {
    let mut payload: [u8; SystemCallMessage::PAYLOAD_SIZE] = [0; SystemCallMessage::PAYLOAD_SIZE];
    payload[..fields.len()].copy_from_slice(fields);
    SystemCallMessage::new(kind, payload)
}

/// Encodes the domain, type, and protocol of a socket creation request, as laid out on the wire.
fn socket_fields(domain: i32, typ: i32, protocol: i32) -> Vec<u8> {
    [domain, typ, protocol]
        .iter()
        .flat_map(|field| field.to_ne_bytes())
        .collect()
}

/// Dispatches `request` and returns the response.
fn dispatch(backend: &NetBackend, request: SystemCallMessage) -> Message {
    let endpoints: EndpointTable = EndpointTable::default();
    let calls: Arc<CallTable> = Arc::new(CallTable::default());
    dispatch_message(
        backend,
        &HostFilter::allow_all(),
        HostIngress::Any,
        &endpoints,
        &DestinationTable::default(),
        &calls,
        source(),
        request,
    )
    .expect("networkd should answer a socket request")
}

//==================================================================================================
// Unit Tests
//==================================================================================================

/// Tests that socket creation requests with an out-of-range domain, type, or protocol fail with
/// `EINVAL` instead of reaching the host.
#[test]
fn socket_creation_with_invalid_enum_fails_with_einval() {
    let backend: NetBackend = NetBackend::new().expect("networking should initialize");
    let domain: i32 = AddressFamily::Inet as i32;
    let typ: i32 = SocketType::Stream as i32;
    let protocol: i32 = Protocol::Tcp as i32;

    for kind in [
        SystemCallMessageKind::CreateSocketRequest,
        SystemCallMessageKind::CreateSocketPairRequest,
    ] {
        for fields in [
            socket_fields(INVALID, typ, protocol),
            socket_fields(domain, INVALID, protocol),
            socket_fields(domain, typ, INVALID),
        ] {
            let response: Message = dispatch(&backend, request(kind, &fields));
            assert_eq!(
                { response.status },
                ErrorCode::InvalidArgument.get(),
                "{kind:?} with fields {fields:?} should fail with EINVAL"
            );
        }
    }
}

/// Tests that a valid socket creation request still creates a socket.
#[test]
fn socket_creation_with_valid_enums_succeeds() {
    let backend: NetBackend = NetBackend::new().expect("networking should initialize");
    let fields: Vec<u8> =
        socket_fields(AddressFamily::Inet as i32, SocketType::Stream as i32, Protocol::Tcp as i32);

    let response: Message =
        dispatch(&backend, request(SystemCallMessageKind::CreateSocketRequest, &fields));
    assert_eq!({ response.status }, 0, "a valid socket() request should succeed");

    let response: SystemCallMessage = SystemCallMessage::try_from_bytes(response.payload)
        .expect("the response should carry a system call message");
    let sockfd: i32 = CreateSocketResponse::from_bytes(response.payload).sockfd;
    backend
        .close(to_host_fd(sockfd))
        .expect("the new socket should close");
}

/// Tests that a shutdown request with an out-of-range operation fails with `EINVAL` instead of
/// reaching the host.
#[test]
fn shutdown_with_invalid_operation_fails_with_einval() {
    let backend: NetBackend = NetBackend::new().expect("networking should initialize");

    for how in [3u8, u8::MAX] {
        // Name no host socket, so that a request that got through could not affect one.
        let mut fields: Vec<u8> = (SOCKET_FD_BASE - 1).to_ne_bytes().to_vec();
        fields.push(how);
        let response: Message =
            dispatch(&backend, request(SystemCallMessageKind::ShutdownSocketRequest, &fields));
        assert_eq!(
            { response.status },
            ErrorCode::InvalidArgument.get(),
            "shutdown() operation {how} should fail with EINVAL"
        );
    }
}
