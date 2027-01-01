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

/// Raw operation to create a socket, in non-blocking and close-on-exec mode. Returns
/// [`INVALID_SOCKET`] on failure, with the platform errno set.
#[inline]
pub(crate) fn raw_socket(
    domain: libc::c_int,
    typ: libc::c_int,
    protocol: libc::c_int,
) -> RawSocket {
    // SAFETY: `socket()` takes no pointer.
    unsafe { libc::socket(domain, typ | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC, protocol) }
}

/// Raw socketpair operation, which creates the sockets in non-blocking and close-on-exec mode.
#[inline]
pub(crate) unsafe fn raw_socketpair(
    domain: libc::c_int,
    typ: libc::c_int,
    protocol: libc::c_int,
    sv: &mut [libc::c_int; 2],
) -> libc::c_int {
    libc::socketpair(
        domain,
        typ | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
        protocol,
        sv.as_mut_ptr(),
    )
}

/// Raw accept operation, which creates the accepted socket in non-blocking and close-on-exec mode.
#[inline]
pub(crate) unsafe fn raw_accept(
    fd: RawSocket,
    addr: *mut libc::sockaddr,
    addrlen: *mut SocklenT,
) -> RawSocket {
    libc::accept4(fd, addr, addrlen, libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC)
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
/// host does not apply it: Linux applies every option but the timeouts, which bound the waits of
/// the calls instead, since the host sockets do not block (see [`crate::cancel`]).
pub(crate) fn host_option(option: SocketOption) -> Option<(libc::c_int, libc::c_int)> {
    Some(match option {
        SocketOption::Broadcast => (libc::SOL_SOCKET, libc::SO_BROADCAST),
        SocketOption::Error => (libc::SOL_SOCKET, libc::SO_ERROR),
        SocketOption::KeepAlive => (libc::SOL_SOCKET, libc::SO_KEEPALIVE),
        SocketOption::Linger => (libc::SOL_SOCKET, libc::SO_LINGER),
        SocketOption::NoDelay => (libc::IPPROTO_TCP, libc::TCP_NODELAY),
        SocketOption::ReceiveBuffer => (libc::SOL_SOCKET, libc::SO_RCVBUF),
        SocketOption::ReceiveTimeout | SocketOption::SendTimeout => return None,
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

use ::std::net::{
    IpAddr,
    Ipv4Addr,
};

/// Returns the unicast IPv4 and IPv6 addresses of the interfaces of the host, or the error of
/// `getifaddrs()`.
pub(crate) fn interface_addresses() -> Result<Vec<IpAddr>, i32> {
    let mut list: *mut libc::ifaddrs = ::core::ptr::null_mut();
    // SAFETY: `list` is a valid location for the pointer to the list that `getifaddrs()` allocates.
    if unsafe { libc::getifaddrs(&mut list) } != 0 {
        return Err(last_socket_error());
    }
    let mut addresses: Vec<IpAddr> = Vec::new();
    let mut entry: *const libc::ifaddrs = list;
    while !entry.is_null() {
        // SAFETY: `entry` is an entry of the list that `getifaddrs()` returned, which is not freed
        // until the loop ends.
        let interface: &libc::ifaddrs = unsafe { &*entry };
        // SAFETY: the address of an entry, if any, is complete for its family.
        if let Some(address) = unsafe { ip_address(interface.ifa_addr) } {
            addresses.extend(is_unicast(address).then_some(address));
        }
        entry = interface.ifa_next;
    }
    // SAFETY: `list` is the list that `getifaddrs()` returned, and it is freed once.
    unsafe { libc::freeifaddrs(list) };
    Ok(addresses)
}

///
/// # Description
///
/// Returns the IPv4 or IPv6 address of the socket address `address`, or `None` if it is null or of
/// another family.
///
/// # Safety
///
/// `address` is null, or it points to a socket address that is complete for its family.
///
unsafe fn ip_address(address: *const libc::sockaddr) -> Option<IpAddr> {
    if address.is_null() {
        return None;
    }
    // SAFETY: the address starts with its family.
    match libc::c_int::from(unsafe { (*address).sa_family }) {
        libc::AF_INET => {
            // SAFETY: the address is a complete `sockaddr_in`, read unaligned to need no alignment.
            let address: libc::sockaddr_in =
                unsafe { address.cast::<libc::sockaddr_in>().read_unaligned() };
            // The address is in network byte order, so its bytes in memory are its octets.
            Some(IpAddr::from(address.sin_addr.s_addr.to_ne_bytes()))
        },
        libc::AF_INET6 => {
            // SAFETY: the address is a complete `sockaddr_in6`, read unaligned to need no
            // alignment.
            let address: libc::sockaddr_in6 =
                unsafe { address.cast::<libc::sockaddr_in6>().read_unaligned() };
            Some(IpAddr::from(address.sin6_addr.s6_addr))
        },
        _ => None,
    }
}

/// Returns whether the address `addr` of an interface is unicast: neither the broadcast address
/// (`255.255.255.255`) nor a multicast group (`224.0.0.0/4` or `ff00::/8`), which Linux can assign
/// (`autojoin`).
fn is_unicast(addr: IpAddr) -> bool {
    addr != IpAddr::V4(Ipv4Addr::BROADCAST) && !addr.is_multicast()
}

use ::std::os::fd::{
    AsRawFd,
    FromRawFd,
    OwnedFd,
};

/// Creates a socket that is closed on `exec()`, or returns the error of the host.
fn new_socket(
    domain: libc::c_int,
    kind: libc::c_int,
    protocol: libc::c_int,
) -> Result<OwnedFd, i32> {
    // SAFETY: the call takes no pointer.
    let socket: RawSocket = unsafe { libc::socket(domain, kind | libc::SOCK_CLOEXEC, protocol) };
    if socket_failed(socket) {
        return Err(last_socket_error());
    }
    // SAFETY: the socket is new, and nothing else owns it.
    Ok(unsafe { OwnedFd::from_raw_fd(socket) })
}

/// Creates a routing socket of netlink that does not block, or returns the error of the host.
fn routing_socket() -> Result<OwnedFd, i32> {
    new_socket(libc::AF_NETLINK, libc::SOCK_RAW | libc::SOCK_NONBLOCK, libc::NETLINK_ROUTE)
}

/// Watch of the IPv4 and IPv6 addresses of the interfaces of the host: a netlink socket that
/// receives a message each time one is added or removed, which Linux sends before the change takes
/// effect.
pub(crate) struct AddressWatch {
    /// Netlink socket, which does not block.
    socket: OwnedFd,
}

impl AddressWatch {
    /// Creates a watch, or returns the error of creating its socket.
    pub(crate) fn new() -> Result<Self, i32> {
        let socket: OwnedFd = routing_socket()?;
        // SAFETY: an all-zero `sockaddr_nl` is valid.
        let mut address: libc::sockaddr_nl = unsafe { ::core::mem::zeroed() };
        address.nl_family = libc::AF_NETLINK as libc::sa_family_t;
        address.nl_groups = (libc::RTMGRP_IPV4_IFADDR | libc::RTMGRP_IPV6_IFADDR) as u32;
        let length: SocklenT = size_of::<libc::sockaddr_nl>() as SocklenT;
        // SAFETY: `address` is valid for reads of `length` bytes.
        if unsafe { libc::bind(socket.as_raw_fd(), (&raw const address).cast(), length) } != 0 {
            return Err(last_socket_error());
        }
        Ok(Self { socket })
    }

    /// Returns whether an address changed since the last call, or since the watch was created.
    /// Lost messages and a failure to receive them may hide a change, so they count as one.
    pub(crate) fn take(&mut self) -> bool {
        let mut changed: bool = false;
        // The content of a message does not matter, so a short buffer truncates it.
        let mut buffer: [u8; 64] = [0; 64];
        loop {
            // SAFETY: `buffer` is valid for writes of its length.
            let received: isize = unsafe {
                libc::recv(self.socket.as_raw_fd(), buffer.as_mut_ptr().cast(), buffer.len(), 0)
            };
            if received >= 0 {
                changed = true;
                continue;
            }
            match last_socket_error() {
                libc::EAGAIN => return changed,
                libc::EINTR => {},
                libc::ENOBUFS => changed = true,
                _ => return true,
            }
        }
    }
}

//==================================================================================================
// Local Delivery
//==================================================================================================

use crate::filter::Transport;

/// Attribute of a route request with the IP protocol of the traffic, which the `libc` crate does
/// not define.
const RTA_IP_PROTO: libc::c_ushort = 27;

/// Attribute of a route request with the destination port of the traffic, which the `libc` crate
/// does not define.
const RTA_DPORT: libc::c_ushort = 29;

/// Header of a routing message (`struct rtmsg`), which the `libc` crate does not define.
#[repr(C)]
#[derive(Clone, Copy, Default)]
// The kernel reads the fields of a request.
#[allow(dead_code)]
struct RouteHeader {
    family: u8,
    destination_length: u8,
    source_length: u8,
    tos: u8,
    table: u8,
    protocol: u8,
    scope: u8,
    kind: u8,
    flags: u32,
}

/// Attribute of a routing message with a value of at most `N` bytes, a multiple of 4 (32 bits by
/// default), to which it pads the value.
#[repr(C)]
#[allow(dead_code)]
struct RouteAttribute<const N: usize = 4> {
    header: libc::rtattr,
    value: [u8; N],
}

impl<const N: usize> RouteAttribute<N> {
    /// Creates the attribute `kind` with `value`.
    fn new<const M: usize>(kind: libc::c_ushort, value: [u8; M]) -> Self {
        const { assert!(M <= N) };
        let mut padded: [u8; N] = [0; N];
        padded[..M].copy_from_slice(&value);
        let header: libc::rtattr = libc::rtattr {
            rta_len: (size_of::<libc::rtattr>() + M) as libc::c_ushort,
            rta_type: kind,
        };
        Self {
            header,
            value: padded,
        }
    }
}

/// Request of the route that a socket takes to a destination of `N` bytes (`RTM_GETROUTE`), for
/// traffic of a protocol to a port, which its last two attributes give, if known.
#[repr(C)]
#[allow(dead_code)]
struct RouteRequest<const N: usize> {
    header: libc::nlmsghdr,
    route: RouteHeader,
    destination: RouteAttribute<N>,
    device: RouteAttribute,
    mark: RouteAttribute,
    protocol: RouteAttribute,
    port: RouteAttribute,
}

/// Sequence number of a route request, which has a socket of its own.
const ROUTE_REQUEST_SEQUENCE: u32 = 1;

/// Returns whether the host delivers traffic that a socket of the network daemon sends to `addr`
/// to itself: whether the route of the host to `addr` for that socket is a local one, for the
/// traffic of `flow` (its transport and destination port), if known. An error reply, such as the
/// one for a destination without a route, means that it is not. Returns the error of the host if
/// the lookup fails, such as before Linux 5.1, which cannot tell the device of a socket
/// (`SO_BINDTOIFINDEX`).
pub(crate) fn delivers_locally(addr: IpAddr, flow: Option<(Transport, u16)>) -> Result<bool, i32> {
    match addr {
        IpAddr::V4(addr) => routes_locally(libc::AF_INET, addr.octets(), flow),
        IpAddr::V6(addr) => routes_locally(libc::AF_INET6, addr.octets(), flow),
    }
}

/// Returns what [`delivers_locally`] does for `addr`, an address of the family `family`.
fn routes_locally<const N: usize>(
    family: libc::c_int,
    addr: [u8; N],
    flow: Option<(Transport, u16)>,
) -> Result<bool, i32> {
    // The guest cannot set the socket options that steer routing (the device, the mark, and the
    // type of service), so the sockets of the daemon have the device and the mark that the host
    // gives a new one of the family of `addr`, as `ip vrf exec` binds each to the device of a VRF.
    let probe: OwnedFd = new_socket(family, libc::SOCK_DGRAM, 0)?;
    let option = |name: libc::c_int| -> Result<libc::c_int, i32> {
        let mut value: libc::c_int = 0;
        let mut length: SocklenT = size_of::<libc::c_int>() as SocklenT;
        let value_ptr: *mut libc::c_void = (&raw mut value).cast();
        // SAFETY: `value` is valid for writes of `length` bytes, and the host reports an invalid
        // socket as an error.
        match unsafe {
            raw_getsockopt(probe.as_raw_fd(), libc::SOL_SOCKET, name, value_ptr, &mut length)
        } {
            0 => Ok(value),
            _ => Err(last_socket_error()),
        }
    };
    let device: libc::c_int = option(libc::SO_BINDTOIFINDEX)?;
    let mark: libc::c_int = option(libc::SO_MARK)?;
    // Routing rules may match the protocol and the ports of the traffic. The request gives the
    // protocol and the destination port, if known, and leaves out their attributes otherwise. The
    // source address and port are not known: the host picks them when a socket connects or sends.
    let full: usize = size_of::<RouteRequest<N>>();
    let (protocol, port, length): (libc::c_int, u16, usize) = match flow {
        Some((Transport::Tcp, port)) => (libc::IPPROTO_TCP, port, full),
        Some((Transport::Udp, port)) => (libc::IPPROTO_UDP, port, full),
        None => (0, 0, full - 2 * size_of::<RouteAttribute>()),
    };
    let request: RouteRequest<N> = RouteRequest {
        header: libc::nlmsghdr {
            nlmsg_len: length as u32,
            nlmsg_type: libc::RTM_GETROUTE,
            nlmsg_flags: libc::NLM_F_REQUEST as u16,
            nlmsg_seq: ROUTE_REQUEST_SEQUENCE,
            nlmsg_pid: 0,
        },
        route: RouteHeader {
            family: family as u8,
            destination_length: (8 * N) as u8,
            ..RouteHeader::default()
        },
        destination: RouteAttribute::new(libc::RTA_DST, addr),
        device: RouteAttribute::new(libc::RTA_OIF, device.to_ne_bytes()),
        mark: RouteAttribute::new(libc::RTA_MARK, mark.to_ne_bytes()),
        protocol: RouteAttribute::new(RTA_IP_PROTO, [protocol as u8]),
        port: RouteAttribute::new(RTA_DPORT, port.to_be_bytes()),
    };
    let socket: OwnedFd = routing_socket()?;
    // SAFETY: an all-zero `sockaddr_nl` is valid.
    let mut kernel: libc::sockaddr_nl = unsafe { ::core::mem::zeroed() };
    kernel.nl_family = libc::AF_NETLINK as libc::sa_family_t;
    // SAFETY: `request` and `kernel` are valid for reads of their sizes.
    let sent: isize = unsafe {
        libc::sendto(
            socket.as_raw_fd(),
            (&raw const request).cast(),
            length,
            0,
            (&raw const kernel).cast(),
            size_of::<libc::sockaddr_nl>() as SocklenT,
        )
    };
    if sent < 0 {
        return Err(last_socket_error());
    }
    // The kernel replies before `sendto()` returns, so the reply is not waited for. It holds a
    // header, and a routing message or an error code, which the rest of the buffer may truncate.
    let mut reply: [u32; 64] = [0; 64];
    // SAFETY: `reply` is valid for writes of its size.
    let received: isize = unsafe {
        libc::recv(socket.as_raw_fd(), reply.as_mut_ptr().cast(), size_of_val(&reply), 0)
    };
    let received: usize = usize::try_from(received).map_err(|_| last_socket_error())?;
    let message: *const libc::nlmsghdr = reply.as_ptr().cast();
    // SAFETY: the header is in `reply`, and aligned like it.
    let header: libc::nlmsghdr = unsafe { message.read() };
    if received < size_of::<libc::nlmsghdr>() + size_of::<RouteHeader>()
        || header.nlmsg_seq != ROUTE_REQUEST_SEQUENCE
    {
        return Err(libc::EBADMSG);
    }
    if libc::c_int::from(header.nlmsg_type) == libc::NLMSG_ERROR {
        return Ok(false);
    }
    if header.nlmsg_type != libc::RTM_NEWROUTE {
        return Err(libc::EBADMSG);
    }
    // SAFETY: the routing message follows the header in `reply`, aligned like it.
    let route: RouteHeader = unsafe { message.add(1).cast::<RouteHeader>().read() };
    Ok(route.kind == libc::RTN_LOCAL)
}

//==================================================================================================
// Tests
//==================================================================================================

#[cfg(test)]
mod test;
