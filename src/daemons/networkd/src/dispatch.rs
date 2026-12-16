// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::endpoint::{
    EndpointInfo,
    EndpointTable,
    PinnedEndpoint,
};
use ::log::{
    error,
    trace,
};
use ::net_backend::{
    HostFilter,
    NetBackend,
    cancel::Cancellation,
    error::NetError,
};
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    ipc::{
        Message,
        MessageReceiver,
        MessageSender,
        MessageType,
    },
    pm::{
        ProcessIdentifier,
        ThreadIdentifier,
    },
};
use ::sysapi::{
    poll::poll_errors::POLLNVAL,
    sys_socket::sockaddr,
};
use ::syscall::{
    SOCKET_FD_BASE,
    SystemCallMessage,
    SystemCallMessageKind,
    netinet::in_::Protocol,
    poll::socket_message::{
        PollSocketRequest,
        PollSocketResponse,
    },
    sys::socket::{
        AddressFamily,
        Shutdown,
        SocketAddr,
        SocketAddress,
        SocketType,
        message::{
            AcceptSocketRequest,
            AcceptSocketResponse,
            BindSocketRequest,
            BindSocketResponse,
            ConnectSocketRequest,
            ConnectSocketResponse,
            CreateSocketPairRequest,
            CreateSocketPairResponse,
            CreateSocketRequest,
            CreateSocketResponse,
            GetPeerNameRequest,
            GetPeerNameResponse,
            GetSockNameRequest,
            GetSockNameResponse,
            ListenSocketRequest,
            ListenSocketResponse,
            ReceiveFromSocketRequest,
            ReceiveFromSocketResponse,
            ReceiveSocketRequest,
            ReceiveSocketResponse,
            SendSocketRequest,
            SendSocketResponse,
            SendToSocketRequest,
            SendToSocketResponse,
            ShutdownSocketRequest,
            ShutdownSocketResponse,
        },
    },
    unistd::message::{
        CloseRequest,
        CloseResponse,
    },
};

//==================================================================================================
// Public Functions
//==================================================================================================

///
/// # Description
///
/// Determines whether a given message kind corresponds to a networking system call.
///
pub fn is_networking_kind(kind: &SystemCallMessageKind) -> bool {
    matches!(
        kind,
        SystemCallMessageKind::AcceptSocketRequest
            | SystemCallMessageKind::BindSocketRequest
            | SystemCallMessageKind::CloseRequest
            | SystemCallMessageKind::ConnectSocketRequest
            | SystemCallMessageKind::CreateSocketPairRequest
            | SystemCallMessageKind::CreateSocketRequest
            | SystemCallMessageKind::GetPeerNameRequest
            | SystemCallMessageKind::GetSockNameRequest
            | SystemCallMessageKind::ListenSocketRequest
            | SystemCallMessageKind::ReceiveSocketRequest
            | SystemCallMessageKind::ReceiveFromSocketRequest
            | SystemCallMessageKind::SendSocketRequest
            | SystemCallMessageKind::SendToSocketRequest
            | SystemCallMessageKind::ShutdownSocketRequest
            | SystemCallMessageKind::PollSocketRequest
    )
}

///
/// # Description
///
/// Dispatches a networking system call message to the appropriate handler.
///
/// # Parameters
///
/// - `backend`: Reference to the networking backend.
/// - `filter`: Host egress filter applied to guest `connect()` destinations.
/// - `endpoints`: Host endpoints that the daemon created for the guest.
/// - `source`: The message source (identifies the calling thread).
/// - `syscall_msg`: The parsed system call message.
///
/// # Returns
///
/// The response message on success. Returns `None` if the message source has no thread
/// identifier or if the message is not a networking message.
///
pub fn dispatch_message(
    backend: &NetBackend,
    filter: &HostFilter,
    endpoints: &EndpointTable,
    source: MessageSender,
    syscall_msg: SystemCallMessage,
) -> Option<Message> {
    let tid: ThreadIdentifier = source.tid;
    if tid.is_none() {
        error!("networkd::dispatch(): message source has no thread id");
        return None;
    }

    match syscall_msg.kind() {
        SystemCallMessageKind::AcceptSocketRequest => {
            let request: AcceptSocketRequest = AcceptSocketRequest::from_bytes(syscall_msg.payload);
            Some(do_accept(backend, endpoints, tid, request))
        },
        SystemCallMessageKind::BindSocketRequest => {
            let request: BindSocketRequest = BindSocketRequest::from_bytes(syscall_msg.payload);
            Some(do_bind(backend, endpoints, tid, request))
        },
        SystemCallMessageKind::CloseRequest => {
            let request: CloseRequest = CloseRequest::from_bytes(syscall_msg.payload);
            Some(do_close(backend, endpoints, tid, request))
        },
        SystemCallMessageKind::ConnectSocketRequest => {
            let request: ConnectSocketRequest =
                ConnectSocketRequest::from_bytes(syscall_msg.payload);
            Some(do_connect(backend, filter, endpoints, tid, request))
        },
        SystemCallMessageKind::CreateSocketPairRequest => {
            let request: CreateSocketPairRequest =
                CreateSocketPairRequest::from_bytes(syscall_msg.payload);
            Some(do_socketpair(backend, endpoints, tid, request))
        },
        SystemCallMessageKind::CreateSocketRequest => {
            let request: CreateSocketRequest = CreateSocketRequest::from_bytes(syscall_msg.payload);
            Some(do_socket(backend, endpoints, tid, request))
        },
        SystemCallMessageKind::GetPeerNameRequest => {
            let request: GetPeerNameRequest = GetPeerNameRequest::from_bytes(syscall_msg.payload);
            Some(do_getpeername(backend, endpoints, tid, request))
        },
        SystemCallMessageKind::GetSockNameRequest => {
            let request: GetSockNameRequest = GetSockNameRequest::from_bytes(syscall_msg.payload);
            Some(do_getsockname(backend, endpoints, tid, request))
        },
        SystemCallMessageKind::ListenSocketRequest => {
            let request: ListenSocketRequest = ListenSocketRequest::from_bytes(syscall_msg.payload);
            Some(do_listen(backend, endpoints, tid, request))
        },
        SystemCallMessageKind::ShutdownSocketRequest => {
            let request: ShutdownSocketRequest =
                ShutdownSocketRequest::from_bytes(syscall_msg.payload);
            Some(do_shutdown(backend, endpoints, tid, request))
        },
        SystemCallMessageKind::PollSocketRequest => {
            let request: PollSocketRequest = PollSocketRequest::from_bytes(syscall_msg.payload);
            Some(do_poll(backend, endpoints, tid, request))
        },
        _ => None,
    }
}

///
/// # Description
///
/// Dispatches a `send()` request whose payload was delivered out-of-band via a scatter/gather
/// push.
///
/// # Parameters
///
/// - `backend`: Reference to the networking backend.
/// - `endpoints`: Host endpoints that the daemon created for the guest.
/// - `source`: The message source (identifies the calling thread).
/// - `syscall_msg`: The parsed `SendSocketRequest` system call message.
/// - `data`: The payload pulled from the caller.
///
/// # Returns
///
/// The response message to send back to the guest.
///
pub fn dispatch_send(
    backend: &NetBackend,
    endpoints: &EndpointTable,
    source: MessageSender,
    syscall_msg: SystemCallMessage,
    data: &[u8],
) -> Message {
    let tid: ThreadIdentifier = source.tid;
    let request: SendSocketRequest = SendSocketRequest::from_bytes(syscall_msg.payload);
    do_send(backend, endpoints, tid, request, data)
}

///
/// # Description
///
/// Dispatches a `sendto()` request whose datagram payload was delivered out-of-band via a
/// scatter/gather push.
///
/// # Parameters
///
/// - `backend`: Reference to the networking backend.
/// - `filter`: Host egress filter applied to the destination address.
/// - `endpoints`: Host endpoints that the daemon created for the guest.
/// - `source`: The message source (identifies the calling thread).
/// - `syscall_msg`: The parsed `SendToSocketRequest` system call message.
/// - `data`: The datagram payload pulled from the caller.
///
/// # Returns
///
/// The response message to send back to the guest.
///
pub fn dispatch_sendto(
    backend: &NetBackend,
    filter: &HostFilter,
    endpoints: &EndpointTable,
    source: MessageSender,
    syscall_msg: SystemCallMessage,
    data: &[u8],
) -> Message {
    let tid: ThreadIdentifier = source.tid;
    let request: SendToSocketRequest = SendToSocketRequest::from_bytes(syscall_msg.payload);
    do_sendto(backend, filter, endpoints, tid, request, data)
}

///
/// # Description
///
/// Dispatches a `recvfrom()` request whose datagram payload is delivered out-of-band via a
/// scatter/gather pull.
///
/// # Parameters
///
/// - `backend`: Reference to the networking backend.
/// - `endpoints`: Host endpoints that the daemon created for the guest.
/// - `source`: The message source (identifies the calling thread).
/// - `syscall_msg`: The parsed `ReceiveFromSocketRequest` system call message.
///
/// # Returns
///
/// A tuple with the response message and the datagram payload to push back to the guest.
///
pub fn dispatch_recvfrom(
    backend: &NetBackend,
    endpoints: &EndpointTable,
    source: MessageSender,
    syscall_msg: SystemCallMessage,
) -> (Message, Vec<u8>) {
    let tid: ThreadIdentifier = source.tid;
    let request: ReceiveFromSocketRequest =
        ReceiveFromSocketRequest::from_bytes(syscall_msg.payload);
    do_recvfrom(backend, endpoints, tid, request)
}

///
/// # Description
///
/// Dispatches a `recv()` request whose payload is delivered out-of-band via a scatter/gather
/// pull.
///
/// # Parameters
///
/// - `backend`: Reference to the networking backend.
/// - `endpoints`: Host endpoints that the daemon created for the guest.
/// - `source`: The message source (identifies the calling thread).
/// - `syscall_msg`: The parsed `ReceiveSocketRequest` system call message.
///
/// # Returns
///
/// A tuple with the response message and the payload to push back to the guest.
///
pub fn dispatch_recv(
    backend: &NetBackend,
    endpoints: &EndpointTable,
    source: MessageSender,
    syscall_msg: SystemCallMessage,
) -> (Message, Vec<u8>) {
    let tid: ThreadIdentifier = source.tid;
    let request: ReceiveSocketRequest = ReceiveSocketRequest::from_bytes(syscall_msg.payload);
    do_recv(backend, endpoints, tid, request)
}

//==================================================================================================
// Private Functions
//==================================================================================================

/// Shifts a host-side file descriptor into the guest socket fd range.
fn to_guest_fd(host_fd: i32) -> i32 {
    host_fd + SOCKET_FD_BASE
}

/// Shifts a guest socket file descriptor back to the host-side value.
///
/// The guest chooses the value, so the shift wraps instead of overflowing: a wrapped value names
/// no endpoint, and operations on it fail with `EBADF`.
fn to_host_fd(guest_fd: i32) -> i32 {
    guest_fd.wrapping_sub(SOCKET_FD_BASE)
}

/// Runs `call` on the host descriptor of the endpoint that the guest descriptor `sockfd` names,
/// with the endpoint pinned until the call returns, and with the cancellation of the endpoint, with
/// which the call waits. The call fails with `EBADF` if `sockfd` names no endpoint, or if the guest
/// closes the endpoint while the call is in flight, which also ends its wait.
fn with_endpoint<T>(
    backend: &NetBackend,
    endpoints: &EndpointTable,
    sockfd: i32,
    call: impl FnOnce(i32, &Cancellation) -> Result<T, NetError>,
) -> Result<T, NetError> {
    let endpoint: PinnedEndpoint<'_> = endpoints
        .pin(backend, to_host_fd(sockfd))
        .map_err(NetError::Errno)?;
    endpoint.complete(call(endpoint.fd(), endpoint.cancellation()))
}

/// Returns whether the egress policy `filter` permits the endpoint `info` to reach `sockaddr`.
///
/// The rules name IPv4 destinations, so the IPv4 destination of an IPv4 endpoint is matched
/// against them with the transport of the endpoint. Anything else is permitted only when the
/// policy is allow-all: an IPv6 endpoint, which can reach IPv4 destinations through mapped
/// addresses, a Unix endpoint, an `AF_UNIX` destination, which leads to host-local sockets, a
/// destination that does not parse, and `0.0.0.0`, which Linux sends to the address that the socket
/// is bound to, which a `bind()` on another thread can change, or else to the loopback address.
fn permits(filter: &HostFilter, info: EndpointInfo, sockaddr: &sockaddr) -> bool {
    match (info.domain(), SocketAddr::try_from(sockaddr)) {
        (AddressFamily::Inet, Ok(SocketAddr::V4(addr))) if addr.addr().octets() != [0; 4] => {
            filter.permits_endpoint(info.transport(), addr.addr().octets(), addr.port())
        },
        _ => filter.is_allow_all(),
    }
}

// TODO (#2987): Carry socket addresses in the messages, instead of converting them here.

/// Converts the generic socket address of a request, which holds a complete IPv4 or Unix address,
/// to a socket address of the backend. An address that is not valid names no socket.
fn address_of(sockaddr: &sockaddr) -> SocketAddress {
    SocketAddress::new(sockaddr.sa_family, &sockaddr.sa_data).unwrap_or(SocketAddress::UNSPECIFIED)
}

/// Converts a socket address of the backend to the generic socket address of a response.
fn sockaddr_of(address: &SocketAddress) -> sockaddr {
    let mut sa_data: [u8; 14] = [0; 14];
    for (byte, data) in sa_data.iter_mut().zip(address.data()) {
        *byte = *data;
    }
    sockaddr {
        sa_len: address.length() as u8,
        sa_family: address.family(),
        sa_data,
    }
}

fn build_error(tid: ThreadIdentifier, error: ErrorCode) -> Message {
    Message::new(
        MessageSender::new(::syscall::NETWORKD, ThreadIdentifier::NONE),
        MessageReceiver::new(ProcessIdentifier::from(i32::from(tid)), tid),
        MessageType::Ikc,
        Some(error),
        [0u8; Message::PAYLOAD_SIZE],
    )
}

///
/// # Description
///
/// Combines the decoded domain, type, and protocol of a socket creation request.
///
/// # Parameters
///
/// - `domain`: Decoded communication domain.
/// - `typ`: Decoded socket type.
/// - `protocol`: Decoded protocol.
///
/// # Returns
///
/// On success, this function returns the domain, type, and protocol. On failure, it returns the
/// error of the first field that the guest did not encode correctly.
///
fn decode_socket_arguments(
    domain: Result<AddressFamily, Error>,
    typ: Result<SocketType, Error>,
    protocol: Result<Protocol, Error>,
) -> Result<(AddressFamily, SocketType, Protocol), Error> {
    Ok((domain?, typ?, protocol?))
}

fn do_socket(
    backend: &NetBackend,
    endpoints: &EndpointTable,
    tid: ThreadIdentifier,
    request: CreateSocketRequest,
) -> Message {
    trace!("networkd::socket(): tid={tid:?}, request={request:?}");
    let (domain, typ, protocol): (AddressFamily, SocketType, Protocol) =
        match decode_socket_arguments(request.domain(), request.typ(), request.protocol()) {
            Ok(arguments) => arguments,
            Err(error) => {
                error!("networkd::socket(): {error:?} (tid={tid:?})");
                return build_error(tid, error.code);
            },
        };
    match backend.socket(domain, typ, protocol) {
        Ok(sockfd) => {
            endpoints.insert(sockfd, EndpointInfo::new(domain, typ, protocol));
            CreateSocketResponse::build(tid, to_guest_fd(sockfd))
        },
        Err(NetError::Interrupted) => build_error(tid, ErrorCode::Interrupted),
        Err(NetError::Errno(code)) => build_error(tid, code),
    }
}

fn do_poll(
    backend: &NetBackend,
    endpoints: &EndpointTable,
    tid: ThreadIdentifier,
    request: PollSocketRequest,
) -> Message {
    // A descriptor that names no endpoint is invalid, as `poll()` reports it on the host.
    let endpoint: PinnedEndpoint<'_> = match endpoints.pin(backend, to_host_fd(request.sockfd())) {
        Ok(endpoint) => endpoint,
        Err(_) => return PollSocketResponse::build(tid, POLLNVAL),
    };
    match backend.poll_socket(endpoint.fd(), request.events(), None) {
        // So is a descriptor that the guest closed meanwhile.
        _ if endpoint.is_closed() => PollSocketResponse::build(tid, POLLNVAL),
        Ok(revents) => PollSocketResponse::build(tid, revents),
        Err(NetError::Interrupted) => build_error(tid, ErrorCode::Interrupted),
        Err(NetError::Errno(code)) => build_error(tid, code),
    }
}

fn do_close(
    backend: &NetBackend,
    endpoints: &EndpointTable,
    tid: ThreadIdentifier,
    request: CloseRequest,
) -> Message {
    let fd: i32 = to_host_fd(request.fd);
    trace!("networkd::close(): tid={tid:?}, fd={fd}");
    match endpoints.close(backend, fd) {
        Ok(()) => CloseResponse::build(tid, 0, ::syscall::NETWORKD, MessageType::Ikc),
        Err(NetError::Interrupted) => build_error(tid, ErrorCode::Interrupted),
        Err(NetError::Errno(code)) => build_error(tid, code),
    }
}

fn do_socketpair(
    backend: &NetBackend,
    endpoints: &EndpointTable,
    tid: ThreadIdentifier,
    request: CreateSocketPairRequest,
) -> Message {
    trace!("networkd::socketpair(): tid={tid:?}, request={request:?}");
    let (domain, typ, protocol): (AddressFamily, SocketType, Protocol) =
        match decode_socket_arguments(request.domain(), request.typ(), request.protocol()) {
            Ok(arguments) => arguments,
            Err(error) => {
                error!("networkd::socketpair(): {error:?} (tid={tid:?})");
                return build_error(tid, error.code);
            },
        };
    match backend.socketpair(domain, typ, protocol) {
        Ok((fd0, fd1)) => {
            let info: EndpointInfo = EndpointInfo::new(domain, typ, protocol);
            endpoints.insert(fd0, info);
            endpoints.insert(fd1, info);
            CreateSocketPairResponse::build(tid, to_guest_fd(fd0), to_guest_fd(fd1))
        },
        Err(NetError::Interrupted) => build_error(tid, ErrorCode::Interrupted),
        Err(NetError::Errno(code)) => build_error(tid, code),
    }
}

fn do_bind(
    backend: &NetBackend,
    endpoints: &EndpointTable,
    tid: ThreadIdentifier,
    request: BindSocketRequest,
) -> Message {
    trace!("networkd::bind(): tid={tid:?}, request={request:?}");
    match with_endpoint(backend, endpoints, request.sockfd, |fd, _| {
        backend.bind(fd, &address_of(&request.sockaddr))
    }) {
        Ok(()) => BindSocketResponse::build(tid),
        Err(NetError::Interrupted) => build_error(tid, ErrorCode::Interrupted),
        Err(NetError::Errno(code)) => build_error(tid, code),
    }
}

fn do_connect(
    backend: &NetBackend,
    filter: &HostFilter,
    endpoints: &EndpointTable,
    tid: ThreadIdentifier,
    request: ConnectSocketRequest,
) -> Message {
    trace!("networkd::connect(): tid={tid:?}, request={request:?}");
    // Enforce host egress policy before performing the real connect. The guest
    // never makes the syscall itself, so refusing here is an unbypassable
    // boundary.
    //
    // IPv4 destinations of IPv4 sockets are matched against the filter, with the
    // transport of the socket (see `permits()`). Any other socket or destination
    // (e.g. AF_UNIX, which would otherwise let a guest reach host-local sockets)
    // cannot be evaluated by the IPv4 filter, so it is denied whenever the policy
    // restricts anything and permitted only when it is allow-all (preserving
    // unrestricted behavior when no policy is set).
    //
    // Destinations on the DNS port are permitted over TCP and UDP when the policy
    // enables the DNS exception, unless a deny rule matches (see
    // `HostFilter::permits_endpoint`).
    //
    // Reject sockaddrs too short to hold a `sockaddr` before parsing. `socklen`
    // is copied out of the packed request first so the trace below does not take
    // a reference to an unaligned field; `size_of_val` reuses the in-scope
    // `sockaddr` value to avoid naming its (private) type path.
    let socklen: usize = request.socklen as usize;
    if socklen < core::mem::size_of_val(&request.sockaddr) {
        trace!("networkd::connect(): invalid sockaddr length (socklen={socklen})");
        return build_error(tid, ErrorCode::InvalidArgument);
    }
    // Pin the endpoint, so that the check and the connect apply to the same socket even if the
    // guest closes its descriptor concurrently.
    let endpoint: PinnedEndpoint<'_> = match endpoints.pin(backend, to_host_fd(request.sockfd)) {
        Ok(endpoint) => endpoint,
        Err(code) => return build_error(tid, code),
    };
    if !permits(filter, endpoint.info(), &request.sockaddr) {
        trace!("networkd::connect(): destination denied by host egress filter");
        return build_error(tid, ErrorCode::PermissionDenied);
    }
    let connected: Result<(), NetError> = backend.connect(
        endpoint.fd(),
        &address_of(&request.sockaddr),
        Some(endpoint.cancellation()),
    );
    match endpoint.complete(connected) {
        Ok(()) => ConnectSocketResponse::build(tid),
        Err(NetError::Interrupted) => build_error(tid, ErrorCode::Interrupted),
        Err(NetError::Errno(code)) => build_error(tid, code),
    }
}

fn do_listen(
    backend: &NetBackend,
    endpoints: &EndpointTable,
    tid: ThreadIdentifier,
    request: ListenSocketRequest,
) -> Message {
    trace!("networkd::listen(): tid={tid:?}, request={request:?}");
    match with_endpoint(backend, endpoints, request.sockfd, |fd, _| {
        backend.listen(fd, request.backlog)
    }) {
        Ok(()) => ListenSocketResponse::build(tid),
        Err(NetError::Interrupted) => build_error(tid, ErrorCode::Interrupted),
        Err(NetError::Errno(code)) => build_error(tid, code),
    }
}

fn do_getpeername(
    backend: &NetBackend,
    endpoints: &EndpointTable,
    tid: ThreadIdentifier,
    request: GetPeerNameRequest,
) -> Message {
    trace!("networkd::getpeername(): tid={tid:?}, request={request:?}");
    match with_endpoint(backend, endpoints, request.sockfd, |fd, _| backend.getpeername(fd)) {
        Ok(addr) => GetPeerNameResponse::build(tid, &sockaddr_of(&addr)),
        Err(NetError::Interrupted) => build_error(tid, ErrorCode::Interrupted),
        Err(NetError::Errno(code)) => build_error(tid, code),
    }
}

fn do_getsockname(
    backend: &NetBackend,
    endpoints: &EndpointTable,
    tid: ThreadIdentifier,
    request: GetSockNameRequest,
) -> Message {
    trace!("networkd::getsockname(): tid={tid:?}, request={request:?}");
    match with_endpoint(backend, endpoints, request.sockfd, |fd, _| backend.getsockname(fd)) {
        Ok(addr) => GetSockNameResponse::build(tid, &sockaddr_of(&addr)),
        Err(NetError::Interrupted) => build_error(tid, ErrorCode::Interrupted),
        Err(NetError::Errno(code)) => build_error(tid, code),
    }
}

fn do_accept(
    backend: &NetBackend,
    endpoints: &EndpointTable,
    tid: ThreadIdentifier,
    request: AcceptSocketRequest,
) -> Message {
    trace!("networkd::accept(): tid={tid:?}, request={request:?}");
    let endpoint: PinnedEndpoint<'_> = match endpoints.pin(backend, to_host_fd(request.sockfd)) {
        Ok(endpoint) => endpoint,
        Err(code) => return build_error(tid, code),
    };
    match endpoint.complete_accept(backend.accept(endpoint.fd(), Some(endpoint.cancellation()))) {
        Ok((new_sockfd, addr)) => {
            // An accepted socket has the domain, type, and protocol of its listening socket.
            endpoints.insert(new_sockfd, endpoint.info());
            AcceptSocketResponse::build(tid, to_guest_fd(new_sockfd), &sockaddr_of(&addr))
        },
        Err(NetError::Interrupted) => build_error(tid, ErrorCode::Interrupted),
        Err(NetError::Errno(code)) => build_error(tid, code),
    }
}

fn do_recv(
    backend: &NetBackend,
    endpoints: &EndpointTable,
    tid: ThreadIdentifier,
    request: ReceiveSocketRequest,
) -> (Message, Vec<u8>) {
    trace!("networkd::recv(): tid={tid:?}, request={request:?}");
    let recv_len: usize =
        core::cmp::min(ReceiveSocketResponse::MAX_DATA_SIZE, request.count as usize);
    let mut buffer: Vec<u8> = vec![0u8; recv_len];
    match with_endpoint(backend, endpoints, request.sockfd, |fd, wait| {
        backend.recv(fd, &mut buffer, recv_len, request.flags, Some(wait))
    }) {
        Ok(count) => {
            // Trim the buffer to the bytes actually received so the bulk transfer carries only
            // the received payload.
            buffer.truncate(count as usize);
            (ReceiveSocketResponse::build(tid, count as u32), buffer)
        },
        Err(NetError::Interrupted) => (build_error(tid, ErrorCode::Interrupted), Vec::new()),
        Err(NetError::Errno(code)) => (build_error(tid, code), Vec::new()),
    }
}

fn do_shutdown(
    backend: &NetBackend,
    endpoints: &EndpointTable,
    tid: ThreadIdentifier,
    request: ShutdownSocketRequest,
) -> Message {
    trace!("networkd::shutdown(): tid={tid:?}, request={request:?}");
    let how: Shutdown = match request.how() {
        Ok(how) => how,
        Err(error) => {
            error!("networkd::shutdown(): {error:?} (tid={tid:?})");
            return build_error(tid, error.code);
        },
    };
    match with_endpoint(backend, endpoints, request.sockfd, |fd, _| backend.shutdown(fd, how)) {
        Ok(()) => ShutdownSocketResponse::build(tid),
        Err(NetError::Interrupted) => build_error(tid, ErrorCode::Interrupted),
        Err(NetError::Errno(code)) => build_error(tid, code),
    }
}

fn do_send(
    backend: &NetBackend,
    endpoints: &EndpointTable,
    tid: ThreadIdentifier,
    request: SendSocketRequest,
    data: &[u8],
) -> Message {
    trace!("networkd::send(): tid={tid:?}, request={request:?}, data.len={}", data.len());
    let count: usize = { request.count } as usize;
    if data.len() != count {
        return build_error(tid, ErrorCode::InvalidArgument);
    }

    match with_endpoint(backend, endpoints, request.sockfd, |fd, wait| {
        backend.send(fd, data, count, request.flags, Some(wait))
    }) {
        Ok(count) => SendSocketResponse::build(tid, count as i32),
        Err(NetError::Interrupted) => build_error(tid, ErrorCode::Interrupted),
        Err(NetError::Errno(code)) => build_error(tid, code),
    }
}

fn do_sendto(
    backend: &NetBackend,
    filter: &HostFilter,
    endpoints: &EndpointTable,
    tid: ThreadIdentifier,
    request: SendToSocketRequest,
    data: &[u8],
) -> Message {
    trace!("networkd::sendto(): tid={tid:?}, request={request:?}, data.len={}", data.len());
    // Enforce host egress policy before sending to an explicit destination. This mirrors the
    // check performed by `do_connect()`: a `sendto()` to an arbitrary address is equivalent to a
    // `connect()` followed by a `send()`, so the same unbypassable boundary applies, on a pinned
    // endpoint as well (see `permits()`). A `sendmsg()` with a destination reaches the daemon as a
    // `sendto()` request, so this check covers it too.
    let endpoint: PinnedEndpoint<'_> = match endpoints.pin(backend, to_host_fd(request.sockfd)) {
        Ok(endpoint) => endpoint,
        Err(code) => return build_error(tid, code),
    };
    if !permits(filter, endpoint.info(), &request.sockaddr) {
        trace!("networkd::sendto(): destination denied by host egress filter");
        return build_error(tid, ErrorCode::PermissionDenied);
    }
    let sent: Result<isize, NetError> = backend.sendto(
        endpoint.fd(),
        data,
        data.len(),
        request.flags,
        &address_of(&request.sockaddr),
        Some(endpoint.cancellation()),
    );
    match endpoint.complete(sent) {
        Ok(count) => SendToSocketResponse::build(tid, count as i32),
        Err(NetError::Interrupted) => build_error(tid, ErrorCode::Interrupted),
        Err(NetError::Errno(code)) => build_error(tid, code),
    }
}

fn do_recvfrom(
    backend: &NetBackend,
    endpoints: &EndpointTable,
    tid: ThreadIdentifier,
    request: ReceiveFromSocketRequest,
) -> (Message, Vec<u8>) {
    trace!("networkd::recvfrom(): tid={tid:?}, request={request:?}");
    let recv_len: usize =
        core::cmp::min(ReceiveFromSocketResponse::MAX_DATA_SIZE, request.count as usize);
    let mut buffer: Vec<u8> = vec![0u8; recv_len];
    match with_endpoint(backend, endpoints, request.sockfd, |fd, wait| {
        backend.recvfrom(fd, &mut buffer, recv_len, request.flags, Some(wait))
    }) {
        Ok((count, addr)) => {
            // Report the actual address length supplied by the host rather than the fixed
            // struct size.
            let addrlen: u32 = addr.length() as u32;
            // Trim the buffer to the bytes actually received so the bulk transfer carries only
            // the datagram payload.
            buffer.truncate(count as usize);
            (
                ReceiveFromSocketResponse::build(tid, count as u32, addrlen, &sockaddr_of(&addr)),
                buffer,
            )
        },
        Err(NetError::Interrupted) => (build_error(tid, ErrorCode::Interrupted), Vec::new()),
        Err(NetError::Errno(code)) => (build_error(tid, code), Vec::new()),
    }
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(test)]
mod tests;
