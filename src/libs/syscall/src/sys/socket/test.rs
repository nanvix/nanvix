// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;

/// Tests conversion from `SocketAddrV4` to `sockaddr_in`.
#[test]
fn test_ipv4_socket_addr_conversion() {
    let expected_addr: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new([192, 168, 1, 1]), 80);
    let test_addr: sockaddr_in = sockaddr_in::try_from(&expected_addr)
        .expect("conversion from socket address should succeed");
    assert_eq!(expected_addr, SocketAddrV4::from(&test_addr));
}

/// Tets conversion from `sockaddr_in` to `SocketAddrV4`.
#[test]
fn test_ipv4_sockaddr_conversion() {
    let test_addr: sockaddr_in = sockaddr_in {
        sin_len: mem::size_of::<sockaddr_in>() as u8,
        sin_family: socket_address_family::AF_INET
            .try_into()
            .expect("converting address family should succeed"),
        sin_port: 80u16.to_be(),
        sin_addr: in_addr {
            s_addr: u32::from_be_bytes([192, 168, 1, 1]).to_be(),
        },
        sin_zero: [0; 8],
    };
    let expected_addr: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new([192, 168, 1, 1]), 80);
    assert_eq!(expected_addr, SocketAddrV4::from(&test_addr));
}

/// Tests conversion from `SocketAddrV4` to `sockaddr`.
#[test]
fn test_ipv4_socket_addr_into_sockaddr() {
    let expected_addr: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new([192, 168, 1, 1]), 80);
    let test_addr: sockaddr = sockaddr::from(&expected_addr);
    assert_eq!(expected_addr, SocketAddrV4::from(&test_addr));
}

/// Tests conversion from `sockaddr` to `SocketAddrV4`.
#[test]
fn test_ipv4_sockaddr_into_socket_addr() {
    let test_addr: sockaddr = sockaddr {
        sa_len: mem::size_of::<sockaddr>() as u8,
        sa_family: socket_address_family::AF_INET
            .try_into()
            .expect("converting address family should succeed"),
        sa_data: [0, 80, 192, 168, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0],
    };
    let expected_addr: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new([192, 168, 1, 1]), 80);
    assert_eq!(expected_addr, SocketAddrV4::from(&test_addr));
}

/// Tests conversion from `SocketAddr` to `sockaddr`.
#[test]
fn test_socket_addr_into_sockaddr() {
    let expected_addr: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new([192, 168, 1, 1]), 80);
    let test_addr: sockaddr = sockaddr::from(&SocketAddr::V4(expected_addr));
    assert_eq!(expected_addr, SocketAddrV4::from(&test_addr));
}

/// Tests conversion for `SockAddrUnix` to `sockaddr_un`.
#[test]
fn test_unix_socket_addr_conversion() {
    let expected_addr: SocketAddrUnix = SocketAddrUnix::new("/tmp/socket");
    let test_addr: sockaddr_un = sockaddr_un::try_from(&expected_addr)
        .expect("conversion from socket address should succeed");
    assert_eq!(expected_addr, SocketAddrUnix::try_from(&test_addr).unwrap());
}

/// Tests conversion from `sockaddr_un` to `SocketAddrUnix`.
#[test]
fn test_unix_sockaddr_conversion() {
    let test_addr: sockaddr_un = sockaddr_un {
        sun_len: mem::size_of::<sockaddr_un>() as u8,
        sun_family: socket_address_family::AF_UNIX
            .try_into()
            .expect("converting address family should succeed"),
        sun_path: {
            let mut path: [u8; SUNPATHLEN] = [0; SUNPATHLEN];
            let bytes = "/tmp/socket".as_bytes();
            path[..bytes.len()].copy_from_slice(bytes);
            path.map(|b| b as i8)
        },
    };
    let expected_addr: SocketAddrUnix = SocketAddrUnix::new("/tmp/socket");
    assert_eq!(expected_addr, SocketAddrUnix::try_from(&test_addr).unwrap());
}

/// Tests conversion from `SocketAddrUnix` to `sockaddr`.
#[test]
fn test_unix_socket_addr_into_sockaddr() {
    let expected_addr: SocketAddrUnix = SocketAddrUnix::new("/tmp/socket");
    let test_addr: sockaddr = sockaddr::from(&expected_addr);
    assert_eq!(expected_addr, SocketAddrUnix::try_from(&test_addr).unwrap());
}

/// Tests conversion from `sockaddr` to `SocketAddrUnix`.
#[test]
fn test_unix_sockaddr_into_socket_addr() {
    let test_addr: sockaddr = sockaddr {
        sa_len: mem::size_of::<sockaddr>() as u8,
        sa_family: socket_address_family::AF_UNIX as u8,
        sa_data: {
            let mut data = [0; 14];
            let bytes = "/tmp/socket".as_bytes();
            data[..bytes.len()].copy_from_slice(bytes);
            data
        },
    };
    let expected_addr: SocketAddrUnix = SocketAddrUnix::new("/tmp/socket");
    assert_eq!(expected_addr, SocketAddrUnix::try_from(&test_addr).unwrap());
}

/// Returns a socket address of `family` whose data starts with `data`, and whose other bytes, its
/// length included, are `0xff`, as uninitialized memory may hold.
fn garbage_sockaddr(family: c_int, data: &[u8]) -> sockaddr {
    let mut sa_data: [u8; 14] = [0xff; 14];
    sa_data[..data.len()].copy_from_slice(data);
    sockaddr {
        sa_len: 0xff,
        sa_family: family as sa_family_t,
        sa_data,
    }
}

/// Tests that an Internet address read through a raw pointer keeps its port and its address, and
/// ignores its length and its padding.
#[test]
fn test_raw_ipv4_sockaddr_ignores_padding() {
    let addr: sockaddr = garbage_sockaddr(socket_address_family::AF_INET, &[0, 80, 192, 168, 1, 1]);
    let len: socklen_t = mem::size_of::<sockaddr_in>() as socklen_t;
    let expected: SocketAddr =
        SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new([192, 168, 1, 1]), 80));
    // SAFETY: `addr` is valid for reads of `len` bytes.
    let result: Result<SocketAddr, Error> = unsafe { SocketAddr::try_from_raw(&addr, len) };
    assert_eq!(result.ok(), Some(expected), "the port and the address should be read");
}

/// Tests that the path of a Unix address read through a raw pointer ends at its null byte, so that
/// the bytes past it are ignored.
#[test]
fn test_raw_unix_sockaddr_ends_at_null_byte() {
    let addr: sockaddr = garbage_sockaddr(socket_address_family::AF_UNIX, b"/tmp/s\0");
    let len: socklen_t = mem::size_of::<sockaddr_un>() as socklen_t;
    let expected: SocketAddr = SocketAddr::Unix(SocketAddrUnix::new("/tmp/s"));
    // SAFETY: `addr` is valid for reads of `len` bytes.
    let result: Result<SocketAddr, Error> = unsafe { SocketAddr::try_from_raw(&addr, len) };
    assert_eq!(result.ok(), Some(expected), "the path should end at its null byte");
}

/// Tests that a socket address read through a raw pointer is read up to its length: an address too
/// short for its family is rejected with `EINVAL`, a Unix path ends at the end of the address, and
/// no byte past a `sockaddr` is read.
#[test]
fn test_raw_sockaddr_is_read_up_to_its_length() {
    let inet: sockaddr = garbage_sockaddr(socket_address_family::AF_INET, &[0, 80, 192, 168, 1, 1]);
    for len in [0, 1, 7] {
        // SAFETY: `inet` is valid for reads of `len` bytes.
        let result: Result<SocketAddr, Error> = unsafe { SocketAddr::try_from_raw(&inet, len) };
        let error: Error = result.expect_err("the address should be too short");
        assert_eq!(error.code, ErrorCode::InvalidArgument, "length {len}");
    }
    let expected: SocketAddr =
        SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new([192, 168, 1, 1]), 80));
    // SAFETY: `inet` is valid for reads of 8 bytes.
    let result: Result<SocketAddr, Error> = unsafe { SocketAddr::try_from_raw(&inet, 8) };
    assert_eq!(result.ok(), Some(expected), "the port and the address should fit in 8 bytes");

    let unix: sockaddr = garbage_sockaddr(socket_address_family::AF_UNIX, b"abcdefghijklmn");
    let cases: [(socklen_t, &str); 4] = [
        (2, ""),
        (5, "abc"),
        (16, "abcdefghijklmn"),
        (socklen_t::MAX, "abcdefghijklmn"),
    ];
    for (len, path) in cases {
        // SAFETY: `unix` is valid for reads of `len` bytes, up to the size of a `sockaddr`.
        let result: Result<SocketAddr, Error> = unsafe { SocketAddr::try_from_raw(&unix, len) };
        let expected: SocketAddr = SocketAddr::Unix(SocketAddrUnix::new(path));
        assert_eq!(result.ok(), Some(expected), "length {len}");
    }
}

/// Tests that a socket type with no creation flags converts to that type with no flags.
#[test]
fn test_socket_type_without_flags() {
    let (typ, flags): (SocketType, SocketFlags) = SocketType::try_from_with_flags(SOCK_STREAM)
        .expect("a socket type with no flags should be accepted");
    assert_eq!(typ, SocketType::Stream, "the socket type should be preserved");
    assert_eq!(flags, SocketFlags::default(), "no socket creation flags should be set");
    assert_eq!(flags.descriptor_flags(), 0, "no descriptor flags should be requested");
    assert_eq!(flags.status_flags(), 0, "no status flags should be requested");
}

/// Tests that each socket creation flag is split from the socket type and requests the matching
/// descriptor or status flag of the new socket.
#[test]
fn test_socket_type_with_flags() {
    let cases: [(c_int, c_int, c_int); 4] = [
        (SOCK_CLOEXEC, FD_CLOEXEC, 0),
        (SOCK_CLOFORK, FD_CLOFORK, 0),
        (SOCK_NONBLOCK, 0, O_NONBLOCK),
        (SOCK_CLOEXEC | SOCK_CLOFORK | SOCK_NONBLOCK, FD_CLOEXEC | FD_CLOFORK, O_NONBLOCK),
    ];
    for (socket_flags, descriptor_flags, status_flags) in cases {
        let (typ, flags): (SocketType, SocketFlags) =
            SocketType::try_from_with_flags(SOCK_DGRAM | socket_flags)
                .expect("a socket type with supported flags should be accepted");
        assert_eq!(typ, SocketType::Datagram, "flags {socket_flags:#x} should be stripped");
        assert_eq!(
            flags.descriptor_flags(),
            descriptor_flags,
            "unexpected descriptor flags for {socket_flags:#x}"
        );
        assert_eq!(
            flags.status_flags(),
            status_flags,
            "unexpected status flags for {socket_flags:#x}"
        );
    }
}

/// Tests that a socket type with a bit set that is neither part of the socket type nor a supported
/// creation flag is rejected with `EINVAL`, so callers can fall back to a socket type without it.
#[test]
fn test_socket_type_with_unsupported_flags() {
    for typ in [
        SOCK_STREAM | 0x10,
        SOCK_STREAM | 0x0100_0000,
        SOCK_STREAM | SOCK_CLOEXEC | 0x80,
        -1,
    ] {
        let error: Error = SocketType::try_from_with_flags(typ)
            .expect_err("a socket type with unsupported flags should be rejected");
        assert_eq!(error.code, ErrorCode::InvalidArgument, "unexpected error for {typ:#x}");
    }
}

/// Tests that an unsupported socket type is still rejected when combined with supported creation
/// flags.
#[test]
fn test_unsupported_socket_type_with_flags() {
    use ::sysapi::sys_socket::socket_types::SOCK_RDM;

    for typ in [SOCK_RDM | SOCK_CLOEXEC, SOCK_NONBLOCK] {
        let error: Error = SocketType::try_from_with_flags(typ)
            .expect_err("an unsupported socket type should be rejected");
        assert_eq!(error.code, ErrorCode::BadProtocolType, "unexpected error for {typ:#x}");
    }
}
