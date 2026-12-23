// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use crate::test::{
    loopback,
    WAIT,
};
use ::std::net::TcpListener;
use ::sysapi::poll::poll_flags::POLLOUT;
use ::syscall::{
    netinet::in_::Protocol,
    sys::socket::{
        AddressFamily,
        SocketType,
    },
};

/// Tests that the pending error of a socket reports a connection that the host refused, as a guest
/// error number, and that a new socket has none.
#[test]
fn pending_error_reports_a_refused_connection() {
    let backend: NetBackend = NetBackend::new().expect("platform initialization should succeed");
    let port: u16 = TcpListener::bind("127.0.0.1:0")
        .and_then(|listener| listener.local_addr())
        .expect("find a free port")
        .port();
    let fd: i32 = backend
        .socket(AddressFamily::Inet, SocketType::Stream, Protocol::Tcp)
        .expect("create a socket");
    assert_eq!(backend.get_option(fd, SocketOption::Error).ok(), Some([0, 0]), "no error yet");

    match backend.connect(fd, &loopback(port), None) {
        Err(error) if error.is_in_progress() => {
            backend
                .poll_socket(fd, POLLOUT, Some(&WAIT))
                .expect("wait for the connection to fail");
            let refused: SocketOptionValue = [ErrorCode::ConnectionRefused.get(), 0];
            assert_eq!(backend.get_option(fd, SocketOption::Error).ok(), Some(refused));
        },
        // A host may report the refusal at once, which then leaves no pending error.
        Err(NetError::Errno(ErrorCode::ConnectionRefused)) => {},
        other => panic!("the connection should be refused, not {other:?}"),
    }
    backend.close(fd).expect("close the socket");
}

/// Returns whether `result` failed because the host does not apply the option, or because it is
/// not an integer.
fn is_unavailable(result: Result<SocketOptionValue, NetError>) -> bool {
    matches!(result, Err(NetError::Errno(ErrorCode::ProtocolOptionNotAvailable)))
}

/// Tests that the options that the host does not apply are left alone, and cannot be read: only a
/// Linux host applies `SO_REUSEADDR`, and the value of `SO_LINGER` is not an integer.
#[test]
fn options_that_the_host_does_not_apply_are_left_alone() {
    let backend: NetBackend = NetBackend::new().expect("platform initialization should succeed");
    let fd: i32 = backend
        .socket(AddressFamily::Inet, SocketType::Stream, Protocol::Tcp)
        .expect("create a socket");

    backend
        .set_option(fd, SocketOption::ReuseAddress, [1, 0])
        .expect("set SO_REUSEADDR");
    let reuse: Result<SocketOptionValue, NetError> =
        backend.get_option(fd, SocketOption::ReuseAddress);
    if cfg!(target_os = "linux") {
        assert_eq!(reuse.ok(), Some([1, 0]), "a Linux host should apply SO_REUSEADDR");
    } else {
        assert!(is_unavailable(reuse), "a Windows host should not apply SO_REUSEADDR");
    }
    backend
        .set_option(fd, SocketOption::Linger, [1, 0])
        .expect("set an abortive close");
    assert!(is_unavailable(backend.get_option(fd, SocketOption::Linger)), "SO_LINGER");
    backend.close(fd).expect("close the socket");
}
