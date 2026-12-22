// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    calls::{
        Call,
        CallKey,
        CallTable,
    },
    endpoint::{
        EndpointInfo,
        EndpointTable,
        PinnedEndpoint,
    },
};
use ::log::{
    error,
    trace,
    warn,
};
use ::net_backend::{
    HostFilter,
    HostIngress,
    NetBackend,
    cancel::Cancellation,
    error::NetError,
};
use ::std::sync::{
    Arc,
    RwLockReadGuard,
    RwLockWriteGuard,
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
        RequestIdentifier,
    },
    pm::{
        ProcessIdentifier,
        ThreadIdentifier,
    },
};
use ::sysapi::poll::poll_errors::POLLNVAL;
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
            SocketCancel,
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
            | SystemCallMessageKind::SocketCancelRequest
    )
}

///
/// # Description
///
/// Determines whether a networking system call message starts a call that can wait, which the guest
/// thread can therefore cancel (see the `calls` module), such as a poll that waits for its socket.
///
pub fn is_cancellable(syscall_msg: &SystemCallMessage) -> bool {
    match syscall_msg.kind() {
        SystemCallMessageKind::AcceptSocketRequest
        | SystemCallMessageKind::ConnectSocketRequest
        | SystemCallMessageKind::SendSocketRequest
        | SystemCallMessageKind::SendToSocketRequest => true,
        SystemCallMessageKind::PollSocketRequest => {
            PollSocketRequest::from_bytes(syscall_msg.payload).waits()
        },
        _ => false,
    }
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
/// - `ingress`: Host ingress policy applied to guest `bind()` and `listen()` calls.
/// - `endpoints`: Host endpoints that the daemon created for the guest.
/// - `calls`: Calls in flight that their guest thread can cancel.
/// - `source`: The message source (identifies the calling thread).
/// - `syscall_msg`: The parsed system call message.
///
/// # Returns
///
/// The response message on success. Returns `None` if the message source has no thread
/// identifier, if the message is not a networking message, or if the guest cancelled the call.
///
pub fn dispatch_message(
    backend: &NetBackend,
    filter: &HostFilter,
    ingress: HostIngress,
    endpoints: &EndpointTable,
    calls: &Arc<CallTable>,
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
            let call: Call = calls.claim(CallKey::new(source, syscall_msg.request_id()));
            do_accept(backend, endpoints, &call, tid, request)
        },
        SystemCallMessageKind::BindSocketRequest => {
            let request: BindSocketRequest = BindSocketRequest::from_bytes(syscall_msg.payload);
            Some(do_bind(backend, ingress, endpoints, tid, request))
        },
        SystemCallMessageKind::CloseRequest => {
            let request: CloseRequest = CloseRequest::from_bytes(syscall_msg.payload);
            Some(do_close(backend, endpoints, tid, request))
        },
        SystemCallMessageKind::ConnectSocketRequest => {
            let request: ConnectSocketRequest =
                ConnectSocketRequest::from_bytes(syscall_msg.payload);
            let call: Call = calls.claim(CallKey::new(source, syscall_msg.request_id()));
            do_connect(backend, filter, endpoints, &call, tid, request)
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
            Some(do_listen(backend, ingress, endpoints, tid, request))
        },
        SystemCallMessageKind::ShutdownSocketRequest => {
            let request: ShutdownSocketRequest =
                ShutdownSocketRequest::from_bytes(syscall_msg.payload);
            Some(do_shutdown(backend, endpoints, tid, request))
        },
        SystemCallMessageKind::PollSocketRequest => {
            let request: PollSocketRequest = PollSocketRequest::from_bytes(syscall_msg.payload);
            let call: Option<Call> = request
                .waits()
                .then(|| calls.claim(CallKey::new(source, syscall_msg.request_id())));
            do_poll(backend, endpoints, call.as_ref(), tid, request)
        },
        SystemCallMessageKind::SocketCancelRequest => {
            let target: RequestIdentifier = SocketCancel::target(&syscall_msg.payload);
            let cancelled: bool = calls.cancel(CallKey::new(source, target));
            trace!(
                "networkd::cancel(): tid={tid:?}, sockfd={}, request_id={}, cancelled={cancelled}",
                SocketCancel::sockfd(&syscall_msg.payload),
                target.raw()
            );
            Some(SocketCancel::build_response(tid, cancelled))
        },
        kind => {
            warn!("networkd::dispatch(): unexpected request (kind={kind:?}, tid={tid:?})");
            None
        },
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
/// - `calls`: Calls in flight that their guest thread can cancel.
/// - `source`: The message source (identifies the calling thread).
/// - `syscall_msg`: The parsed `SendSocketRequest` system call message.
/// - `data`: The payload pulled from the caller.
///
/// # Returns
///
/// The response message to send back to the guest, or `None` if the guest cancelled the call
/// before it sent any byte.
///
pub fn dispatch_send(
    backend: &NetBackend,
    endpoints: &EndpointTable,
    calls: &Arc<CallTable>,
    source: MessageSender,
    syscall_msg: SystemCallMessage,
    data: &[u8],
) -> Option<Message> {
    let tid: ThreadIdentifier = source.tid;
    let request: SendSocketRequest = SendSocketRequest::from_bytes(syscall_msg.payload);
    let call: Call = calls.claim(CallKey::new(source, syscall_msg.request_id()));
    do_send(backend, endpoints, &call, tid, request, data)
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
/// - `calls`: Calls in flight that their guest thread can cancel.
/// - `source`: The message source (identifies the calling thread).
/// - `syscall_msg`: The parsed `SendToSocketRequest` system call message.
/// - `data`: The datagram payload pulled from the caller.
///
/// # Returns
///
/// The response message to send back to the guest, or `None` if the guest cancelled the call
/// before it sent any byte.
///
pub fn dispatch_sendto(
    backend: &NetBackend,
    filter: &HostFilter,
    endpoints: &EndpointTable,
    calls: &Arc<CallTable>,
    source: MessageSender,
    syscall_msg: SystemCallMessage,
    data: &[u8],
) -> Option<Message> {
    let tid: ThreadIdentifier = source.tid;
    let request: SendToSocketRequest = SendToSocketRequest::from_bytes(syscall_msg.payload);
    let call: Call = calls.claim(CallKey::new(source, syscall_msg.request_id()));
    do_sendto(backend, filter, endpoints, &call, tid, request, data)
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

/// Returns whether the egress policy `filter` permits the endpoint `info` to reach `address`.
///
/// The rules name IPv4 destinations, so the IPv4 destination of an IPv4 endpoint is matched
/// against them with the transport of the endpoint. Anything else is permitted only when the
/// policy is allow-all: an IPv6 endpoint, which can reach IPv4 destinations through mapped
/// addresses, a Unix endpoint, an `AF_UNIX` destination, which leads to host-local sockets, a
/// destination that the guest does not interpret, such as an IPv6 one, and `0.0.0.0`, which Linux
/// sends to the address that the socket is bound to, which a `bind()` on another thread can
/// change, or else to the loopback address.
fn permits(filter: &HostFilter, info: EndpointInfo, address: &SocketAddress) -> bool {
    match (info.domain(), SocketAddr::try_from(address)) {
        (AddressFamily::Inet, Ok(SocketAddr::V4(addr))) if addr.addr().octets() != [0; 4] => {
            filter.permits_endpoint(info.transport(), addr.addr().octets(), addr.port())
        },
        _ => filter.is_allow_all(),
    }
}

///
/// # Description
///
/// Decodes the address that a request carries.
///
/// # Parameters
///
/// - `call`: Name of the call that the request is for.
/// - `tid`: Thread that issued the request.
/// - `address`: Result of decoding the address.
///
/// # Returns
///
/// On success, this function returns the address. On failure, it returns the error response
/// instead.
///
fn decode_address(
    call: &str,
    tid: ThreadIdentifier,
    address: Result<SocketAddress, Error>,
) -> Result<SocketAddress, Message> {
    address.map_err(|error| {
        error!("networkd::{call}(): {error:?} (tid={tid:?})");
        build_error(tid, error.code)
    })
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

/// Answers a poll of the socket named in `request`: at once, or else as `call`, once one of the
/// events can complete, unless the guest cancels the call first, which is then not answered.
fn do_poll(
    backend: &NetBackend,
    endpoints: &EndpointTable,
    call: Option<&Call>,
    tid: ThreadIdentifier,
    request: PollSocketRequest,
) -> Option<Message> {
    let pinned: Result<PinnedEndpoint<'_>, ErrorCode> = match call {
        Some(call) => {
            endpoints.pin_with(backend, to_host_fd(request.sockfd()), call.cancellation())
        },
        None => endpoints.pin(backend, to_host_fd(request.sockfd())),
    };
    let response: Message = match pinned {
        // A descriptor that names no endpoint is invalid, as `poll()` reports it on the host.
        Err(_) => PollSocketResponse::build(tid, POLLNVAL),
        Ok(endpoint) => {
            let wait: Option<&Cancellation> = call.map(|_| endpoint.cancellation());
            match backend.poll_socket(endpoint.fd(), request.events(), wait) {
                // So is a descriptor that the guest closed meanwhile.
                _ if endpoint.is_closed() => PollSocketResponse::build(tid, POLLNVAL),
                Ok(revents) => PollSocketResponse::build(tid, revents),
                Err(NetError::Interrupted) => build_error(tid, ErrorCode::Interrupted),
                Err(NetError::Errno(code)) => build_error(tid, code),
            }
        },
    };
    match call {
        Some(call) => answer(call, response),
        None => Some(response),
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
    ingress: HostIngress,
    endpoints: &EndpointTable,
    tid: ThreadIdentifier,
    request: BindSocketRequest,
) -> Message {
    trace!("networkd::bind(): tid={tid:?}, request={request:?}");
    let address: SocketAddress = match decode_address("bind", tid, request.address()) {
        Ok(address) => address,
        Err(response) => return response,
    };
    // Pin the endpoint, so that the check and the bind apply to the same socket even if the guest
    // closes its descriptor concurrently.
    let endpoint: PinnedEndpoint<'_> = match endpoints.pin(backend, to_host_fd(request.sockfd)) {
        Ok(endpoint) => endpoint,
        Err(code) => return build_error(tid, code),
    };
    // Enforce the host ingress policy, since a bind can expose an endpoint that the host reaches,
    // such as a UDP socket bound to a port or a Unix socket bound to a path.
    let info: EndpointInfo = endpoint.info();
    if !ingress.permits_bind(info.domain(), info.transport(), &address) {
        trace!("networkd::bind(): address denied by host ingress policy");
        return build_error(tid, ErrorCode::PermissionDenied);
    }
    // A bind() may change the local address of the socket (see do_listen()).
    let _address: Option<RwLockReadGuard<'_, ()>> = endpoint.address_lock().read().ok();
    match endpoint.complete(backend.bind(endpoint.fd(), &address)) {
        Ok(()) => BindSocketResponse::build(tid),
        Err(NetError::Interrupted) => build_error(tid, ErrorCode::Interrupted),
        Err(NetError::Errno(code)) => build_error(tid, code),
    }
}

fn do_connect(
    backend: &NetBackend,
    filter: &HostFilter,
    endpoints: &EndpointTable,
    call: &Call,
    tid: ThreadIdentifier,
    request: ConnectSocketRequest,
) -> Option<Message> {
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
    // Reject malformed addresses before the check: an address carries its length,
    // which decoding validates against its family.
    let address: SocketAddress = match decode_address("connect", tid, request.address()) {
        Ok(address) => address,
        Err(response) => return answer(call, response),
    };
    // Pin the endpoint, so that the check and the connect apply to the same socket even if the
    // guest closes its descriptor concurrently.
    let endpoint: PinnedEndpoint<'_> =
        match endpoints.pin_with(backend, to_host_fd(request.sockfd), call.cancellation()) {
            Ok(endpoint) => endpoint,
            Err(code) => return answer(call, build_error(tid, code)),
        };
    if !permits(filter, endpoint.info(), &address) {
        trace!("networkd::connect(): destination denied by host egress filter");
        return answer(call, build_error(tid, ErrorCode::PermissionDenied));
    }
    // A connect() may change the local address of the socket (see do_listen()).
    let _address: Option<RwLockReadGuard<'_, ()>> = endpoint.address_lock().read().ok();
    let connected: Result<(), NetError> =
        backend.connect(endpoint.fd(), &address, Some(endpoint.cancellation()));
    let response: Message = match endpoint.complete(connected) {
        Ok(()) => ConnectSocketResponse::build(tid),
        Err(NetError::Interrupted) => build_error(tid, ErrorCode::Interrupted),
        Err(NetError::Errno(code)) => build_error(tid, code),
    };
    // A connection that started before the cancellation goes on in the background, as POSIX
    // requires.
    answer(call, response)
}

fn do_listen(
    backend: &NetBackend,
    ingress: HostIngress,
    endpoints: &EndpointTable,
    tid: ThreadIdentifier,
    request: ListenSocketRequest,
) -> Message {
    trace!("networkd::listen(): tid={tid:?}, request={request:?}");
    let endpoint: PinnedEndpoint<'_> = match endpoints.pin(backend, to_host_fd(request.sockfd)) {
        Ok(endpoint) => endpoint,
        Err(code) => return build_error(tid, code),
    };
    // Enforce the host ingress policy, since listening exposes the socket to the host at the
    // address to which it is bound. An unbound socket would be bound to the wildcard address, and
    // a socket that the host cannot name is not exposed. A bind(), connect() or shutdown() may
    // move the address to the wildcard one on Linux, so the check excludes them until the listen
    // returns, and fails while one runs, as listen() does on Linux while the socket connects.
    let address: Option<RwLockWriteGuard<'_, ()>> = endpoint.address_lock().try_write().ok();
    if ingress == HostIngress::Loopback && address.is_none() {
        trace!("networkd::listen(): the address of the socket is changing");
        return build_error(tid, ErrorCode::InvalidArgument);
    }
    let permitted: bool = ingress == HostIngress::Any
        || backend
            .getsockname(endpoint.fd())
            .is_ok_and(|local| ingress.permits_listen(endpoint.info().domain(), &local));
    if !permitted {
        trace!("networkd::listen(): denied by host ingress policy");
        return build_error(tid, ErrorCode::PermissionDenied);
    }
    match endpoint.complete(backend.listen(endpoint.fd(), request.backlog)) {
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
        Ok(addr) => GetPeerNameResponse::build(tid, &addr),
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
        Ok(addr) => GetSockNameResponse::build(tid, &addr),
        Err(NetError::Interrupted) => build_error(tid, ErrorCode::Interrupted),
        Err(NetError::Errno(code)) => build_error(tid, code),
    }
}

fn do_accept(
    backend: &NetBackend,
    endpoints: &EndpointTable,
    call: &Call,
    tid: ThreadIdentifier,
    request: AcceptSocketRequest,
) -> Option<Message> {
    trace!("networkd::accept(): tid={tid:?}, request={request:?}");
    let endpoint: PinnedEndpoint<'_> =
        match endpoints.pin_with(backend, to_host_fd(request.sockfd), call.cancellation()) {
            Ok(endpoint) => endpoint,
            Err(code) => return answer(call, build_error(tid, code)),
        };
    let accepted: Result<(i32, SocketAddress), NetError> =
        endpoint.complete_accept(backend.accept(endpoint.fd(), Some(endpoint.cancellation())));
    if !call.finish() {
        // A cancelled call accepts no connection, so this only guards against a leak.
        if let Ok((new_sockfd, _)) = accepted
            && let Err(error) = backend.close(new_sockfd)
        {
            error!("networkd::accept(): failed to close socket (fd={new_sockfd}, {error:?})");
        }
        trace!("networkd::accept(): cancelled (tid={tid:?})");
        return None;
    }
    Some(match accepted {
        Ok((new_sockfd, addr)) => {
            // An accepted socket has the domain, type, and protocol of its listening socket.
            endpoints.insert(new_sockfd, endpoint.info());
            AcceptSocketResponse::build(tid, to_guest_fd(new_sockfd), &addr)
        },
        Err(NetError::Interrupted) => build_error(tid, ErrorCode::Interrupted),
        Err(NetError::Errno(code)) => build_error(tid, code),
    })
}

/// Returns `response`, the answer to `call`, unless the guest cancelled the call, which is then not
/// answered (see the `calls` module).
fn answer(call: &Call, response: Message) -> Option<Message> {
    if call.finish() {
        return Some(response);
    }
    trace!("networkd: call cancelled, not answered");
    None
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
        backend.recv_part(fd, &mut buffer, recv_len, request.flags, request.continues(), Some(wait))
    }) {
        Ok((count, more)) => {
            // Trim the buffer to the bytes actually received so the bulk transfer carries only
            // the received payload.
            buffer.truncate(count as usize);
            (ReceiveSocketResponse::build(tid, count as u32, more), buffer)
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
    let endpoint: PinnedEndpoint<'_> = match endpoints.pin(backend, to_host_fd(request.sockfd)) {
        Ok(endpoint) => endpoint,
        Err(code) => return build_error(tid, code),
    };
    // A shutdown() may change the local address of the socket (see do_listen()).
    let _address: Option<RwLockReadGuard<'_, ()>> = endpoint.address_lock().read().ok();
    match endpoint.complete(backend.shutdown(endpoint.fd(), how)) {
        Ok(()) => ShutdownSocketResponse::build(tid),
        Err(NetError::Interrupted) => build_error(tid, ErrorCode::Interrupted),
        Err(NetError::Errno(code)) => build_error(tid, code),
    }
}

fn do_send(
    backend: &NetBackend,
    endpoints: &EndpointTable,
    call: &Call,
    tid: ThreadIdentifier,
    request: SendSocketRequest,
    data: &[u8],
) -> Option<Message> {
    trace!("networkd::send(): tid={tid:?}, request={request:?}, data.len={}", data.len());
    let count: usize = { request.count } as usize;
    if data.len() != count {
        return answer(call, build_error(tid, ErrorCode::InvalidArgument));
    }

    let endpoint: PinnedEndpoint<'_> =
        match endpoints.pin_with(backend, to_host_fd(request.sockfd), call.cancellation()) {
            Ok(endpoint) => endpoint,
            Err(code) => return answer(call, build_error(tid, code)),
        };
    // A cancellation that comes after the first bytes stops the send, which then returns their
    // count, and is answered (see the `calls` module).
    let sent: Result<isize, NetError> =
        backend.send(endpoint.fd(), data, count, request.flags, Some(endpoint.cancellation()));
    let response: Message = match endpoint.complete(sent) {
        Ok(count) => SendSocketResponse::build(tid, count as i32),
        Err(NetError::Interrupted) => build_error(tid, ErrorCode::Interrupted),
        Err(NetError::Errno(code)) => build_error(tid, code),
    };
    answer(call, response)
}

fn do_sendto(
    backend: &NetBackend,
    filter: &HostFilter,
    endpoints: &EndpointTable,
    call: &Call,
    tid: ThreadIdentifier,
    request: SendToSocketRequest,
    data: &[u8],
) -> Option<Message> {
    trace!("networkd::sendto(): tid={tid:?}, request={request:?}, data.len={}", data.len());
    // Enforce host egress policy before sending to an explicit destination. This mirrors the
    // check performed by `do_connect()`: a `sendto()` to an arbitrary address is equivalent to a
    // `connect()` followed by a `send()`, so the same unbypassable boundary applies, on a pinned
    // endpoint as well (see `permits()`). A `sendmsg()` with a destination reaches the daemon as a
    // `sendto()` request, so this check covers it too.
    let address: SocketAddress = match decode_address("sendto", tid, request.address()) {
        Ok(address) => address,
        Err(response) => return answer(call, response),
    };
    let endpoint: PinnedEndpoint<'_> =
        match endpoints.pin_with(backend, to_host_fd(request.sockfd), call.cancellation()) {
            Ok(endpoint) => endpoint,
            Err(code) => return answer(call, build_error(tid, code)),
        };
    if !permits(filter, endpoint.info(), &address) {
        trace!("networkd::sendto(): destination denied by host egress filter");
        return answer(call, build_error(tid, ErrorCode::PermissionDenied));
    }
    let sent: Result<isize, NetError> = backend.sendto(
        endpoint.fd(),
        data,
        data.len(),
        request.flags,
        &address,
        Some(endpoint.cancellation()),
    );
    let response: Message = match endpoint.complete(sent) {
        Ok(count) => SendToSocketResponse::build(tid, count as i32),
        Err(NetError::Interrupted) => build_error(tid, ErrorCode::Interrupted),
        Err(NetError::Errno(code)) => build_error(tid, code),
    };
    answer(call, response)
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
        let continues: bool = request.continues();
        backend.recvfrom_part(fd, &mut buffer, recv_len, request.flags, continues, Some(wait))
    }) {
        Ok((count, addr, more)) => {
            // Trim the buffer to the bytes actually received so the bulk transfer carries only
            // the datagram payload.
            buffer.truncate(count as usize);
            (ReceiveFromSocketResponse::build(tid, count as u32, &addr, more), buffer)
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
