// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Unix Platform Implementation
//==================================================================================================

//! Unix-specific networking primitives using libc.

//==================================================================================================
// Type Aliases
//==================================================================================================

pub(crate) type SaFamilyT = libc::sa_family_t;
pub(crate) type SocklenT = libc::socklen_t;
pub(crate) type RawSocket = libc::c_int;

//==================================================================================================
// Socket Constants
//==================================================================================================

pub(crate) const AF_UNSPEC: libc::c_int = libc::AF_UNSPEC;
pub(crate) const AF_INET: libc::c_int = libc::AF_INET;
pub(crate) const AF_INET6: libc::c_int = libc::AF_INET6;
pub(crate) const AF_UNIX: libc::c_int = libc::AF_UNIX;
pub(crate) const SOCK_STREAM: libc::c_int = libc::SOCK_STREAM;
pub(crate) const SOCK_DGRAM: libc::c_int = libc::SOCK_DGRAM;
pub(crate) const SOCK_RAW: libc::c_int = libc::SOCK_RAW;
pub(crate) const SOCK_SEQPACKET: libc::c_int = libc::SOCK_SEQPACKET;
pub(crate) const IPPROTO_IP: libc::c_int = libc::IPPROTO_IP;
pub(crate) const IPPROTO_TCP: libc::c_int = libc::IPPROTO_TCP;
pub(crate) const IPPROTO_UDP: libc::c_int = libc::IPPROTO_UDP;

pub(crate) const INVALID_SOCKET: RawSocket = -1;

//==================================================================================================
// Poll Constants
//==================================================================================================

pub(crate) const PLATFORM_POLLIN: libc::c_short = libc::POLLIN;
pub(crate) const PLATFORM_POLLPRI: libc::c_short = libc::POLLPRI;
pub(crate) const PLATFORM_POLLOUT: libc::c_short = libc::POLLOUT;
pub(crate) const PLATFORM_POLLERR: libc::c_short = libc::POLLERR;
pub(crate) const PLATFORM_POLLHUP: libc::c_short = libc::POLLHUP;
pub(crate) const PLATFORM_POLLNVAL: libc::c_short = libc::POLLNVAL;
pub(crate) const PLATFORM_POLLRDNORM: libc::c_short = libc::POLLRDNORM;
pub(crate) const PLATFORM_POLLRDBAND: libc::c_short = libc::POLLRDBAND;
pub(crate) const PLATFORM_POLLWRNORM: libc::c_short = libc::POLLWRNORM;
pub(crate) const PLATFORM_POLLWRBAND: Option<libc::c_short> = Some(libc::POLLWRBAND);
/// Events of urgent data, which may bring a stream socket to its urgent mark (see
/// [`raw_at_mark()`]).
pub(crate) const PLATFORM_POLLMARK: libc::c_short = libc::POLLPRI;

//==================================================================================================
// Shutdown Constants
//==================================================================================================

pub(crate) const SHUT_RD: libc::c_int = libc::SHUT_RD;
pub(crate) const SHUT_WR: libc::c_int = libc::SHUT_WR;
pub(crate) const SHUT_RDWR: libc::c_int = libc::SHUT_RDWR;

//==================================================================================================
// Socketpair Support
//==================================================================================================

/// Whether `socketpair()` is supported on this platform.
pub(crate) const SOCKETPAIR_SUPPORTED: bool = true;

//==================================================================================================
// Handle Conversion
//==================================================================================================

/// Convert a platform `RawSocket` to the `i32` used in the Nanvix guest ABI.
#[inline]
pub(crate) fn raw_to_i32(s: RawSocket) -> i32 {
    s
}

/// Convert a Nanvix guest `i32` socket fd to the platform `RawSocket`.
#[inline]
pub(crate) fn i32_to_raw(fd: i32) -> RawSocket {
    fd as RawSocket
}

//==================================================================================================
// Error Handling
//==================================================================================================

/// Returns the last socket error code.
#[inline]
pub(crate) fn last_socket_error() -> i32 {
    unsafe { *libc::__errno_location() }
}

/// Check if a socket operation was interrupted by a signal (`EINTR`).
#[inline]
pub(crate) fn is_interrupted(errno: i32) -> bool {
    errno == libc::EINTR
}

/// Check whether a socket operation result indicates failure.
#[inline]
pub(crate) fn socket_failed(result: RawSocket) -> bool {
    result == INVALID_SOCKET
}

//==================================================================================================
// Socket Close
//==================================================================================================

/// Close a socket handle.
#[inline]
pub(crate) unsafe fn close_socket(fd: RawSocket) -> libc::c_int {
    libc::close(fd)
}

//==================================================================================================
// Readiness
//==================================================================================================

/// Entry of a set of descriptors to poll.
pub(crate) type RawPollFd = libc::pollfd;

/// Returns the entry that polls `fd` for `events`.
#[inline]
pub(crate) fn poll_fd(fd: RawSocket, events: libc::c_short) -> RawPollFd {
    libc::pollfd {
        fd,
        events,
        revents: 0,
    }
}

/// Waits until one of `fds` reports one of its events, or an error or hang-up, for at most
/// `timeout` milliseconds, or indefinitely if `timeout` is negative.
#[inline]
pub(crate) fn raw_poll(fds: &mut [RawPollFd], timeout: libc::c_int) -> libc::c_int {
    // SAFETY: `fds` points to `fds.len()` valid entries.
    unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) }
}

/// Creates a latch: a descriptor that polls as readable once it is set, for good. It is an
/// `eventfd` that is never read. Returns -1 on failure, with the platform errno set.
#[inline]
pub(crate) fn raw_latch() -> RawSocket {
    // SAFETY: `eventfd()` takes no pointer.
    unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) }
}

/// Sets the latch `latch`. Returns 0 on success and -1 on failure, with the platform errno set.
///
/// # Safety
///
/// `latch` must be a latch that [`raw_latch()`] created and that is still open.
#[inline]
pub(crate) unsafe fn raw_set_latch(latch: RawSocket) -> libc::c_int {
    let one: u64 = 1;
    match libc::write(latch, (&one as *const u64).cast(), size_of::<u64>()) {
        -1 => -1,
        _ => 0,
    }
}

//==================================================================================================
// Address Types
//==================================================================================================

/// Storage of the host for a socket address of any family.
pub(crate) type SockaddrStorage = libc::sockaddr_storage;

/// IPv4 socket address of the host.
pub(crate) type SockaddrIn = libc::sockaddr_in;

/// IPv4 address of the host.
pub(crate) type InAddr = libc::in_addr;

/// IPv6 socket address of the host.
pub(crate) type SockaddrIn6 = libc::sockaddr_in6;

/// IPv6 address of the host.
pub(crate) type In6Addr = libc::in6_addr;

/// Unix socket address of the host.
pub(crate) type SockaddrUn = libc::sockaddr_un;

//==================================================================================================
// Winsock Initialization (no-op on Unix)
//==================================================================================================

/// On Unix, no initialization is needed.
pub(crate) fn init() -> Result<(), crate::error::NetError> {
    Ok(())
}

//==================================================================================================
// Raw Socket Operations
//==================================================================================================

/// Maximum byte count that can be passed to a single `send()`/`recv()` call.
/// On Unix this is `usize::MAX` (the kernel will clamp internally).
pub(crate) const MAX_IO_LEN: usize = usize::MAX;

/// Raw send operation.
#[inline]
pub(crate) unsafe fn raw_send(
    fd: RawSocket,
    buf: *const u8,
    count: usize,
    flags: libc::c_int,
) -> isize {
    libc::send(fd, buf as *const libc::c_void, count as _, flags) as isize
}

/// Raw recv operation, which also tells in `ancillary` whether ancillary data came with the data
/// (see [`raw_recvfrom()`]).
#[inline]
pub(crate) unsafe fn raw_recv(
    fd: RawSocket,
    buf: *mut u8,
    count: usize,
    flags: libc::c_int,
    ancillary: &mut bool,
) -> isize {
    raw_recvfrom(fd, buf, count, flags, core::ptr::null_mut(), core::ptr::null_mut(), ancillary)
}

/// Raw sendto operation.
#[inline]
pub(crate) unsafe fn raw_sendto(
    fd: RawSocket,
    buf: *const u8,
    count: usize,
    flags: libc::c_int,
    addr: *const libc::sockaddr,
    addrlen: SocklenT,
) -> isize {
    libc::sendto(fd, buf as *const libc::c_void, count as _, flags, addr, addrlen) as isize
}

/// Raw recvfrom operation, through `recvmsg()`, which also tells in `ancillary` whether ancillary
/// data, such as descriptors, came with the data: the call discards it, since it takes none, and
/// Linux ends a receive after the data that carries it, even one with `MSG_WAITALL`. `addr` and
/// `addrlen` may be null.
#[inline]
pub(crate) unsafe fn raw_recvfrom(
    fd: RawSocket,
    buf: *mut u8,
    count: usize,
    flags: libc::c_int,
    addr: *mut libc::sockaddr,
    addrlen: *mut SocklenT,
    ancillary: &mut bool,
) -> isize {
    let mut iov: libc::iovec = libc::iovec {
        iov_base: buf.cast(),
        iov_len: count,
    };
    let mut msg: libc::msghdr = core::mem::zeroed();
    if !addrlen.is_null() {
        msg.msg_name = addr.cast();
        msg.msg_namelen = *addrlen;
    }
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    let result: isize = libc::recvmsg(fd, &mut msg, flags);
    if result >= 0 {
        if !addrlen.is_null() {
            *addrlen = msg.msg_namelen;
        }
        *ancillary = msg.msg_flags & libc::MSG_CTRUNC != 0;
    }
    result
}

/// Raw shutdown operation.
#[inline]
pub(crate) unsafe fn raw_shutdown(fd: RawSocket, how: libc::c_int) -> libc::c_int {
    libc::shutdown(fd, how)
}

/// Raw operation to create a socket, in non-blocking mode. Returns [`INVALID_SOCKET`] on failure,
/// with the platform errno set.
#[inline]
pub(crate) fn raw_socket(
    domain: libc::c_int,
    typ: libc::c_int,
    protocol: libc::c_int,
) -> RawSocket {
    // SAFETY: `socket()` takes no pointer.
    unsafe { libc::socket(domain, typ | libc::SOCK_NONBLOCK, protocol) }
}

/// Raw socketpair operation, which creates the sockets in non-blocking mode.
#[inline]
pub(crate) unsafe fn raw_socketpair(
    domain: libc::c_int,
    typ: libc::c_int,
    protocol: libc::c_int,
    sv: &mut [libc::c_int; 2],
) -> libc::c_int {
    libc::socketpair(domain, typ | libc::SOCK_NONBLOCK, protocol, sv.as_mut_ptr())
}

/// Raw accept operation, which creates the accepted socket in non-blocking mode.
#[inline]
pub(crate) unsafe fn raw_accept(
    fd: RawSocket,
    addr: *mut libc::sockaddr,
    addrlen: *mut SocklenT,
) -> RawSocket {
    libc::accept4(fd, addr, addrlen, libc::SOCK_NONBLOCK)
}

/// Level of the options that apply to sockets of every protocol.
pub(crate) const SOL_SOCKET: libc::c_int = libc::SOL_SOCKET;

/// Option of the socket level that reports and clears the pending error of a socket.
pub(crate) const SO_ERROR: libc::c_int = libc::SO_ERROR;

/// Option of the socket level that reports the type of a socket.
pub(crate) const SO_TYPE: libc::c_int = libc::SO_TYPE;

/// Returns whether the stream socket `fd` is at its urgent mark, where a receive that already got
/// data ends on Linux: whether its next byte is the urgent byte. A socket for which the host cannot
/// tell is taken as not at the mark.
#[inline]
pub(crate) fn raw_at_mark(fd: RawSocket) -> bool {
    /// Request of `ioctl()` that tells whether a socket is at its urgent mark.
    const SIOCATMARK: libc::Ioctl = 0x8905;
    let mut at_mark: libc::c_int = 0;
    // SAFETY: `at_mark` is a valid integer, and the host reports an invalid socket as an error.
    unsafe { libc::ioctl(fd, SIOCATMARK, &mut at_mark) == 0 && at_mark != 0 }
}

/// Raw operation to read the option `name` of the protocol level `level` into the `len` bytes at
/// `value`, which it updates to the size of the value. Returns 0 on success and -1 on failure,
/// with the platform errno set.
#[inline]
pub(crate) unsafe fn raw_getsockopt(
    fd: RawSocket,
    level: libc::c_int,
    name: libc::c_int,
    value: *mut libc::c_void,
    len: &mut SocklenT,
) -> libc::c_int {
    libc::getsockopt(fd, level, name, value, len)
}

/// Raw operation to set the option `name` of the protocol level `level` to the `len` bytes at
/// `value`. Returns 0 on success and -1 on failure, with the platform errno set.
#[inline]
pub(crate) unsafe fn raw_setsockopt(
    fd: RawSocket,
    level: libc::c_int,
    name: libc::c_int,
    value: *const libc::c_void,
    len: SocklenT,
) -> libc::c_int {
    libc::setsockopt(fd, level, name, value, len)
}

//==================================================================================================
// Socket Options
//==================================================================================================

use ::syscall::sys::socket::{
    SocketOption,
    SocketOptionValue,
};

/// Structure of the value of the host option `SO_LINGER`.
pub(crate) type RawLinger = libc::linger;

/// Returns the level and the name of the host option that implements `option`, or `None` if the
/// host does not apply it: Linux applies every option.
pub(crate) fn host_option(option: SocketOption) -> Option<(libc::c_int, libc::c_int)> {
    Some(match option {
        SocketOption::Broadcast => (libc::SOL_SOCKET, libc::SO_BROADCAST),
        SocketOption::Error => (libc::SOL_SOCKET, libc::SO_ERROR),
        SocketOption::KeepAlive => (libc::SOL_SOCKET, libc::SO_KEEPALIVE),
        SocketOption::Linger => (libc::SOL_SOCKET, libc::SO_LINGER),
        SocketOption::NoDelay => (libc::IPPROTO_TCP, libc::TCP_NODELAY),
        SocketOption::ReceiveBuffer => (libc::SOL_SOCKET, libc::SO_RCVBUF),
        SocketOption::ReuseAddress => (libc::SOL_SOCKET, libc::SO_REUSEADDR),
        SocketOption::SendBuffer => (libc::SOL_SOCKET, libc::SO_SNDBUF),
        SocketOption::Type => (libc::SOL_SOCKET, libc::SO_TYPE),
        SocketOption::V6Only => (libc::IPPROTO_IPV6, libc::IPV6_V6ONLY),
    })
}

/// Returns the host structure of the `SO_LINGER` value `[l_onoff, l_linger]`, or `None` if the host
/// cannot represent it.
pub(crate) fn raw_linger([on, seconds]: SocketOptionValue) -> Option<RawLinger> {
    Some(libc::linger {
        l_onoff: on,
        l_linger: seconds,
    })
}

//==================================================================================================
// Message Flags
//==================================================================================================

use ::sysapi::netinet_in::message_flags::{
    MSG_EOR,
    MSG_NOSIGNAL,
    MSG_OOB,
    MSG_PEEK,
    MSG_WAITALL,
};

/// Platform-specific message flag mapping.
/// Returns the array of (nanvix_flag, platform_flag) pairs and a set of flags to silently strip.
pub(crate) fn message_flag_mappings() -> (&'static [(i32, libc::c_int)], &'static [i32]) {
    static MAPPINGS: [(i32, libc::c_int); 5] = [
        (MSG_PEEK, libc::MSG_PEEK),
        (MSG_OOB, libc::MSG_OOB),
        (MSG_WAITALL, libc::MSG_WAITALL),
        (MSG_EOR, libc::MSG_EOR),
        (MSG_NOSIGNAL, libc::MSG_NOSIGNAL),
    ];
    // No flags to silently strip on Unix.
    static STRIP: [i32; 0] = [];
    (&MAPPINGS, &STRIP)
}

//==================================================================================================
// Shutdown Mapping
//==================================================================================================

use ::syscall::sys::socket::Shutdown;

/// Map a Nanvix Shutdown reason to the platform constant.
pub(crate) fn shutdown_to_platform(how: Shutdown) -> libc::c_int {
    match how {
        Shutdown::Read => SHUT_RD,
        Shutdown::Write => SHUT_WR,
        Shutdown::ReadWrite => SHUT_RDWR,
    }
}

//==================================================================================================
// Interface Addresses
//==================================================================================================

/// Returns the unicast IPv4 addresses (network-order octets) of the interfaces of the host, or the
/// error of `getifaddrs()`.
pub(crate) fn interface_ipv4_addresses() -> Result<Vec<[u8; 4]>, i32> {
    let mut list: *mut libc::ifaddrs = ::core::ptr::null_mut();
    // SAFETY: `list` is a valid location for the pointer to the list that `getifaddrs()` allocates.
    if unsafe { libc::getifaddrs(&mut list) } != 0 {
        return Err(last_socket_error());
    }
    let mut addresses: Vec<[u8; 4]> = Vec::new();
    let mut entry: *const libc::ifaddrs = list;
    while !entry.is_null() {
        // SAFETY: `entry` is an entry of the list that `getifaddrs()` returned, which is not freed
        // until the loop ends.
        let interface: &libc::ifaddrs = unsafe { &*entry };
        let address: *const libc::sockaddr = interface.ifa_addr;
        // SAFETY: an address of an entry, if any, starts with its family, and it is a full
        // `sockaddr_in` if that is `AF_INET`. It is read unaligned to need no alignment.
        if !address.is_null() && libc::c_int::from(unsafe { (*address).sa_family }) == libc::AF_INET
        {
            let address: libc::sockaddr_in =
                unsafe { address.cast::<libc::sockaddr_in>().read_unaligned() };
            // The address is in network byte order, so its bytes in memory are its octets.
            let octets: [u8; 4] = address.sin_addr.s_addr.to_ne_bytes();
            addresses.extend(is_unicast(octets).then_some(octets));
        }
        entry = interface.ifa_next;
    }
    // SAFETY: `list` is the list that `getifaddrs()` returned, and it is freed once.
    unsafe { libc::freeifaddrs(list) };
    Ok(addresses)
}

/// Returns whether the address `octets` of an interface is unicast: neither the broadcast address
/// (`255.255.255.255`) nor a multicast group (`224.0.0.0/4`), which Linux can assign (`autojoin`).
fn is_unicast(octets: [u8; 4]) -> bool {
    octets != [255; 4] && !::std::net::Ipv4Addr::from(octets).is_multicast()
}

//==================================================================================================
// Tests
//==================================================================================================

#[cfg(test)]
mod test;
