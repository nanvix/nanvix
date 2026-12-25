// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use ::sysapi::sys_socket::sockopt_option_names::{
    SO_RCVTIMEO,
    SO_SNDTIMEO,
};

/// Returns the error code of `result`, or `None` if it succeeded.
fn error_of<T>(result: Result<T, Error>) -> Option<ErrorCode> {
    result.err().map(|error| error.code)
}

/// Tests that each supported option is found at its level, and that any other option, including
/// the timeouts and a supported name at another level, fails with `ENOPROTOOPT`.
#[test]
fn options_are_found_at_their_level() {
    for (level, name, option) in [
        (SOL_SOCKET, SO_BROADCAST, SocketOption::Broadcast),
        (SOL_SOCKET, SO_ERROR, SocketOption::Error),
        (SOL_SOCKET, SO_KEEPALIVE, SocketOption::KeepAlive),
        (SOL_SOCKET, SO_LINGER, SocketOption::Linger),
        (SOL_SOCKET, SO_RCVBUF, SocketOption::ReceiveBuffer),
        (SOL_SOCKET, SO_REUSEADDR, SocketOption::ReuseAddress),
        (SOL_SOCKET, SO_SNDBUF, SocketOption::SendBuffer),
        (SOL_SOCKET, SO_TYPE, SocketOption::Type),
        (IPPROTO_TCP, TCP_NODELAY, SocketOption::NoDelay),
        (IPPROTO_IPV6, IPV6_V6ONLY, SocketOption::V6Only),
    ] {
        assert_eq!(
            SocketOption::try_new(level, name).ok(),
            Some(option),
            "option {name:#x} at level {level:#x}"
        );
    }
    for (level, name) in [
        (SOL_SOCKET, SO_RCVTIMEO),
        (SOL_SOCKET, SO_SNDTIMEO),
        (SOL_SOCKET, TCP_NODELAY),
        (IPPROTO_TCP, SO_KEEPALIVE),
        (IPPROTO_IPV6, TCP_NODELAY),
        (-1, SO_TYPE),
    ] {
        assert_eq!(
            error_of(SocketOption::try_new(level, name)),
            Some(ErrorCode::ProtocolOptionNotAvailable),
            "option {name:#x} at level {level:#x} should not be supported"
        );
    }
}

/// Tests that values are checked and normalized as `setsockopt()` sets them.
#[test]
fn values_are_checked_and_normalized() {
    assert_eq!(SocketOption::KeepAlive.check([7, 9]).ok(), Some([1, 0]), "a flag turns on");
    assert_eq!(SocketOption::NoDelay.check([-1, 0]).ok(), Some([1, 0]), "a flag turns on");
    assert_eq!(SocketOption::Broadcast.check([0, 5]).ok(), Some([0, 0]), "a flag turns off");
    assert_eq!(SocketOption::SendBuffer.check([4096, 5]).ok(), Some([4096, 0]), "a size");
    assert_eq!(SocketOption::Linger.check([3, 0]).ok(), Some([1, 0]), "an abortive close");
    assert_eq!(SocketOption::Linger.check([0, 30]).ok(), Some([0, 30]), "linger off");
    assert_eq!(
        error_of(SocketOption::ReceiveBuffer.check([-1, 0])),
        Some(ErrorCode::InvalidArgument),
        "a negative buffer size should be rejected"
    );
    assert_eq!(
        error_of(SocketOption::Linger.check([1, -1])),
        Some(ErrorCode::InvalidArgument),
        "a negative linger timeout should be rejected"
    );
    for option in [SocketOption::Error, SocketOption::Type] {
        assert_eq!(
            error_of(option.check([0, 0])),
            Some(ErrorCode::ProtocolOptionNotAvailable),
            "{option:?} should be read-only"
        );
    }
}

/// Tests that the value of `SO_LINGER` is a `linger` structure, and that of every other option an
/// `int`, whose members a [`SocketOptionValue`] holds in their order.
#[test]
fn values_have_the_layout_of_their_option() {
    assert_eq!(SocketOption::Linger.size(), mem::size_of::<SocketOptionValue>());
    assert_eq!(mem::offset_of!(linger, l_onoff), 0);
    assert_eq!(mem::offset_of!(linger, l_linger), mem::size_of::<c_int>());
    assert_eq!(SocketOption::KeepAlive.size(), mem::size_of::<c_int>());
}
