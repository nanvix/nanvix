// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Modules
//==================================================================================================

mod sockopt;

//==================================================================================================
// Imports
//==================================================================================================

use self::sockopt::Timeout;
use crate::{
    calls::{
        Call,
        CallKey,
        CallTable,
    },
    destinations::{
        DestinationTable,
        Peer,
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
    Transport,
    cancel::Cancellation,
    error::NetError,
};
use ::std::{
    net::IpAddr,
    sync::{
        Arc,
        PoisonError,
        RwLock,
        RwLockReadGuard,
        RwLockWriteGuard,
    },
    time::{
        Duration,
        Instant,
    },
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
use ::sysapi::{
    ffi::c_short,
    netinet_in::{
        message_flags,
        sockaddr_in,
        sockaddr_in6,
    },
    poll::poll_errors::POLLNVAL,
};
use ::syscall::{
    SOCKET_FD_BASE,
    SystemCallMessage,
    SystemCallMessageKind,
    netinet::in_::Protocol,
    poll::socket_message::{
        PollSocketRequest,
        PollSocketResponse,
        WaitBudget,
    },
    sys::socket::{
        AddressFamily,
        Shutdown,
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
// Constants
//==================================================================================================

/// Size of a buffer that holds any UDP datagram whole.
const MAX_DATAGRAM_SIZE: usize = 64 * 1024;

/// Most datagrams that a receive that does not wait discards (see `receive_replies()`).
pub(crate) const MAX_DISCARDS: usize = 64;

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
            | SystemCallMessageKind::SocketOptionRequest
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
/// Determines whether the host runtime must handle a networking system call message in the order
/// in which the guest sent its messages, before the next one (see
/// [`crate::NetworkDaemon::is_handled_in_order`]). These requests never block.
///
pub fn is_handled_in_order(kind: &SystemCallMessageKind) -> bool {
    matches!(kind, SystemCallMessageKind::SocketCancelRequest | SystemCallMessageKind::CloseRequest)
}

///
/// # Description
///
/// Returns the timeout of its socket that bounds the cancellable call that a networking system call
/// message starts, if any, which the call captures once, when it is admitted (see the `calls`
/// module): the receive timeout for an `accept()` and the first wait of a receive, the send timeout
/// for a `connect()` and a send, and what the receive may still wait for its later waits.
///
pub fn call_timeout(
    endpoints: &EndpointTable,
    syscall_msg: &SystemCallMessage,
) -> Option<Duration> {
    let (sockfd, timeout): (i32, Timeout) = match syscall_msg.kind() {
        SystemCallMessageKind::AcceptSocketRequest => {
            (AcceptSocketRequest::from_bytes(syscall_msg.payload).sockfd, Timeout::Receive)
        },
        SystemCallMessageKind::ConnectSocketRequest => {
            (ConnectSocketRequest::from_bytes(syscall_msg.payload).sockfd, Timeout::Send)
        },
        SystemCallMessageKind::SendSocketRequest => {
            (SendSocketRequest::from_bytes(syscall_msg.payload).sockfd, Timeout::Send)
        },
        SystemCallMessageKind::SendToSocketRequest => {
            (SendToSocketRequest::from_bytes(syscall_msg.payload).sockfd, Timeout::Send)
        },
        SystemCallMessageKind::PollSocketRequest => {
            let request: PollSocketRequest = PollSocketRequest::from_bytes(syscall_msg.payload);
            match request.budget() {
                WaitBudget::Initial => (request.sockfd(), Timeout::Receive),
                WaitBudget::Left(left) => return left,
            }
        },
        _ => return None,
    };
    endpoints
        .update(to_host_fd(sockfd), |info| sockopt::recorded_timeout(*info, timeout))
        .ok()
        .flatten()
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
/// - `ingress`: Host ingress policy applied to guest `bind()` and `listen()` calls, and to the
///   datagrams that UDP sockets receive.
/// - `endpoints`: Host endpoints that the daemon created for the guest.
/// - `destinations`: Recent destinations of the datagram sockets.
/// - `calls`: Calls in flight that their guest thread can cancel.
/// - `source`: The message source (identifies the calling thread).
/// - `syscall_msg`: The parsed system call message.
///
/// # Returns
///
/// The response message on success. Returns `None` if the message source has no thread
/// identifier, if the message is not a networking message, or if the guest cancelled the call.
///
#[allow(clippy::too_many_arguments)]
pub fn dispatch_message(
    backend: &NetBackend,
    filter: &HostFilter,
    ingress: HostIngress,
    endpoints: &EndpointTable,
    destinations: &DestinationTable,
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
            let timeout = || call_timeout(endpoints, &syscall_msg);
            let call: Call = calls.claim(CallKey::new(source, syscall_msg.request_id()), timeout);
            do_accept(backend, endpoints, &call, tid, request)
        },
        SystemCallMessageKind::BindSocketRequest => {
            let request: BindSocketRequest = BindSocketRequest::from_bytes(syscall_msg.payload);
            Some(do_bind(backend, ingress, endpoints, destinations, tid, request))
        },
        SystemCallMessageKind::CloseRequest => {
            let request: CloseRequest = CloseRequest::from_bytes(syscall_msg.payload);
            Some(do_close(backend, endpoints, destinations, tid, request))
        },
        SystemCallMessageKind::ConnectSocketRequest => {
            let request: ConnectSocketRequest =
                ConnectSocketRequest::from_bytes(syscall_msg.payload);
            let timeout = || call_timeout(endpoints, &syscall_msg);
            let call: Call = calls.claim(CallKey::new(source, syscall_msg.request_id()), timeout);
            do_connect(backend, filter, ingress, endpoints, destinations, &call, tid, request)
        },
        SystemCallMessageKind::CreateSocketPairRequest => {
            let request: CreateSocketPairRequest =
                CreateSocketPairRequest::from_bytes(syscall_msg.payload);
            Some(do_socketpair(backend, endpoints, tid, request))
        },
        SystemCallMessageKind::CreateSocketRequest => {
            let request: CreateSocketRequest = CreateSocketRequest::from_bytes(syscall_msg.payload);
            Some(do_socket(backend, endpoints, destinations, tid, request))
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
        SystemCallMessageKind::SocketOptionRequest => {
            Some(sockopt::do_sockopt(backend, ingress, endpoints, tid, syscall_msg.payload))
        },
        SystemCallMessageKind::PollSocketRequest => {
            let request: PollSocketRequest = PollSocketRequest::from_bytes(syscall_msg.payload);
            let call: Option<Call> = request.waits().then(|| {
                let timeout = || call_timeout(endpoints, &syscall_msg);
                calls.claim(CallKey::new(source, syscall_msg.request_id()), timeout)
            });
            do_poll(backend, endpoints, call.as_ref(), tid, request)
        },
        SystemCallMessageKind::SocketCancelRequest => {
            let target: RequestIdentifier = SocketCancel::target(&syscall_msg.payload);
            let if_timed: bool = SocketCancel::if_timed(&syscall_msg.payload);
            let cancelled: bool = calls.cancel_with(CallKey::new(source, target), if_timed);
            trace!(
                "networkd::cancel(): tid={tid:?}, sockfd={}, request_id={}, if_timed={if_timed}, \
                 cancelled={cancelled}",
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
    let timeout = || call_timeout(endpoints, &syscall_msg);
    let call: Call = calls.claim(CallKey::new(source, syscall_msg.request_id()), timeout);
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
/// - `ingress`: Host ingress policy, which decides whether the socket records its destination.
/// - `endpoints`: Host endpoints that the daemon created for the guest.
/// - `destinations`: Recent destinations of the datagram sockets.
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
#[allow(clippy::too_many_arguments)]
pub fn dispatch_sendto(
    backend: &NetBackend,
    filter: &HostFilter,
    ingress: HostIngress,
    endpoints: &EndpointTable,
    destinations: &DestinationTable,
    calls: &Arc<CallTable>,
    source: MessageSender,
    syscall_msg: SystemCallMessage,
    data: &[u8],
) -> Option<Message> {
    let tid: ThreadIdentifier = source.tid;
    let request: SendToSocketRequest = SendToSocketRequest::from_bytes(syscall_msg.payload);
    let timeout = || call_timeout(endpoints, &syscall_msg);
    let call: Call = calls.claim(CallKey::new(source, syscall_msg.request_id()), timeout);
    do_sendto(backend, filter, ingress, endpoints, destinations, &call, tid, request, data)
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
/// - `ingress`: Host ingress policy, which decides which datagrams the socket receives.
/// - `endpoints`: Host endpoints that the daemon created for the guest.
/// - `destinations`: Recent destinations of the datagram sockets.
/// - `source`: The message source (identifies the calling thread).
/// - `syscall_msg`: The parsed `ReceiveFromSocketRequest` system call message.
///
/// # Returns
///
/// A tuple with the response message and the datagram payload to push back to the guest.
///
pub fn dispatch_recvfrom(
    backend: &NetBackend,
    ingress: HostIngress,
    endpoints: &EndpointTable,
    destinations: &DestinationTable,
    source: MessageSender,
    syscall_msg: SystemCallMessage,
) -> (Message, Vec<u8>) {
    let tid: ThreadIdentifier = source.tid;
    let request: ReceiveFromSocketRequest =
        ReceiveFromSocketRequest::from_bytes(syscall_msg.payload);
    do_recvfrom(backend, ingress, endpoints, destinations, tid, request)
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
/// - `ingress`: Host ingress policy, which decides which datagrams the socket receives.
/// - `endpoints`: Host endpoints that the daemon created for the guest.
/// - `destinations`: Recent destinations of the datagram sockets.
/// - `source`: The message source (identifies the calling thread).
/// - `syscall_msg`: The parsed `ReceiveSocketRequest` system call message.
///
/// # Returns
///
/// A tuple with the response message and the payload to push back to the guest.
///
pub fn dispatch_recv(
    backend: &NetBackend,
    ingress: HostIngress,
    endpoints: &EndpointTable,
    destinations: &DestinationTable,
    source: MessageSender,
    syscall_msg: SystemCallMessage,
) -> (Message, Vec<u8>) {
    let tid: ThreadIdentifier = source.tid;
    let request: ReceiveSocketRequest = ReceiveSocketRequest::from_bytes(syscall_msg.payload);
    do_recv(backend, ingress, endpoints, destinations, tid, request)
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
/// The IPv4 or IPv6 destination of an IPv4 or IPv6 endpoint is matched against the rules with the
/// transport of the endpoint, an IPv4-mapped IPv6 one as the IPv4 address that it maps, which a
/// dual-stack IPv6 socket reaches through it (see [`HostFilter::permits_endpoint`]). Anything else
/// is permitted only when the policy is allow-all: a Unix endpoint, an `AF_UNIX` destination, which
/// leads to host-local sockets, a destination that the guest does not interpret, and an
/// unspecified address (`0.0.0.0`, `::`, or `::ffff:0.0.0.0`), which Linux sends to the local host,
/// at an address that depends on the address that the socket is bound to, which a `bind()` on
/// another thread can change.
fn permits(filter: &HostFilter, info: EndpointInfo, address: &SocketAddress) -> bool {
    match (info.domain(), ip_destination(address)) {
        (AddressFamily::Inet | AddressFamily::Inet6, Some((addr, port)))
            if !addr.is_unspecified() =>
        {
            filter.permits_endpoint(info.transport(), addr, port)
        },
        _ => filter.is_allow_all(),
    }
}

/// Returns the IP address and the port of the IPv4 or IPv6 socket address `address`, an
/// IPv4-mapped IPv6 address as the IPv4 address that it maps, or `None` for an address of another
/// family.
fn ip_destination(address: &SocketAddress) -> Option<(IpAddr, u16)> {
    if let Ok(address) = sockaddr_in::try_from(address) {
        // The address is in network byte order, so its bytes in memory are its octets.
        let addr: IpAddr = IpAddr::from(address.sin_addr.s_addr.to_ne_bytes());
        return Some((addr, u16::from_be(address.sin_port)));
    }
    let address: sockaddr_in6 = sockaddr_in6::try_from(address).ok()?;
    let addr: IpAddr = IpAddr::from(address.sin6_addr.s6_addr).to_canonical();
    Some((addr, u16::from_be(address.sin6_port)))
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
    destinations: &DestinationTable,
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
            // The descriptor may name a socket that the guest closed while a call recorded a
            // destination on it, which the new socket must not inherit.
            destinations.forget(sockfd);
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
        Err(_) => PollSocketResponse::build(tid, POLLNVAL, None),
        Ok(endpoint) => {
            // A poll that waits is the wait of a receive of the guest, which does not wait
            // otherwise. The receive timeout bounds all the waits of a receive together: the first
            // one captures it, and the others wait only for what the earlier ones left of it (see
            // `call_timeout()`).
            let timeout: Option<Duration> = call.and_then(Call::timeout);
            let wait: Option<&Cancellation> = call.map(|call| {
                call.time_out();
                endpoint.cancellation()
            });
            let start: Instant = Instant::now();
            let polled: Result<c_short, NetError> =
                backend.poll_socket(endpoint.fd(), request.events(), wait);
            let left: Option<Duration> =
                timeout.map(|timeout| timeout.saturating_sub(start.elapsed()));
            match polled {
                // So is a descriptor that the guest closed meanwhile.
                _ if endpoint.is_closed() => PollSocketResponse::build(tid, POLLNVAL, left),
                Ok(revents) => PollSocketResponse::build(tid, revents, left),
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
    destinations: &DestinationTable,
    tid: ThreadIdentifier,
    request: CloseRequest,
) -> Message {
    let fd: i32 = to_host_fd(request.fd);
    trace!("networkd::close(): tid={tid:?}, fd={fd}");
    // Once the socket is closed, the host may hand its descriptor out to a new socket, whose
    // sources the socket must not forget then.
    destinations.forget(fd);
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
    destinations: &DestinationTable,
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
    // A bind() may change the local address of the socket (see do_listen()), and the binds of a
    // datagram socket also update its exposure (see below).
    let filtered: bool = receives_replies_only(ingress, info);
    let _address: AddressHold<'_> = hold_address(&endpoint, filtered);
    // Only a bind exposes a datagram socket, at an address at which a stream socket may listen,
    // such as a loopback address under `loopback`: the socket receives nothing before it is bound,
    // and only another bind, once a disconnection released its port, changes its address then. A
    // connect() to a loopback peer also gives a loopback address to a socket that a send bound to
    // the wildcard address on Linux, but the datagrams that any host sent it before stay queued.
    // So a bind ends the exposure while it runs, and then starts it if it bound the socket to such
    // an address, or restores it if it failed, which leaves the address of the socket unchanged.
    let exposed: bool = filtered && ingress.permits_listen(info.domain(), &address);
    let previously: bool = destinations.expose(endpoint.fd(), false);
    let bound: Result<(), NetError> = endpoint.complete(backend.bind(endpoint.fd(), &address));
    destinations.expose(endpoint.fd(), if bound.is_ok() { exposed } else { previously });
    match bound {
        Ok(()) => BindSocketResponse::build(tid),
        Err(NetError::Interrupted) => build_error(tid, ErrorCode::Interrupted),
        Err(NetError::Errno(code)) => build_error(tid, code),
    }
}

#[allow(clippy::too_many_arguments)]
fn do_connect(
    backend: &NetBackend,
    filter: &HostFilter,
    ingress: HostIngress,
    endpoints: &EndpointTable,
    destinations: &DestinationTable,
    call: &Call,
    tid: ThreadIdentifier,
    request: ConnectSocketRequest,
) -> Option<Message> {
    trace!("networkd::connect(): tid={tid:?}, request={request:?}");
    // Enforce host egress policy before performing the real connect. The guest
    // never makes the syscall itself, so refusing here is an unbypassable
    // boundary.
    //
    // IPv4 and IPv6 destinations of IPv4 and IPv6 sockets are matched against the
    // filter, with the transport of the socket, an IPv4-mapped destination as the
    // IPv4 one that it maps (see `permits()`). Any other socket or destination
    // (e.g. AF_UNIX, which would otherwise let a guest reach host-local sockets)
    // cannot be evaluated by the filter, so it is denied whenever the policy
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
    // A connect() may change the local address of the socket (see do_listen()), and the connect()
    // calls of a datagram socket also update its peer.
    let filtered: bool = receives_replies_only(ingress, endpoint.info());
    let _address: AddressHold<'_> = hold_address(&endpoint, filtered);
    // The peer of a datagram socket replies to it, however many destinations it sends to, as soon
    // as it is connected, and a connect() that fails leaves the socket with its previous peer.
    let local = || backend.getsockname(endpoint.fd()).ok();
    let previous: Option<Option<Peer>> =
        filtered.then(|| destinations.connect(endpoint.fd(), &address, local));
    call.time_out();
    let connected: Result<(), NetError> =
        backend.connect(endpoint.fd(), &address, Some(endpoint.cancellation()));
    if let (Some(previous), Err(_)) = (previous, &connected) {
        destinations.restore_peer(endpoint.fd(), previous);
    }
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
    call.time_out();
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
            match sockopt::inherit(backend, endpoints, endpoint.fd(), new_sockfd) {
                Ok(info) => {
                    endpoints.insert(new_sockfd, info);
                    AcceptSocketResponse::build(tid, to_guest_fd(new_sockfd), &addr)
                },
                Err(code) => build_error(tid, code),
            }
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
    ingress: HostIngress,
    endpoints: &EndpointTable,
    destinations: &DestinationTable,
    tid: ThreadIdentifier,
    request: ReceiveSocketRequest,
) -> (Message, Vec<u8>) {
    trace!("networkd::recv(): tid={tid:?}, request={request:?}");
    let recv_len: usize =
        core::cmp::min(ReceiveSocketResponse::MAX_DATA_SIZE, request.count as usize);
    let mut buffer: Vec<u8> = vec![0u8; recv_len];
    let endpoint: PinnedEndpoint<'_> = match endpoints.pin(backend, to_host_fd(request.sockfd)) {
        Ok(endpoint) => endpoint,
        Err(code) => return (build_error(tid, code), Vec::new()),
    };
    sockopt::time_out(&endpoint, Timeout::Receive);
    let received: Result<(isize, bool), NetError> =
        if receives_replies_only(ingress, endpoint.info()) {
            // A datagram never leaves more to receive.
            receive_replies(backend, destinations, &endpoint, &mut buffer, request.flags)
                .map(|(count, _)| (count, false))
        } else {
            let wait: Option<&Cancellation> = Some(endpoint.cancellation());
            let (flags, continues): (i32, bool) = (request.flags, request.continues());
            backend.recv_part(endpoint.fd(), &mut buffer, recv_len, flags, continues, wait)
        };
    match endpoint.complete(received) {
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
    let length: usize = { request.length } as usize;
    if (data.len() != count) || (length < count) {
        return answer(call, build_error(tid, ErrorCode::InvalidArgument));
    }

    let endpoint: PinnedEndpoint<'_> =
        match endpoints.pin_with(backend, to_host_fd(request.sockfd), call.cancellation()) {
            Ok(endpoint) => endpoint,
            Err(code) => return answer(call, build_error(tid, code)),
        };
    // A datagram is sent all at once, so a payload that is not the whole message is refused before
    // any byte is sent, and the guest sends the message again whole.
    if (length > count) && (endpoint.info().typ() != SocketType::Stream) {
        trace!("networkd::send(): datagram did not arrive whole (count={count}, length={length})");
        return answer(call, build_error(tid, ErrorCode::MessageTooLong));
    }
    // A cancellation that comes after the first bytes stops the send, which then returns their
    // count, and is answered (see the `calls` module).
    call.time_out();
    let sent: Result<isize, NetError> =
        backend.send(endpoint.fd(), data, count, request.flags, Some(endpoint.cancellation()));
    let response: Message = match endpoint.complete(sent) {
        Ok(count) => SendSocketResponse::build(tid, count as i32),
        Err(NetError::Interrupted) => build_error(tid, ErrorCode::Interrupted),
        Err(NetError::Errno(code)) => build_error(tid, code),
    };
    answer(call, response)
}

#[allow(clippy::too_many_arguments)]
fn do_sendto(
    backend: &NetBackend,
    filter: &HostFilter,
    ingress: HostIngress,
    endpoints: &EndpointTable,
    destinations: &DestinationTable,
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
    // The destination may reply before the send returns, but a send that fails leaves the
    // destinations of the socket as they were.
    let local = || backend.getsockname(endpoint.fd()).ok();
    let pending: Option<Peer> = receives_replies_only(ingress, endpoint.info())
        .then(|| destinations.send(endpoint.fd(), &address, local))
        .flatten();
    call.time_out();
    let sent: Result<isize, NetError> = backend.sendto(
        endpoint.fd(),
        data,
        data.len(),
        request.flags,
        &address,
        Some(endpoint.cancellation()),
    );
    if let Some(peer) = pending {
        destinations.sent(endpoint.fd(), peer, sent.is_ok());
    }
    let response: Message = match endpoint.complete(sent) {
        Ok(count) => SendToSocketResponse::build(tid, count as i32),
        Err(NetError::Interrupted) => build_error(tid, ErrorCode::Interrupted),
        Err(NetError::Errno(code)) => build_error(tid, code),
    };
    answer(call, response)
}

fn do_recvfrom(
    backend: &NetBackend,
    ingress: HostIngress,
    endpoints: &EndpointTable,
    destinations: &DestinationTable,
    tid: ThreadIdentifier,
    request: ReceiveFromSocketRequest,
) -> (Message, Vec<u8>) {
    trace!("networkd::recvfrom(): tid={tid:?}, request={request:?}");
    let recv_len: usize =
        core::cmp::min(ReceiveFromSocketResponse::MAX_DATA_SIZE, request.count as usize);
    let mut buffer: Vec<u8> = vec![0u8; recv_len];
    let endpoint: PinnedEndpoint<'_> = match endpoints.pin(backend, to_host_fd(request.sockfd)) {
        Ok(endpoint) => endpoint,
        Err(code) => return (build_error(tid, code), Vec::new()),
    };
    sockopt::time_out(&endpoint, Timeout::Receive);
    let received: Result<(isize, SocketAddress, bool), NetError> =
        if receives_replies_only(ingress, endpoint.info()) {
            // A datagram never leaves more to receive.
            receive_replies(backend, destinations, &endpoint, &mut buffer, request.flags)
                .map(|(count, source)| (count, source, false))
        } else {
            let wait: Option<&Cancellation> = Some(endpoint.cancellation());
            let (flags, continues): (i32, bool) = (request.flags, request.continues());
            backend.recvfrom_part(endpoint.fd(), &mut buffer, recv_len, flags, continues, wait)
        };
    match endpoint.complete(received) {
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

/// A hold of the address lock of a socket (see `do_listen()`): shared, or exclusive.
type AddressHold<'a> = (Option<RwLockReadGuard<'a, ()>>, Option<RwLockWriteGuard<'a, ()>>);

/// Holds the address lock of the socket of `endpoint` (see `do_listen()`) for a call that may
/// change its address: shared with the other ones, or, if `exclusive`, for a call that also
/// updates the sources of a datagram socket (see the `destinations` module), so that two such
/// calls never interleave their updates. The calls on a datagram socket return at once, so the
/// wait for an exclusive hold is short.
fn hold_address<'a>(endpoint: &'a PinnedEndpoint<'_>, exclusive: bool) -> AddressHold<'a> {
    let lock: &RwLock<()> = endpoint.address_lock();
    if exclusive {
        (None, Some(lock.write().unwrap_or_else(PoisonError::into_inner)))
    } else {
        (lock.read().ok(), None)
    }
}

/// Returns whether the ingress policy `ingress` lets the socket of `info` receive only the replies
/// to its own traffic (see the `destinations` module): a UDP socket, unless the policy exposes
/// every endpoint.
fn receives_replies_only(ingress: HostIngress, info: EndpointInfo) -> bool {
    ingress != HostIngress::Any && info.transport() == Some(Transport::Udp)
}

///
/// # Description
///
/// Receives a datagram from the UDP socket of `endpoint` into `buffer`, with the `flags` of the
/// guest, as `recvfrom()` does, after it discards the datagrams that the ingress policy keeps from
/// the socket.
///
/// The socket receives the datagrams of its peer and of its recent destinations in `destinations`,
/// which are replies, and every datagram if the policy exposes it (see `do_bind()`): under
/// `loopback`, if the guest bound it to a loopback address, which only the local host reaches. It
/// discards any other datagram, even one that the guest only peeks at, and then waits for the next
/// one, as it waited for the first one. One that does not wait, whose answer the guest awaits with
/// signals blocked, fails with `EAGAIN` after `MAX_DISCARDS` of them, and the guest then polls.
///
/// Each datagram is received whole, so that its source is known whatever its size (Windows fails a
/// receive into a smaller buffer), and a datagram that `buffer` cannot hold is truncated, as POSIX
/// requires.
///
/// # Returns
///
/// The length of the datagram in `buffer` and its source, or the error of the host.
///
fn receive_replies(
    backend: &NetBackend,
    destinations: &DestinationTable,
    endpoint: &PinnedEndpoint<'_>,
    buffer: &mut [u8],
    flags: i32,
) -> Result<(isize, SocketAddress), NetError> {
    let mut whole: Vec<u8> = vec![0; MAX_DATAGRAM_SIZE];
    let waits: bool = flags & message_flags::MSG_DONTWAIT == 0;
    for _ in 0..if waits { usize::MAX } else { MAX_DISCARDS } {
        let (count, source): (isize, SocketAddress) = backend.recvfrom(
            endpoint.fd(),
            &mut whole,
            MAX_DATAGRAM_SIZE,
            flags,
            Some(endpoint.cancellation()),
        )?;
        if destinations.admits(endpoint.fd(), &source) {
            let copied: usize = (count as usize).min(buffer.len());
            buffer[..copied].copy_from_slice(&whole[..copied]);
            return Ok((copied as isize, source));
        }
        trace!("networkd::recv(): discarded an unsolicited datagram (source={source:?})");
        if flags & message_flags::MSG_PEEK != 0 {
            // A peek leaves the datagram queued, so dequeue it.
            let flags: i32 = flags & !message_flags::MSG_PEEK;
            match backend.recvfrom(endpoint.fd(), &mut whole, MAX_DATAGRAM_SIZE, flags, None) {
                // Another receive dequeued it first.
                Err(error) if error.is_would_block() => {},
                Err(error) => return Err(error),
                Ok(_) => {},
            }
        }
    }
    Err(NetError::Errno(ErrorCode::TryAgain))
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(test)]
mod tests;
