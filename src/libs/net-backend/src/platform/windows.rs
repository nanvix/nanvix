// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Windows Platform Implementation
//==================================================================================================

//! Windows-specific networking primitives using Winsock2.

//==================================================================================================
// Type Aliases
//==================================================================================================

pub(crate) type SaFamilyT = libc::c_ushort;
pub(crate) type SocklenT = libc::c_int;
pub(crate) type RawSocket = libc::SOCKET;

//==================================================================================================
// Socket Constants
//==================================================================================================

pub(crate) const AF_UNSPEC: libc::c_int = 0;
pub(crate) const AF_INET: libc::c_int = 2;
pub(crate) const AF_INET6: libc::c_int = 23;
pub(crate) const AF_UNIX: libc::c_int = 1;
pub(crate) const SOCK_STREAM: libc::c_int = 1;
pub(crate) const SOCK_DGRAM: libc::c_int = 2;
pub(crate) const SOCK_RAW: libc::c_int = 3;
pub(crate) const SOCK_SEQPACKET: libc::c_int = 5;
pub(crate) const IPPROTO_IP: libc::c_int = 0;
pub(crate) const IPPROTO_TCP: libc::c_int = 6;
pub(crate) const IPPROTO_UDP: libc::c_int = 17;

pub(crate) const INVALID_SOCKET: RawSocket = !0usize;

//==================================================================================================
// Poll Constants
//==================================================================================================

// Guest POLLIN means normal data, whereas Winsock's aggregate POLLIN also includes POLLRDBAND.
pub(crate) const PLATFORM_POLLIN: libc::c_short = 0x0100;
// The Microsoft Winsock provider rejects POLLPRI but reports urgent data as POLLRDBAND.
pub(crate) const PLATFORM_POLLPRI: libc::c_short = 0x0200;
pub(crate) const PLATFORM_POLLOUT: libc::c_short = 0x0010;
pub(crate) const PLATFORM_POLLERR: libc::c_short = 0x0001;
pub(crate) const PLATFORM_POLLHUP: libc::c_short = 0x0002;
pub(crate) const PLATFORM_POLLNVAL: libc::c_short = 0x0004;
pub(crate) const PLATFORM_POLLRDNORM: libc::c_short = 0x0100;
pub(crate) const PLATFORM_POLLRDBAND: libc::c_short = 0x0200;
pub(crate) const PLATFORM_POLLWRNORM: libc::c_short = 0x0010;
// The Microsoft Winsock provider rejects this request bit with WSAEINVAL.
pub(crate) const PLATFORM_POLLWRBAND: Option<libc::c_short> = None;
/// Events of urgent data, which may bring a stream socket to its urgent mark: none, since there is
/// no mark to stop at (see [`raw_at_mark()`]).
pub(crate) const PLATFORM_POLLMARK: libc::c_short = 0;

//==================================================================================================
// Shutdown Constants
//==================================================================================================

pub(crate) const SHUT_RD: libc::c_int = 0; // SD_RECEIVE
pub(crate) const SHUT_WR: libc::c_int = 1; // SD_SEND
pub(crate) const SHUT_RDWR: libc::c_int = 2; // SD_BOTH

//==================================================================================================
// Socketpair Support
//==================================================================================================

/// Whether `socketpair()` is supported on this platform.
pub(crate) const SOCKETPAIR_SUPPORTED: bool = false;

//==================================================================================================
// Handle Conversion
//==================================================================================================

/// Convert a platform `RawSocket` to the `i32` used in the Nanvix guest ABI.
///
/// On 64-bit Windows, `SOCKET` is `usize`. Handles returned by Winsock fit in the lower
/// 32 bits in practice, but this function validates the range and panics on overflow to
/// prevent silent truncation.
#[inline]
pub(crate) fn raw_to_i32(s: RawSocket) -> i32 {
    i32::try_from(s).expect("SOCKET handle exceeds i32 range")
}

/// Convert a Nanvix guest `i32` socket fd to the platform `RawSocket`.
///
/// Negative values are sign-extended to `usize`, which maps to `INVALID_SOCKET` on
/// 64-bit Windows. This is intentional: callers pass -1 to test error paths.
#[inline]
pub(crate) fn i32_to_raw(fd: i32) -> RawSocket {
    fd as RawSocket
}

//==================================================================================================
// Error Handling
//==================================================================================================

/// Returns the last socket error code (calls `WSAGetLastError`).
#[inline]
pub(crate) fn last_socket_error() -> i32 {
    unsafe { winsock::WSAGetLastError() }
}

/// Check if a socket operation returned an interrupted error.
#[inline]
pub(crate) fn is_interrupted(errno: i32) -> bool {
    errno == winsock::WSAEINTR
}

/// Check whether a socket operation result indicates failure.
#[inline]
pub(crate) fn socket_failed(result: RawSocket) -> bool {
    result == INVALID_SOCKET
}

//==================================================================================================
// Socket Close
//==================================================================================================

/// Close a socket handle (calls `closesocket`).
#[inline]
pub(crate) unsafe fn close_socket(fd: RawSocket) -> libc::c_int {
    winsock::closesocket(fd)
}

//==================================================================================================
// Readiness
//==================================================================================================

/// Entry of a set of sockets to poll.
pub(crate) type RawPollFd = winsock::WSAPOLLFD;

/// Returns the entry that polls `fd` for `events`.
#[inline]
pub(crate) fn poll_fd(fd: RawSocket, events: libc::c_short) -> RawPollFd {
    winsock::WSAPOLLFD {
        fd,
        events,
        revents: 0,
    }
}

/// Waits until one of `fds` reports one of its events, or an error or hang-up, for at most
/// `timeout` milliseconds, or indefinitely if `timeout` is negative (calls `WSAPoll`).
///
/// Before Windows 10 version 2004, `WSAPoll()` does not report that a pending `connect()` failed;
/// since then, it reports `POLLHUP | POLLERR | POLLWRNORM` for it.
#[inline]
pub(crate) fn raw_poll(fds: &mut [RawPollFd], timeout: libc::c_int) -> libc::c_int {
    // SAFETY: `fds` points to `fds.len()` valid entries.
    unsafe { winsock::WSAPoll(fds.as_mut_ptr(), fds.len() as libc::c_ulong, timeout) }
}

/// Creates a latch: a socket that polls as readable once it is set, for good. `WSAPoll()` polls
/// sockets only, so it is a UDP socket that is bound to the loopback address and connected to
/// itself, and that is set by sending it a datagram that is never read. Returns
/// [`INVALID_SOCKET`] on failure, with the error retrievable via `WSAGetLastError`.
pub(crate) fn raw_latch() -> RawSocket {
    // SAFETY: `addr` and `len` describe a valid address, and the socket is closed on failure.
    unsafe {
        let latch: RawSocket = libc::socket(AF_INET, SOCK_DGRAM, IPPROTO_UDP);
        if latch == INVALID_SOCKET {
            return INVALID_SOCKET;
        }
        if no_inherit(latch) == INVALID_SOCKET {
            return INVALID_SOCKET;
        }
        let mut addr: SockaddrIn = SockaddrIn {
            sin_family: AF_INET as SaFamilyT,
            sin_port: 0,
            sin_addr: InAddr {
                s_addr: u32::from_ne_bytes([127, 0, 0, 1]),
            },
            sin_zero: [0; 8],
        };
        let name: *mut libc::sockaddr = (&raw mut addr).cast();
        let mut len: SocklenT = size_of::<SockaddrIn>() as SocklenT;
        if libc::bind(latch, name, len) != 0
            || libc::getsockname(latch, name, &mut len) != 0
            || libc::connect(latch, name, len) != 0
        {
            let error: libc::c_int = winsock::WSAGetLastError();
            winsock::closesocket(latch);
            winsock::WSASetLastError(error);
            return INVALID_SOCKET;
        }
        latch
    }
}

/// Sets the latch `latch`. Returns 0 on success and -1 on failure, with the error retrievable via
/// `WSAGetLastError`.
///
/// # Safety
///
/// `latch` must be a latch that [`raw_latch()`] created and that is still open.
#[inline]
pub(crate) unsafe fn raw_set_latch(latch: RawSocket) -> libc::c_int {
    let datagram: [libc::c_char; 1] = [0];
    match winsock::send(latch, datagram.as_ptr(), 1, 0) {
        1 => 0,
        _ => -1,
    }
}

//==================================================================================================
// Address Types
//==================================================================================================

/// Storage of the host for a socket address of any family (`SOCKADDR_STORAGE`).
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct SockaddrStorage {
    pub(crate) ss_family: SaFamilyT,
    _ss_pad1: [u8; 6],
    _ss_align: i64,
    _ss_pad2: [u8; 112],
}
const _: () = assert!(size_of::<SockaddrStorage>() == 128);

/// IPv4 socket address of the host (`SOCKADDR_IN`). The backend writes some fields only.
#[repr(C)]
#[derive(Clone, Copy)]
#[allow(dead_code)]
pub(crate) struct SockaddrIn {
    pub(crate) sin_family: SaFamilyT,
    pub(crate) sin_port: u16,
    pub(crate) sin_addr: InAddr,
    pub(crate) sin_zero: [u8; 8],
}
const _: () = assert!(size_of::<SockaddrIn>() == 16);

/// IPv4 address of the host (`IN_ADDR`), in network byte order.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct InAddr {
    pub(crate) s_addr: u32,
}

/// IPv6 socket address of the host (`SOCKADDR_IN6`). The backend writes some fields only.
#[repr(C)]
#[derive(Clone, Copy)]
#[allow(dead_code)]
pub(crate) struct SockaddrIn6 {
    pub(crate) sin6_family: SaFamilyT,
    pub(crate) sin6_port: u16,
    pub(crate) sin6_flowinfo: u32,
    pub(crate) sin6_addr: In6Addr,
    pub(crate) sin6_scope_id: u32,
}
const _: () = assert!(size_of::<SockaddrIn6>() == 28);

/// IPv6 address of the host (`IN6_ADDR`).
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct In6Addr {
    pub(crate) s6_addr: [u8; 16],
}

/// Unix socket address of the host (`SOCKADDR_UN`). The backend writes some fields only.
#[repr(C)]
#[derive(Clone, Copy)]
#[allow(dead_code)]
pub(crate) struct SockaddrUn {
    pub(crate) sun_family: SaFamilyT,
    pub(crate) sun_path: [libc::c_char; 108],
}
const _: () = assert!(size_of::<SockaddrUn>() == 110);

//==================================================================================================
// Winsock Initialization
//==================================================================================================

/// Initializes Winsock. Must be called before any socket operation.
///
/// Returns `Err` if `WSAStartup` fails. The result is cached so that subsequent calls
/// return immediately without re-initializing.
pub(crate) fn init() -> Result<(), crate::error::NetError> {
    use ::std::sync::OnceLock;
    static INIT: OnceLock<Result<(), ::sys::error::ErrorCode>> = OnceLock::new();
    let result: &Result<(), ::sys::error::ErrorCode> = INIT.get_or_init(|| unsafe {
        let mut wsa_data: winsock::WSADATA = core::mem::zeroed();
        let ret: libc::c_int = winsock::WSAStartup(0x0202, &mut wsa_data);
        if ret != 0 {
            ::log::error!("WSAStartup failed with error: {ret}");
            Err(::sys::error::ErrorCode::IoErr)
        } else {
            Ok(())
        }
    });
    result.map_err(crate::error::NetError::Errno)
}

//==================================================================================================
// Raw Socket Operations
//==================================================================================================

/// Maximum byte count that can be passed to a single Winsock `send()`/`recv()` call.
pub(crate) const MAX_IO_LEN: usize = libc::c_int::MAX as usize;

/// Raw send operation (calls Winsock `send`).
///
/// # Safety
///
/// `buf` must point to at least `count` readable bytes. `count` must not exceed
/// `libc::c_int::MAX`; the caller is responsible for validating this.
#[inline]
pub(crate) unsafe fn raw_send(
    fd: RawSocket,
    buf: *const u8,
    count: usize,
    flags: libc::c_int,
) -> isize {
    winsock::send(fd, buf as *const libc::c_char, count as libc::c_int, flags) as isize
}

/// Raw recv operation (calls Winsock `recv`), which also tells in `ancillary` whether ancillary
/// data came with the data: never, since Windows stream sockets carry none.
///
/// # Safety
///
/// `buf` must point to at least `count` writable bytes. `count` must not exceed
/// `libc::c_int::MAX`; the caller is responsible for validating this.
#[inline]
pub(crate) unsafe fn raw_recv(
    fd: RawSocket,
    buf: *mut u8,
    count: usize,
    flags: libc::c_int,
    ancillary: &mut bool,
) -> isize {
    *ancillary = false;
    winsock::recv(fd, buf as *mut libc::c_char, count as libc::c_int, flags) as isize
}

/// Raw sendto operation (calls Winsock `sendto`).
///
/// # Safety
///
/// `buf` must point to at least `count` readable bytes. `count` must not exceed
/// `libc::c_int::MAX`; the caller is responsible for validating this. `addr` must point to a
/// valid socket address of `addrlen` bytes.
#[inline]
pub(crate) unsafe fn raw_sendto(
    fd: RawSocket,
    buf: *const u8,
    count: usize,
    flags: libc::c_int,
    addr: *const libc::sockaddr,
    addrlen: SocklenT,
) -> isize {
    winsock::sendto(fd, buf as *const libc::c_char, count as libc::c_int, flags, addr, addrlen)
        as isize
}

/// Raw recvfrom operation (calls Winsock `recvfrom`), which also tells in `ancillary` whether
/// ancillary data came with the data: never, since Windows stream sockets carry none.
///
/// # Safety
///
/// `buf` must point to at least `count` writable bytes. `count` must not exceed
/// `libc::c_int::MAX`; the caller is responsible for validating this. `addr` and `addrlen` must
/// point to a valid socket address buffer and its length.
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
    *ancillary = false;
    winsock::recvfrom(fd, buf as *mut libc::c_char, count as libc::c_int, flags, addr, addrlen)
        as isize
}

/// Raw shutdown operation (calls Winsock `shutdown`).
#[inline]
pub(crate) unsafe fn raw_shutdown(fd: RawSocket, how: libc::c_int) -> libc::c_int {
    winsock::shutdown(fd, how)
}

/// Raw socketpair operation — not supported on Windows.
/// Always returns -1. Caller must check `SOCKETPAIR_SUPPORTED` first.
#[inline]
pub(crate) unsafe fn raw_socketpair(
    _domain: libc::c_int,
    _typ: libc::c_int,
    _protocol: libc::c_int,
    _sv: &mut [libc::c_int; 2],
) -> libc::c_int {
    -1
}

/// Raw operation to create a socket, in non-blocking mode. Returns [`INVALID_SOCKET`] on failure,
/// with the error retrievable via `WSAGetLastError`.
#[inline]
pub(crate) fn raw_socket(
    domain: libc::c_int,
    typ: libc::c_int,
    protocol: libc::c_int,
) -> RawSocket {
    // SAFETY: `socket()` takes no pointer, and `nonblocking()` gets the socket that it created.
    unsafe { nonblocking(libc::socket(domain, typ, protocol)) }
}

/// Raw accept operation, which switches the accepted socket to non-blocking mode.
#[inline]
pub(crate) unsafe fn raw_accept(
    fd: RawSocket,
    addr: *mut libc::sockaddr,
    addrlen: *mut SocklenT,
) -> RawSocket {
    nonblocking(libc::accept(fd, addr, addrlen))
}

/// Switches the socket `socket`, which was just created, to non-blocking mode with
/// `ioctlsocket(FIONBIO)` and makes it non-inheritable, and closes it if either fails. Returns the
/// socket, or [`INVALID_SOCKET`] if it is invalid or was closed, with the error retrievable via
/// `WSAGetLastError`.
///
/// # Safety
///
/// `socket` must be [`INVALID_SOCKET`] or a socket of this process that no one else uses yet.
unsafe fn nonblocking(socket: RawSocket) -> RawSocket {
    if socket == INVALID_SOCKET {
        return INVALID_SOCKET;
    }
    let mut mode: libc::c_ulong = 1;
    if winsock::ioctlsocket(socket, winsock::FIONBIO, &mut mode) != 0 {
        let error: libc::c_int = winsock::WSAGetLastError();
        winsock::closesocket(socket);
        winsock::WSASetLastError(error);
        return INVALID_SOCKET;
    }
    // Winsock sockets are inheritable by default, so any child spawned while one is open would
    // keep its address bound and its connection alive after the backend closes it.
    no_inherit(socket)
}

/// Clears `HANDLE_FLAG_INHERIT` on the socket `socket` and closes it if that fails. Returns the
/// socket, or [`INVALID_SOCKET`] if it is invalid or was closed, with the error retrievable via
/// `WSAGetLastError`.
///
/// # Safety
///
/// `socket` must be [`INVALID_SOCKET`] or a socket of this process that no one else uses yet.
unsafe fn no_inherit(socket: RawSocket) -> RawSocket {
    if socket == INVALID_SOCKET {
        return INVALID_SOCKET;
    }
    if ::windows_sys::Win32::Foundation::SetHandleInformation(
        socket as ::windows_sys::Win32::Foundation::HANDLE,
        ::windows_sys::Win32::Foundation::HANDLE_FLAG_INHERIT,
        0,
    ) != 0
    {
        return socket;
    }
    let error: libc::c_int = ::windows_sys::Win32::Foundation::GetLastError() as libc::c_int;
    winsock::closesocket(socket);
    winsock::WSASetLastError(error);
    INVALID_SOCKET
}

/// Level of the options that apply to sockets of every protocol.
pub(crate) const SOL_SOCKET: libc::c_int = winsock::SOL_SOCKET;

/// Option of the socket level that reports and clears the pending error of a socket.
pub(crate) const SO_ERROR: libc::c_int = 0x1007;

/// Option of the socket level that reports the type of a socket.
pub(crate) const SO_TYPE: libc::c_int = 0x1008;

/// Returns whether the stream socket `fd` is at its urgent mark, where a receive that already got
/// data ends on Linux: never, since receives cross the mark on Windows. With `ab`, an urgent byte
/// and `cd` queued, a `recv()` of four bytes returns `abcd`, and a blocking one with `MSG_WAITALL`
/// and only `ab` and the urgent byte queued waits for `cd`.
#[inline]
pub(crate) fn raw_at_mark(_fd: RawSocket) -> bool {
    false
}

/// Raw operation to read the option `name` of the protocol level `level` into the `len` bytes at
/// `value`, which it updates to the size of the value. Returns 0 on success and `SOCKET_ERROR` (-1)
/// on failure, with the error retrievable via `WSAGetLastError`.
#[inline]
pub(crate) unsafe fn raw_getsockopt(
    fd: RawSocket,
    level: libc::c_int,
    name: libc::c_int,
    value: *mut libc::c_void,
    len: &mut SocklenT,
) -> libc::c_int {
    libc::getsockopt(fd, level, name, value.cast(), len)
}

/// Raw operation to set the option `name` of the protocol level `level` to the `len` bytes at
/// `value`. Returns 0 on success and `SOCKET_ERROR` (-1) on failure, with the error retrievable via
/// `WSAGetLastError`.
#[inline]
pub(crate) unsafe fn raw_setsockopt(
    fd: RawSocket,
    level: libc::c_int,
    name: libc::c_int,
    value: *const libc::c_void,
    len: SocklenT,
) -> libc::c_int {
    libc::setsockopt(fd, level, name, value.cast(), len)
}

//==================================================================================================
// Socket Options
//==================================================================================================

use ::syscall::sys::socket::{
    SocketOption,
    SocketOptionValue,
};

/// Structure of the value of the host option `SO_LINGER`, whose members are `u_short`s.
pub(crate) type RawLinger = winsock::LINGER;

/// Returns the level and the name of the host option that implements `option`, or `None` if the
/// host does not apply it: Windows does not apply `SO_REUSEADDR`, which lets a socket bind a port
/// that another socket uses, while Windows reuses the addresses of closed connections anyway, nor
/// the timeouts, which bound the waits of the calls instead, since the host sockets do not block
/// (see [`crate::cancel`]).
pub(crate) fn host_option(option: SocketOption) -> Option<(libc::c_int, libc::c_int)> {
    match option {
        SocketOption::Broadcast => Some((SOL_SOCKET, winsock::SO_BROADCAST)),
        SocketOption::Error => Some((SOL_SOCKET, SO_ERROR)),
        SocketOption::KeepAlive => Some((SOL_SOCKET, winsock::SO_KEEPALIVE)),
        SocketOption::Linger => Some((SOL_SOCKET, winsock::SO_LINGER)),
        SocketOption::NoDelay => Some((IPPROTO_TCP, winsock::TCP_NODELAY)),
        SocketOption::ReceiveBuffer => Some((SOL_SOCKET, winsock::SO_RCVBUF)),
        SocketOption::ReceiveTimeout | SocketOption::ReuseAddress | SocketOption::SendTimeout => {
            None
        },
        SocketOption::SendBuffer => Some((SOL_SOCKET, winsock::SO_SNDBUF)),
        SocketOption::Type => Some((SOL_SOCKET, SO_TYPE)),
        SocketOption::V6Only => Some((winsock::IPPROTO_IPV6, winsock::IPV6_V6ONLY)),
    }
}

/// Returns the host structure of the `SO_LINGER` value `[l_onoff, l_linger]`, or `None` if the host
/// cannot represent it.
pub(crate) fn raw_linger([on, seconds]: SocketOptionValue) -> Option<RawLinger> {
    Some(winsock::LINGER {
        l_onoff: u16::try_from(on).ok()?,
        l_linger: u16::try_from(seconds).ok()?,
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
    static MAPPINGS: [(i32, libc::c_int); 3] = [
        (MSG_PEEK, winsock::MSG_PEEK),
        (MSG_OOB, winsock::MSG_OOB),
        (MSG_WAITALL, winsock::MSG_WAITALL),
    ];
    // MSG_NOSIGNAL and MSG_EOR don't exist on Windows; strip them silently.
    static STRIP: [i32; 2] = [MSG_NOSIGNAL, MSG_EOR];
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

use ::std::net::IpAddr;
use ::windows_sys::Win32::{
    Foundation::{
        ERROR_NOT_FOUND,
        NO_ERROR,
    },
    NetworkManagement::IpHelper::{
        FreeMibTable,
        GetUnicastIpAddressTable,
        MIB_UNICASTIPADDRESS_ROW,
        MIB_UNICASTIPADDRESS_TABLE,
    },
    Networking::WinSock::{
        IpDadStateDeprecated,
        IpDadStatePreferred,
        AF_INET as WINSOCK_AF_INET,
        AF_INET6 as WINSOCK_AF_INET6,
        AF_UNSPEC as WINSOCK_AF_UNSPEC,
        SOCKADDR_INET,
    },
};

/// Returns the unicast IPv4 and IPv6 addresses of the interfaces of the host, or the error of
/// `GetUnicastIpAddressTable()`; their anycast addresses are in another table.
pub(crate) fn interface_addresses() -> Result<Vec<IpAddr>, i32> {
    let mut table: *mut MIB_UNICASTIPADDRESS_TABLE = ::core::ptr::null_mut();
    // SAFETY: `table` receives the table that the function allocates.
    match unsafe { GetUnicastIpAddressTable(WINSOCK_AF_UNSPEC, &mut table) } {
        NO_ERROR => {},
        // No interface has an address.
        ERROR_NOT_FOUND => return Ok(Vec::new()),
        error => return Err(error as i32),
    }
    // SAFETY: the table holds `NumEntries` rows, and it is freed only below.
    let rows: &[MIB_UNICASTIPADDRESS_ROW] = unsafe {
        ::core::slice::from_raw_parts(
            (&raw const (*table).Table).cast(),
            (*table).NumEntries as usize,
        )
    };
    let addresses: Vec<IpAddr> = owned_addresses(rows);
    // SAFETY: `table` is the table that `GetUnicastIpAddressTable()` allocated, freed once.
    unsafe { FreeMibTable(table.cast()) };
    Ok(addresses)
}

/// Returns the IPv4 and IPv6 addresses of `rows` that lead to the host: those that the host found
/// no other owner of, and uses (preferred or deprecated ones). A tentative address is not in use
/// yet, and a duplicate one belongs to another host.
fn owned_addresses(rows: &[MIB_UNICASTIPADDRESS_ROW]) -> Vec<IpAddr> {
    rows.iter()
        .filter(|row| [IpDadStatePreferred, IpDadStateDeprecated].contains(&row.DadState))
        .filter_map(|row| ip_address(&row.Address))
        .collect()
}

/// Returns the IPv4 or IPv6 address of `address`, or `None` if it is of another family.
fn ip_address(address: &SOCKADDR_INET) -> Option<IpAddr> {
    // SAFETY: every member of the address starts with its family.
    match unsafe { address.si_family } {
        WINSOCK_AF_INET => {
            // SAFETY: the address is an IPv4 one, in network byte order, so the bytes of `S_addr`
            // in memory are its octets.
            let octets: [u8; 4] = unsafe { address.Ipv4.sin_addr.S_un.S_addr }.to_ne_bytes();
            Some(IpAddr::from(octets))
        },
        // SAFETY: the address is an IPv6 one.
        WINSOCK_AF_INET6 => Some(IpAddr::from(unsafe { address.Ipv6.sin6_addr.u.Byte })),
        _ => None,
    }
}

use ::std::sync::atomic::{
    AtomicBool,
    Ordering,
};
use ::windows_sys::Win32::{
    Foundation::HANDLE,
    NetworkManagement::IpHelper::{
        CancelMibChangeNotify2,
        NotifyUnicastIpAddressChange,
        MIB_NOTIFICATION_TYPE,
    },
};

/// Watch of the IPv4 and IPv6 addresses of the interfaces of the host: a callback that the host
/// runs after one of them is added, removed, or changed.
pub(crate) struct AddressWatch {
    /// Registration of the callback.
    handle: HANDLE,
    /// Whether the callback ran since the last call to [`AddressWatch::take`].
    changed: &'static AtomicBool,
}

// SAFETY: the handle is only used to cancel the registration, which any thread may do.
unsafe impl Send for AddressWatch {}

impl AddressWatch {
    /// Creates a watch, or returns the error of registering its callback.
    pub(crate) fn new() -> Result<Self, i32> {
        // The flag is never freed, since the callback may run while it is cancelled. The network
        // daemon creates one watch.
        let changed: &'static AtomicBool = Box::leak(Box::new(AtomicBool::new(false)));
        let mut handle: HANDLE = ::core::ptr::null_mut();
        // SAFETY: the callback reads the flag, which outlives it, and `handle` receives the
        // registration.
        let error: u32 = unsafe {
            NotifyUnicastIpAddressChange(
                WINSOCK_AF_UNSPEC,
                Some(address_changed),
                (changed as *const AtomicBool).cast(),
                0,
                &mut handle,
            )
        };
        match error {
            NO_ERROR => Ok(Self { handle, changed }),
            error => Err(error as i32),
        }
    }

    /// Returns whether an address changed since the last call, or since the watch was created.
    pub(crate) fn take(&mut self) -> bool {
        self.changed.swap(false, Ordering::AcqRel)
    }
}

impl Drop for AddressWatch {
    fn drop(&mut self) {
        // SAFETY: the handle is the registration of the watch, which is cancelled once.
        unsafe { CancelMibChangeNotify2(self.handle) };
    }
}

/// Records a change of the addresses of the host in the flag that `context` points to.
unsafe extern "system" fn address_changed(
    context: *const ::core::ffi::c_void,
    _row: *const MIB_UNICASTIPADDRESS_ROW,
    _kind: MIB_NOTIFICATION_TYPE,
) {
    // SAFETY: the context is the flag of a watch, which is never freed.
    unsafe { &*context.cast::<AtomicBool>() }.store(true, Ordering::Release);
}

/// Returns whether the host delivers traffic to `addr`, an address of one of its interfaces, to
/// itself, whatever its flow, which it does: Windows has no routing domains (VRFs) or routing rules
/// for protocols and ports, and the network daemon lists the addresses of the compartment of its
/// sockets.
pub(crate) fn delivers_locally(
    _addr: IpAddr,
    _flow: Option<(crate::filter::Transport, u16)>,
) -> Result<bool, i32> {
    Ok(true)
}

//==================================================================================================
// Winsock FFI Bindings
//==================================================================================================

pub(crate) mod winsock {
    //! Minimal Winsock2 FFI bindings for functions missing from the `libc` crate on Windows.

    use libc::{
        c_char,
        c_int,
        c_long,
        c_ulong,
        sockaddr,
        SOCKET,
    };

    // Winsock error codes
    pub const WSAEINTR: i32 = 10004;

    // Message flags
    pub const MSG_PEEK: c_int = 0x2;
    pub const MSG_OOB: c_int = 0x1;
    pub const MSG_WAITALL: c_int = 0x8;

    // ioctlsocket command to enable/disable non-blocking mode (FIONBIO).
    pub const FIONBIO: c_long = 0x8004667Eu32 as c_long;

    /// Level of the options that apply to sockets of every protocol.
    pub const SOL_SOCKET: c_int = 0xffff;

    // Options of the socket level.
    pub const SO_KEEPALIVE: c_int = 0x0008;
    pub const SO_BROADCAST: c_int = 0x0020;
    pub const SO_LINGER: c_int = 0x0080;
    pub const SO_SNDBUF: c_int = 0x1001;
    pub const SO_RCVBUF: c_int = 0x1002;

    /// Option of the TCP level that sends small segments at once.
    pub const TCP_NODELAY: c_int = 0x0001;

    /// Level of the IPv6 options, and its option that restricts a socket to IPv6.
    pub const IPPROTO_IPV6: c_int = 41;
    pub const IPV6_V6ONLY: c_int = 27;

    /// Value of the `SO_LINGER` option.
    #[repr(C)]
    #[allow(clippy::upper_case_acronyms)]
    pub struct LINGER {
        pub l_onoff: u16,
        pub l_linger: u16,
    }

    /// Socket descriptor used by `WSAPoll()`.
    #[repr(C)]
    #[allow(clippy::upper_case_acronyms)]
    pub struct WSAPOLLFD {
        pub fd: SOCKET,
        pub events: libc::c_short,
        pub revents: libc::c_short,
    }

    /// WSADATA structure for WSAStartup.
    #[repr(C)]
    #[allow(clippy::upper_case_acronyms)]
    pub struct WSADATA {
        pub w_version: u16,
        pub w_high_version: u16,
        #[cfg(target_pointer_width = "64")]
        pub sz_description: [u8; 257],
        #[cfg(target_pointer_width = "64")]
        pub sz_system_status: [u8; 129],
        #[cfg(target_pointer_width = "64")]
        pub i_max_sockets: u16,
        #[cfg(target_pointer_width = "64")]
        pub i_max_udp_dg: u16,
        #[cfg(target_pointer_width = "64")]
        pub lp_vendor_info: *mut u8,
        #[cfg(target_pointer_width = "32")]
        pub sz_description: [u8; 257],
        #[cfg(target_pointer_width = "32")]
        pub sz_system_status: [u8; 129],
        #[cfg(target_pointer_width = "32")]
        pub i_max_sockets: u16,
        #[cfg(target_pointer_width = "32")]
        pub i_max_udp_dg: u16,
        #[cfg(target_pointer_width = "32")]
        pub lp_vendor_info: *mut u8,
    }

    #[link(name = "ws2_32")]
    extern "system" {
        pub fn WSAStartup(wVersionRequested: u16, lpWSAData: *mut WSADATA) -> c_int;
        #[allow(dead_code)]
        pub fn WSACleanup() -> c_int;
        pub fn WSAGetLastError() -> c_int;
        pub fn WSASetLastError(iError: c_int);
        pub fn closesocket(s: SOCKET) -> c_int;
        pub fn ioctlsocket(s: SOCKET, cmd: c_long, argp: *mut c_ulong) -> c_int;
        pub fn WSAPoll(fdArray: *mut WSAPOLLFD, fds: c_ulong, timeout: c_int) -> c_int;
        pub fn shutdown(s: SOCKET, how: c_int) -> c_int;
        pub fn send(s: SOCKET, buf: *const c_char, len: c_int, flags: c_int) -> c_int;
        pub fn recv(s: SOCKET, buf: *mut c_char, len: c_int, flags: c_int) -> c_int;
        pub fn sendto(
            s: SOCKET,
            buf: *const c_char,
            len: c_int,
            flags: c_int,
            to: *const sockaddr,
            tolen: c_int,
        ) -> c_int;
        pub fn recvfrom(
            s: SOCKET,
            buf: *mut c_char,
            len: c_int,
            flags: c_int,
            from: *mut sockaddr,
            fromlen: *mut c_int,
        ) -> c_int;
    }
}

//==================================================================================================
// Tests
//==================================================================================================

#[cfg(test)]
mod test;
