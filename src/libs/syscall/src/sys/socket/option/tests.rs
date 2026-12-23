// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;

/// Returns the error code of `result`, or `None` if it succeeded.
fn error_of<T>(result: Result<T, Error>) -> Option<ErrorCode> {
    result.err().map(|error| error.code)
}

/// Tests that each supported option is found at its level, and that any other option, including a
/// supported name at another level, fails with `ENOPROTOOPT`.
#[test]
fn options_are_found_at_their_level() {
    for (level, name, option) in [
        (SOL_SOCKET, SO_BROADCAST, SocketOption::Broadcast),
        (SOL_SOCKET, SO_ERROR, SocketOption::Error),
        (SOL_SOCKET, SO_KEEPALIVE, SocketOption::KeepAlive),
        (SOL_SOCKET, SO_LINGER, SocketOption::Linger),
        (SOL_SOCKET, SO_RCVBUF, SocketOption::ReceiveBuffer),
        (SOL_SOCKET, SO_RCVTIMEO, SocketOption::ReceiveTimeout),
        (SOL_SOCKET, SO_REUSEADDR, SocketOption::ReuseAddress),
        (SOL_SOCKET, SO_SNDBUF, SocketOption::SendBuffer),
        (SOL_SOCKET, SO_SNDTIMEO, SocketOption::SendTimeout),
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
        (SOL_SOCKET, TCP_NODELAY),
        (IPPROTO_TCP, SO_KEEPALIVE),
        (IPPROTO_TCP, SO_RCVTIMEO),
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

/// Tests that the value of `SO_LINGER` is a `linger` structure, that of a timeout a `timeval`
/// structure, and that of every other option an `int`, whose members a [`SocketOptionValue`]
/// holds in their order, but for a `timeval` structure, which `getsockopt()` and `setsockopt()`
/// convert.
#[test]
fn values_have_the_layout_of_their_option() {
    assert_eq!(SocketOption::Linger.size(), mem::size_of::<SocketOptionValue>());
    assert_eq!(mem::offset_of!(linger, l_onoff), 0);
    assert_eq!(mem::offset_of!(linger, l_linger), mem::size_of::<c_int>());
    assert_eq!(SocketOption::ReceiveTimeout.size(), mem::size_of::<timeval>());
    assert_eq!(SocketOption::SendTimeout.size(), mem::size_of::<timeval>());
    assert_eq!(SocketOption::KeepAlive.size(), mem::size_of::<c_int>());
}

/// Tests that a timeout converts to the value of its option and back, that one too long for the
/// value is no timeout, and that a negative one, or one whose microseconds are not less than a
/// second, fails with `EINVAL`, as such a value does.
#[test]
fn timeouts_convert_to_and_from_timeval() {
    let timeout = |tv_sec: time_t, tv_usec: suseconds_t| timeval { tv_sec, tv_usec };
    for (seconds, microseconds) in [(0, 0), (1, 500_000), (c_int::MAX, 999_999)] {
        let value: SocketOptionValue = [seconds, microseconds];
        let converted: Option<SocketOptionValue> =
            SocketOption::timeout_value(&SocketOption::timeout_of(value)).ok();
        assert_eq!(converted, Some(value), "{value:?} should round trip");
        assert_eq!(SocketOption::ReceiveTimeout.check(value).ok(), Some(value), "{value:?}");
    }
    let forever: Option<SocketOptionValue> =
        SocketOption::timeout_value(&timeout(time_t::from(c_int::MAX) + 1, 0)).ok();
    assert_eq!(forever, Some([0, 0]), "a timeout too long for the value should be none");
    for invalid in [
        timeout(-1, 0),
        timeout(0, -1),
        timeout(0, 1_000_000),
        timeout(-1 << 40, 0),
    ] {
        assert_eq!(
            error_of(SocketOption::timeout_value(&invalid)),
            Some(ErrorCode::InvalidArgument),
            "{invalid:?} should be rejected"
        );
    }
    for invalid in [[-1, 0], [0, -1], [0, MICROSECONDS_PER_SECOND]] {
        assert_eq!(
            error_of(SocketOption::SendTimeout.check(invalid)),
            Some(ErrorCode::InvalidArgument),
            "{invalid:?} should be rejected"
        );
    }
}
