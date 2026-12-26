// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Socket options, which the guest gets with `getsockopt()` and sets with `setsockopt()`.
//!
//! The guest gets and sets the options of [`SocketOption`] with the same values and layouts on
//! every host, and any other option fails with `ENOPROTOOPT`. The network daemon applies them to
//! the host socket of the endpoint, translated for the host, except where noted:
//!
//! - `SO_TYPE` reports the type of the endpoint, and `SO_ERROR` the pending error of the host
//!   socket, as a guest error number. Both are read-only. A Linux host clears the error that it
//!   reports, while a Windows host keeps reporting the error of a failed connection.
//! - `TCP_NODELAY` applies to TCP sockets only, and `IPV6_V6ONLY` to IPv6 sockets only. IPv6
//!   sockets are dual-stack by default on every host (`IPV6_V6ONLY` off), and an IPv6-only one
//!   fails as on Linux when it meets an IPv4-mapped address (see `NetBackend::socket()`).
//! - A Linux host reports twice the buffer size set with `SO_RCVBUF` or `SO_SNDBUF`, as Linux does.
//! - `SO_REUSEADDR` is recorded, and applies to the host socket on a Linux host only, and to a UDP
//!   socket only if the ingress policy lets the guest expose any endpoint: there, a UDP socket that
//!   shares a port with a host socket takes the datagrams sent to that port. On Windows, it would
//!   let a socket bind a port that another socket uses, and Windows reuses the addresses of closed
//!   connections anyway.
//! - `SO_LINGER` is recorded, and only an abortive close, with a zero timeout, applies to the host
//!   socket, whose final close then resets the connection. A nonzero timeout would block a thread of
//!   the daemon in the final close on a Linux host, and fail it on a Windows host, since the guest
//!   does not wait for that close: the close stays graceful, and completes in the background.
//! - `SO_RCVTIMEO` and `SO_SNDTIMEO` are recorded, and bound the waits of the calls on the
//!   endpoint, from the start of each call, since the host socket does not block (see
//!   [`Cancellation::set_timeout`](::net_backend::cancel::Cancellation::set_timeout)): the receive
//!   timeout those of `accept()`, of the receives that wait, and of the polls that wait, with which
//!   the guest waits for data to receive, and the send timeout those of the sends and of
//!   `connect()`. A receive of the guest may wait with several polls, which the receive timeout
//!   bounds together, as on Linux: the first one reads it, and each of the others carries what the
//!   earlier ones left of it. A call that times out before it moved any data fails with `EAGAIN`,
//!   or `EINPROGRESS` for a `connect()`, whose connection goes on in the background, as on Linux,
//!   and one that moved some returns their count. Either way, it consumed nothing that it does not
//!   return.
//!
//! An accepted socket starts with the options that its listening socket records as `accept()`
//! returns, which networkd applies to its host socket if it is a TCP socket: the host socket got
//! the host options of the listening socket when its connection arrived, and they may have changed
//! since. `SO_REUSEADDR` matters there too, since a connection that the host socket closes keeps
//! its port busy for a while, unless both it and the socket that binds that port again reuse
//! addresses.

//==================================================================================================
// Imports
//==================================================================================================

use super::{
    build_error,
    to_host_fd,
};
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
    HostIngress,
    NetBackend,
    Transport,
    error::NetError,
};
use ::std::time::Duration;
use ::sys::{
    error::ErrorCode,
    ipc::Message,
    pm::ThreadIdentifier,
};
use ::sysapi::ffi::c_int;
use ::syscall::{
    SystemCallMessage,
    sys::socket::{
        AddressFamily,
        SocketOption,
        SocketOptionValue,
        message::{
            SocketOptionRequest,
            SocketOptionResponse,
        },
    },
};

//==================================================================================================
// Public Functions
//==================================================================================================

///
/// # Description
///
/// Gets or sets an option of a socket of the guest.
///
/// # Parameters
///
/// - `backend`: Reference to the networking backend.
/// - `ingress`: Host ingress policy, which decides whether `SO_REUSEADDR` applies to a UDP socket.
/// - `endpoints`: Host endpoints that the daemon created for the guest.
/// - `tid`: Thread that issued the request.
/// - `payload`: Payload of the request.
///
/// # Returns
///
/// The response: the value of the option if the request gets it, or an error.
///
pub(super) fn do_sockopt(
    backend: &NetBackend,
    ingress: HostIngress,
    endpoints: &EndpointTable,
    tid: ThreadIdentifier,
    payload: [u8; SystemCallMessage::PAYLOAD_SIZE],
) -> Message {
    let request: SocketOptionRequest = SocketOptionRequest::from_bytes(payload);
    trace!("networkd::sockopt(): tid={tid:?}, request={request:?}");
    let option: SocketOption = match request.option() {
        Ok(option) => option,
        Err(error) => {
            trace!("networkd::sockopt(): {error:?} (tid={tid:?})");
            return build_error(tid, error.code);
        },
    };
    let endpoint: PinnedEndpoint<'_> = match endpoints.pin(backend, to_host_fd(request.sockfd)) {
        Ok(endpoint) => endpoint,
        Err(code) => return build_error(tid, code),
    };
    let result: Result<SocketOptionValue, NetError> = match request.value() {
        _ if !applies(option, endpoint.info()) => {
            trace!("networkd::sockopt(): {option:?} does not apply to {:?}", endpoint.info());
            Err(NetError::Errno(ErrorCode::ProtocolOptionNotAvailable))
        },
        None => get(backend, endpoints, &endpoint, option),
        Some(value) => set(backend, ingress, endpoints, &endpoint, option, value).map(|()| [0, 0]),
    };
    match endpoint.complete(result) {
        Ok(value) => SocketOptionResponse::build(tid, value),
        Err(NetError::Interrupted) => build_error(tid, ErrorCode::Interrupted),
        Err(NetError::Errno(code)) => build_error(tid, code),
    }
}

///
/// # Description
///
/// Returns the information of the socket `fd` that the listening socket `listener` accepted: the
/// domain, type, and protocol of the listening socket, and the options that it records as `accept()`
/// returns, which may have changed while `accept()` waited. Applies these options to the host
/// socket, if it is a TCP socket (see the module documentation).
///
/// # Returns
///
/// On success, this function returns the information of the accepted socket. On failure, it closes
/// the host socket `fd`, and returns the error to answer `accept()` with instead: `EBADF` if the
/// server closed the listening socket meanwhile, or the error of the host.
///
pub(super) fn inherit(
    backend: &NetBackend,
    endpoints: &EndpointTable,
    listener: i32,
    fd: i32,
) -> Result<EndpointInfo, ErrorCode> {
    let inherited: Result<EndpointInfo, NetError> = endpoints
        .update(listener, |info| *info)
        .map_err(NetError::Errno)
        .and_then(|info| match info.transport() {
            Some(Transport::Tcp) => {
                let reuse: SocketOptionValue = [c_int::from(info.reuse_address()), 0];
                backend.set_option(fd, SocketOption::ReuseAddress, reuse)?;
                set_host_linger(backend, fd, info.linger())?;
                Ok(info)
            },
            _ => Ok(info),
        });
    inherited.map_err(|error| {
        error!("networkd::accept(): failed to inherit options (fd={fd}, {error:?})");
        if let Err(error) = backend.close(fd) {
            error!("networkd::accept(): failed to close socket (fd={fd}, {error:?})");
        }
        match error {
            NetError::Interrupted => ErrorCode::Interrupted,
            NetError::Errno(code) => code,
        }
    })
}

/// Timeout option that bounds the waits of a call (see the module documentation).
#[derive(Clone, Copy, Debug)]
pub(super) enum Timeout {
    /// `SO_RCVTIMEO`, for the calls that wait to receive or to accept.
    Receive,
    /// `SO_SNDTIMEO`, for the calls that wait to send or to connect.
    Send,
}

/// Bounds the waits of the call that pinned `endpoint` with the timeout `timeout` that the guest
/// set on the endpoint when the call started, if any.
pub(super) fn time_out(endpoint: &PinnedEndpoint<'_>, timeout: Timeout) {
    endpoint
        .cancellation()
        .set_timeout(recorded_timeout(endpoint, timeout));
}

/// Returns the timeout `timeout` that the guest set on the endpoint that `endpoint` pins, if any.
pub(super) fn recorded_timeout(
    endpoint: &PinnedEndpoint<'_>,
    timeout: Timeout,
) -> Option<Duration> {
    let info: EndpointInfo = endpoint.info();
    let value: SocketOptionValue = match timeout {
        Timeout::Receive => info.receive_timeout(),
        Timeout::Send => info.send_timeout(),
    };
    let duration: Duration = Duration::from_secs(u64::try_from(value[0]).unwrap_or(0))
        + Duration::from_micros(u64::try_from(value[1]).unwrap_or(0));
    (!duration.is_zero()).then_some(duration)
}

//==================================================================================================
// Private Functions
//==================================================================================================

/// Returns whether `option` applies to the endpoint `info` on every host: `TCP_NODELAY` applies to
/// TCP sockets only, and `IPV6_V6ONLY` to IPv6 sockets only.
fn applies(option: SocketOption, info: EndpointInfo) -> bool {
    match option {
        SocketOption::NoDelay => info.transport() == Some(Transport::Tcp),
        SocketOption::V6Only => info.domain() == AddressFamily::Inet6,
        _ => true,
    }
}

/// Returns the value of `option` of the pinned endpoint `endpoint`.
fn get(
    backend: &NetBackend,
    endpoints: &EndpointTable,
    endpoint: &PinnedEndpoint<'_>,
    option: SocketOption,
) -> Result<SocketOptionValue, NetError> {
    // The recorded options may have changed since the endpoint was pinned.
    let info: EndpointInfo = endpoints
        .update(endpoint.fd(), |info| *info)
        .map_err(NetError::Errno)?;
    match option {
        SocketOption::Type => Ok([info.typ() as c_int, 0]),
        SocketOption::ReuseAddress => Ok([c_int::from(info.reuse_address()), 0]),
        SocketOption::Linger => Ok(info.linger()),
        SocketOption::ReceiveTimeout => Ok(info.receive_timeout()),
        SocketOption::SendTimeout => Ok(info.send_timeout()),
        option => backend.get_option(endpoint.fd(), option),
    }
}

/// Sets `option` of the pinned endpoint `endpoint` to `value`.
fn set(
    backend: &NetBackend,
    ingress: HostIngress,
    endpoints: &EndpointTable,
    endpoint: &PinnedEndpoint<'_>,
    option: SocketOption,
    value: SocketOptionValue,
) -> Result<(), NetError> {
    let value: SocketOptionValue = option
        .check(value)
        .map_err(|error| NetError::Errno(error.code))?;
    let fd: i32 = endpoint.fd();
    // A recorded option is set on the host while the record is updated, so that the updates of an
    // endpoint are serialized, and the record matches the host socket.
    let recorded: Result<Result<(), NetError>, ErrorCode> = match option {
        SocketOption::ReuseAddress => endpoints.update(fd, |info| {
            if ingress == HostIngress::Any || info.transport() != Some(Transport::Udp) {
                backend.set_option(fd, option, value)?;
            }
            info.set_reuse_address(value[0] != 0);
            Ok(())
        }),
        SocketOption::Linger => endpoints.update(fd, |info| {
            set_host_linger(backend, fd, value)?;
            info.set_linger(value);
            Ok(())
        }),
        SocketOption::ReceiveTimeout => endpoints.update(fd, |info| {
            info.set_receive_timeout(value);
            Ok(())
        }),
        SocketOption::SendTimeout => endpoints.update(fd, |info| {
            info.set_send_timeout(value);
            Ok(())
        }),
        option => return backend.set_option(fd, option, value),
    };
    recorded.map_err(NetError::Errno)?
}

/// Sets the `SO_LINGER` option of the host socket `fd` for the recorded value `linger`: only an
/// abortive close, with a zero timeout, applies to the host socket.
fn set_host_linger(
    backend: &NetBackend,
    fd: i32,
    linger: SocketOptionValue,
) -> Result<(), NetError> {
    backend.set_option(fd, SocketOption::Linger, [c_int::from(linger == [1, 0]), 0])
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(test)]
mod tests;
