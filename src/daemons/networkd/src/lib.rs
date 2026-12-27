// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Modules
//==================================================================================================

mod calls;
mod destinations;
mod dispatch;
pub(crate) mod endpoint;
#[cfg(target_os = "linux")]
#[allow(dead_code)]
pub(crate) mod epoll;
#[cfg(target_os = "linux")]
pub mod framing;
pub mod wire;

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    calls::{
        CallKey,
        CallTable,
    },
    destinations::DestinationTable,
    endpoint::EndpointTable,
};
use ::net_backend::{
    HostFilter,
    HostIngress,
    HostRule,
    HostTarget,
    NetBackend,
    error::NetError,
};
use ::std::{
    sync::Arc,
    time::Duration,
};
use ::sys::ipc::{
    Message,
    MessageReceiver,
    MessageSender,
    RequestIdentifier,
};
use ::syscall::{
    SystemCallMessage,
    SystemCallMessageKind,
};

//==================================================================================================
// Structures
//==================================================================================================

///
/// # Description
///
/// Network daemon for handling networking system calls.
///
/// In embedded mode (Phase 4), this struct is instantiated directly by the host-side runtime
/// and processes networking IKC messages via [`NetworkDaemon::handle_message`].
///
pub struct NetworkDaemon {
    /// Platform-agnostic networking backend.
    backend: NetBackend,
    /// Host egress filter applied to guest `connect()` destinations.
    filter: HostFilter,
    /// Host ingress policy applied to guest `bind()`, `listen()`, and datagram receives.
    ingress: HostIngress,
    /// Host endpoints that the daemon created for the guest.
    endpoints: EndpointTable,
    /// Recent destinations of the datagram sockets, whose replies the ingress policy admits.
    destinations: DestinationTable,
    /// Calls in flight that their guest thread can cancel.
    calls: Arc<CallTable>,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl NetworkDaemon {
    fn prepare_response(
        source: MessageSender,
        request_id: RequestIdentifier,
        response: &mut Message,
    ) {
        response.destination = MessageReceiver::new(source.pid, source.tid);
        request_id.write_to(response);
    }

    ///
    /// # Description
    ///
    /// Creates a new `NetworkDaemon` instance.
    ///
    /// `filter` is the host egress policy enforced on guest `connect()`
    /// destinations. Pass [`HostFilter::allow_all`] for unrestricted networking.
    /// Each of its deny rules that names a single address of the local host is
    /// logged as a warning, since it does not block the other addresses of the
    /// local host (see [`HostFilter::local_address_deny_rules`]).
    /// `ingress` is the host ingress policy enforced on guest `bind()` and
    /// `listen()` calls, which decides which guest endpoints the host reaches,
    /// and on the datagrams that UDP sockets receive (see the `destinations`
    /// module). Pass [`HostIngress::Any`] to expose every endpoint.
    ///
    /// Returns an error if platform networking initialization fails.
    ///
    pub fn new(filter: HostFilter, ingress: HostIngress) -> Result<Self, NetError> {
        for warning in Self::startup_warnings(&filter) {
            ::log::warn!("new(): {warning}");
        }
        Ok(Self {
            backend: NetBackend::new()?,
            filter,
            ingress,
            endpoints: EndpointTable::default(),
            destinations: DestinationTable::default(),
            calls: Arc::new(CallTable::default()),
        })
    }

    /// Returns the warnings that [`NetworkDaemon::new`] logs for the egress policy `filter`: one
    /// for each of its deny rules that names a single address of the local host.
    fn startup_warnings(filter: &HostFilter) -> Vec<String> {
        let warning = |rule: HostRule| {
            let local_host: HostRule =
                HostRule::new(HostTarget::LocalHost, rule.transport(), rule.port());
            format!(
                "the block rule {rule} names one address of the local host, and a wildcard \
                 listener of the host may stay reachable through the others; block {local_host}, \
                 which covers 127.0.0.0/8, ::1, and the host's unicast IPv4 and IPv6 addresses"
            )
        };
        let rules: Vec<HostRule> = filter.local_address_deny_rules();
        rules.into_iter().map(warning).collect()
    }

    ///
    /// # Description
    ///
    /// Records the call that `msg` starts, if its guest thread can cancel it, such as an
    /// `accept()`.
    ///
    /// The host runtime must admit each message in the order in which the guest sent it, before it
    /// hands the message to a thread that runs it, so that a cancellation request finds the call that
    /// it targets even if the call has not started yet (see [`NetworkDaemon::handle_message`]).
    ///
    /// # Parameters
    ///
    /// - `msg`: The incoming IKC message from the guest.
    ///
    pub fn admit(&self, msg: &Message) {
        let Ok(syscall_msg) = SystemCallMessage::try_from_bytes(msg.payload) else {
            return;
        };
        self.admit_request(msg.source, &syscall_msg);
    }

    ///
    /// # Description
    ///
    /// Records the call that `syscall_msg` of `source` starts, as [`NetworkDaemon::admit`] does,
    /// for a request that the host runtime already parsed, such as a `send()`, whose payload came
    /// after its message.
    ///
    /// # Parameters
    ///
    /// - `source`: Identifies the calling thread.
    /// - `syscall_msg`: The parsed system call message.
    ///
    pub fn admit_request(&self, source: MessageSender, syscall_msg: &SystemCallMessage) {
        if dispatch::is_cancellable(syscall_msg) {
            // The call captures now the timeout that bounds it, so that a later change of the
            // options of its socket changes neither its wait nor how a signal interrupts it.
            let timeout: Option<Duration> = dispatch::call_timeout(&self.endpoints, syscall_msg);
            self.calls
                .admit(CallKey::new(source, syscall_msg.request_id()), timeout);
        }
    }

    ///
    /// # Description
    ///
    /// Processes a single IKC message containing a networking system call request and returns
    /// the response message.
    ///
    /// A `SocketCancelRequest` cancels a call of the same guest thread (see the `calls` module),
    /// and is answered at once: the host runtime handles it in the order in which the guest sent its
    /// messages, after it admitted the call that the request targets (see
    /// [`NetworkDaemon::admit`]). A `CloseRequest` does not wait either, and the host runtime
    /// handles it in order too, so that the later calls of the guest find the socket closed (see
    /// [`NetworkDaemon::is_handled_in_order`]).
    ///
    /// # Parameters
    ///
    /// - `msg`: The incoming IKC message from the guest.
    ///
    /// # Returns
    ///
    /// On success, returns the response message to send back to the guest.
    /// Returns `None` if the payload cannot be parsed into a system call message, if
    /// [`dispatch::dispatch_message`] rejects the request (e.g., unrecognized header or
    /// missing thread identifier), or if the guest cancelled the call, which is then not answered.
    ///
    pub fn handle_message(&self, msg: Message) -> Option<Message> {
        let source: MessageSender = msg.source;
        let syscall_msg: SystemCallMessage = match SystemCallMessage::try_from_bytes(msg.payload) {
            Ok(m) => m,
            Err(_) => {
                ::log::warn!("handle_message(): failed to parse a request (source={source:?})");
                return None;
            },
        };
        let request_id: RequestIdentifier = syscall_msg.request_id();

        dispatch::dispatch_message(
            &self.backend,
            &self.filter,
            self.ingress,
            &self.endpoints,
            &self.destinations,
            &self.calls,
            source,
            syscall_msg,
        )
        .map(|mut response| {
            Self::prepare_response(source, request_id, &mut response);
            response
        })
    }

    ///
    /// # Description
    ///
    /// Processes a `send()` request whose payload was delivered out-of-band via a scatter/gather
    /// push.
    ///
    /// The host runtime must admit the request (see [`NetworkDaemon::admit_request`]) before it
    /// hands it to a thread that runs it, so that the guest thread can cancel the call.
    ///
    /// # Parameters
    ///
    /// - `source`: Identifies the calling thread.
    /// - `syscall_msg`: The parsed `SendSocketRequest` system call message.
    /// - `data`: The payload pulled from the caller.
    ///
    /// # Returns
    ///
    /// The response message to send back to the guest, or `None` if the guest cancelled the call
    /// before it sent any byte, which is then not answered.
    ///
    pub fn handle_send(
        &self,
        source: MessageSender,
        syscall_msg: SystemCallMessage,
        data: &[u8],
    ) -> Option<Message> {
        let request_id: RequestIdentifier = syscall_msg.request_id();
        dispatch::dispatch_send(
            &self.backend,
            &self.endpoints,
            &self.calls,
            source,
            syscall_msg,
            data,
        )
        .map(|mut response| {
            Self::prepare_response(source, request_id, &mut response);
            response
        })
    }

    ///
    /// # Description
    ///
    /// Processes a `sendto()` request whose datagram payload was delivered out-of-band via a
    /// scatter/gather push.
    ///
    /// The host runtime must admit the request (see [`NetworkDaemon::admit_request`]) before it
    /// hands it to a thread that runs it, so that the guest thread can cancel the call.
    ///
    /// # Parameters
    ///
    /// - `source`: Identifies the calling thread.
    /// - `syscall_msg`: The parsed `SendToSocketRequest` system call message.
    /// - `data`: The datagram payload pulled from the caller.
    ///
    /// # Returns
    ///
    /// The response message to send back to the guest, or `None` if the guest cancelled the call
    /// before it sent any byte, which is then not answered.
    ///
    pub fn handle_sendto(
        &self,
        source: MessageSender,
        syscall_msg: SystemCallMessage,
        data: &[u8],
    ) -> Option<Message> {
        let request_id: RequestIdentifier = syscall_msg.request_id();
        dispatch::dispatch_sendto(
            &self.backend,
            &self.filter,
            self.ingress,
            &self.endpoints,
            &self.destinations,
            &self.calls,
            source,
            syscall_msg,
            data,
        )
        .map(|mut response| {
            Self::prepare_response(source, request_id, &mut response);
            response
        })
    }

    ///
    /// # Description
    ///
    /// Processes a `recvfrom()` request whose datagram payload is delivered out-of-band via a
    /// scatter/gather pull.
    ///
    /// # Parameters
    ///
    /// - `source`: Identifies the calling thread.
    /// - `syscall_msg`: The parsed `ReceiveFromSocketRequest` system call message.
    ///
    /// # Returns
    ///
    /// A tuple with the response message and the datagram payload to push back to the guest.
    ///
    pub fn handle_recvfrom(
        &self,
        source: MessageSender,
        syscall_msg: SystemCallMessage,
    ) -> (Message, Vec<u8>) {
        let request_id: RequestIdentifier = syscall_msg.request_id();
        let (mut response, data): (Message, Vec<u8>) = dispatch::dispatch_recvfrom(
            &self.backend,
            self.ingress,
            &self.endpoints,
            &self.destinations,
            source,
            syscall_msg,
        );
        Self::prepare_response(source, request_id, &mut response);
        (response, data)
    }

    ///
    /// # Description
    ///
    /// Processes a `recv()` request whose payload is delivered out-of-band via a scatter/gather
    /// pull.
    ///
    /// # Parameters
    ///
    /// - `source`: Identifies the calling thread.
    /// - `syscall_msg`: The parsed `ReceiveSocketRequest` system call message.
    ///
    /// # Returns
    ///
    /// A tuple with the response message and the payload to push back to the guest.
    ///
    pub fn handle_recv(
        &self,
        source: MessageSender,
        syscall_msg: SystemCallMessage,
    ) -> (Message, Vec<u8>) {
        let request_id: RequestIdentifier = syscall_msg.request_id();
        let (mut response, data): (Message, Vec<u8>) = dispatch::dispatch_recv(
            &self.backend,
            self.ingress,
            &self.endpoints,
            &self.destinations,
            source,
            syscall_msg,
        );
        Self::prepare_response(source, request_id, &mut response);
        (response, data)
    }

    ///
    /// # Description
    ///
    /// Returns `true` if the given message kind corresponds to a networking system call that
    /// this daemon handles.
    ///
    pub fn is_networking_message(kind: &SystemCallMessageKind) -> bool {
        dispatch::is_networking_kind(kind)
    }

    ///
    /// # Description
    ///
    /// Returns `true` if the host runtime must handle a networking message of the given kind in the
    /// order in which the guest sent its messages, before it handles the next one, instead of on a
    /// thread of its own. Such a request never blocks:
    ///
    /// - A `SocketCancelRequest` must find the call that it targets, which the runtime admitted
    ///   before it (see [`NetworkDaemon::admit`]), even if that call has not started yet.
    /// - A `CloseRequest` must take effect before the later messages of every guest thread, since
    ///   vfsd sends it without waiting for its response: a `bind()` that follows a `close()` must
    ///   find the address of the closed socket free. The close does not wait for the calls in
    ///   flight on the socket, if any: it cancels them, and the last of them to return closes the
    ///   host socket. Nor does closing the host socket wait for its data to go out: only an
    ///   abortive `SO_LINGER` applies to it, and a graceful close completes in the background.
    ///
    pub fn is_handled_in_order(kind: &SystemCallMessageKind) -> bool {
        dispatch::is_handled_in_order(kind)
    }

    ///
    /// # Description
    ///
    /// Returns the number of host endpoints that the daemon holds for the guest, including the
    /// endpoints that the guest closed while calls are still in flight on them.
    ///
    pub fn endpoint_count(&self) -> usize {
        self.endpoints.count()
    }
}

impl Default for NetworkDaemon {
    /// Creates a network daemon that permits every egress, and exposes no guest endpoint, as the
    /// default ingress policy does.
    fn default() -> Self {
        Self::new(HostFilter::allow_all(), HostIngress::default())
            .expect("platform networking initialization should succeed")
    }
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(test)]
mod tests;
