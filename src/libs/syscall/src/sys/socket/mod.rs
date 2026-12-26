// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Configuration
//==================================================================================================

#![allow(non_camel_case_types)]

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    netinet::in_::{
        Ipv4Addr,
        Ipv6Addr,
        SocketAddrV4,
        SocketAddrV6,
    },
    sys::{
        socket::socket_address_family::{
            AF_INET,
            AF_INET6,
            AF_UNIX,
        },
        un::SocketAddrUnix,
    },
};
use ::alloc::string::{
    String,
    ToString,
};
use ::core::{
    cmp::min,
    mem,
    ptr,
};
use ::sys::error::{
    Error,
    ErrorCode,
};
use ::sysapi::{
    fcntl::{
        file_descriptor_flags::{
            FD_CLOEXEC,
            FD_CLOFORK,
        },
        file_status_flags::O_NONBLOCK,
    },
    ffi::{
        c_int,
        c_uchar,
    },
    netinet_in::{
        in6_addr,
        in_addr,
        sockaddr_in,
        sockaddr_in6,
        socket_flags::{
            SOCK_CLOEXEC,
            SOCK_CLOFORK,
            SOCK_NONBLOCK,
        },
    },
    sys_socket::{
        sockaddr,
        socket_address_family,
        socket_shutdown_how::{
            SHUT_RD,
            SHUT_RDWR,
            SHUT_WR,
        },
    },
    sys_un::{
        sockaddr_un,
        SUNPATHLEN,
    },
};
pub use ::sysapi::{
    netinet_in::message_flags::{
        MSG_OOB,
        MSG_PEEK,
    },
    sys_socket::{
        linger,
        sa_family_t,
        sockaddr_storage,
        socket_types::{
            SOCK_DGRAM,
            SOCK_RAW,
            SOCK_SEQPACKET,
            SOCK_STREAM,
        },
        socklen_t,
        sockopt_option_names::{
            SO_BROADCAST,
            SO_ERROR,
            SO_KEEPALIVE,
            SO_LINGER,
            SO_RCVBUF,
            SO_RCVTIMEO,
            SO_REUSEADDR,
            SO_SNDBUF,
            SO_SNDTIMEO,
            SO_TYPE,
        },
        SOL_SOCKET,
    },
};

pub use self::{
    address::{
        SocketAddress,
        SocketAddressError,
    },
    option::{
        SocketOption,
        SocketOptionValue,
    },
};

cfg_if::cfg_if! {
    if #[cfg(feature = "syscall")] {
        pub use self::bindings::socketpair::socketpair;
    }
}

//==================================================================================================
// Modules
//==================================================================================================

mod address;
pub mod family;
pub mod message;
mod option;

cfg_if::cfg_if! {
    if #[cfg(feature = "syscall")] {
        pub mod syscall;
        pub mod bindings;
    }
}

//==================================================================================================
// Constants
//==================================================================================================

/// Mask of the bits that encode the socket type in the `type` argument of `socket()` and
/// `socketpair()`. The bits outside of it are reserved for socket creation flags.
const SOCK_TYPE_MASK: c_int = 0xf;

//==================================================================================================

/// Describes protocol family of a socket.
#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddressFamily {
    /// Internet domain sockets for use with IPv4 addresses.
    Inet = socket_address_family::AF_INET,
    /// Internet domain sockets for use with IPv6 addresses.
    Inet6 = socket_address_family::AF_INET6,
    /// Unix domain sockets.
    Unix = socket_address_family::AF_UNIX,
    /// Unspecified.
    Unspec = socket_address_family::AF_UNSPEC,
}

impl From<AddressFamily> for i32 {
    fn from(family: AddressFamily) -> i32 {
        family as i32
    }
}

impl TryFrom<i32> for AddressFamily {
    type Error = Error;

    fn try_from(family: i32) -> Result<Self, Self::Error> {
        match family {
            socket_address_family::AF_INET => Ok(AddressFamily::Inet),
            socket_address_family::AF_INET6 => Ok(AddressFamily::Inet6),
            socket_address_family::AF_UNIX => Ok(AddressFamily::Unix),
            socket_address_family::AF_UNSPEC => Ok(AddressFamily::Unspec),
            _unsupported_family => Err(Error::new(
                ErrorCode::AddressFamilyNotSupported,
                "socket address family not supported",
            )),
        }
    }
}

/// Describes communication semantics of a socket.
#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SocketType {
    /// Provides sequenced, reliable, bidirectional, connection-mode byte streams.
    Stream = self::SOCK_STREAM,
    /// Provides raw network protocol access.
    Raw = self::SOCK_RAW,
    /// Provides datagrams, which are connectionless-mode, unreliable messages of fixed maximum length.
    Datagram = self::SOCK_DGRAM,
    /// Provides sequenced, reliable, bidirectional, connection-mode transmission paths for records.
    SeqPacket = self::SOCK_SEQPACKET,
}

impl TryFrom<i32> for SocketType {
    type Error = Error;

    fn try_from(socket_type: i32) -> Result<Self, Self::Error> {
        match socket_type {
            x if x == self::SOCK_STREAM => Ok(SocketType::Stream),
            x if x == self::SOCK_RAW => Ok(SocketType::Raw),
            x if x == self::SOCK_DGRAM => Ok(SocketType::Datagram),
            x if x == self::SOCK_SEQPACKET => Ok(SocketType::SeqPacket),
            _unsupported_socket_type => {
                Err(Error::new(ErrorCode::BadProtocolType, "socket type not supported"))
            },
        }
    }
}

impl SocketType {
    ///
    /// # Description
    ///
    /// Converts the `type` argument of `socket()` and `socketpair()`, which combines a socket type
    /// with socket creation flags (`SOCK_CLOEXEC`, `SOCK_CLOFORK`, and `SOCK_NONBLOCK`).
    ///
    /// # Parameters
    ///
    /// - `typ`: Socket type, possibly combined with socket creation flags.
    ///
    /// # Returns
    ///
    /// On success, this function returns the socket type and the socket creation flags. On
    /// failure, it returns an error instead.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::InvalidArgument`]: `typ` has a bit set that neither encodes the socket type
    ///   nor is a supported socket creation flag.
    /// - [`ErrorCode::BadProtocolType`]: the socket type is not supported.
    ///
    pub fn try_from_with_flags(typ: c_int) -> Result<(Self, SocketFlags), Error> {
        let flags: SocketFlags = SocketFlags::try_from(typ & !SOCK_TYPE_MASK)?;
        let typ: SocketType = SocketType::try_from(typ & SOCK_TYPE_MASK)?;
        Ok((typ, flags))
    }
}

/// Describes the flags that can be combined with the type of a socket when it is created, or passed
/// to `accept4()` for the socket of an accepted connection.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SocketFlags(c_int);

impl SocketFlags {
    /// Socket creation flags that are supported.
    const SUPPORTED: c_int = SOCK_CLOEXEC | SOCK_CLOFORK | SOCK_NONBLOCK;

    ///
    /// # Description
    ///
    /// Returns the per-descriptor flags that a socket created with these flags has.
    ///
    /// # Returns
    ///
    /// This function returns `FD_CLOEXEC` if `SOCK_CLOEXEC` is set, combined with `FD_CLOFORK` if
    /// `SOCK_CLOFORK` is set.
    ///
    pub fn descriptor_flags(&self) -> c_int {
        let mut flags: c_int = 0;
        if self.0 & SOCK_CLOEXEC != 0 {
            flags |= FD_CLOEXEC;
        }
        if self.0 & SOCK_CLOFORK != 0 {
            flags |= FD_CLOFORK;
        }
        flags
    }

    ///
    /// # Description
    ///
    /// Returns the open file status flags that a socket created with these flags has.
    ///
    /// # Returns
    ///
    /// This function returns `O_NONBLOCK` if `SOCK_NONBLOCK` is set, and no flags otherwise.
    ///
    pub fn status_flags(&self) -> c_int {
        if self.0 & SOCK_NONBLOCK != 0 {
            O_NONBLOCK
        } else {
            0
        }
    }
}

impl TryFrom<c_int> for SocketFlags {
    type Error = Error;

    fn try_from(flags: c_int) -> Result<Self, Self::Error> {
        if flags & !Self::SUPPORTED != 0 {
            return Err(Error::new(ErrorCode::InvalidArgument, "socket flags not supported"));
        }
        Ok(Self(flags))
    }
}

/// Describes how a socket should be shutdown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shutdown {
    /// Disallows further receive operations.
    Read,
    /// Disallows further send operations.
    Write,
    /// Disallows further send and receive operations.
    ReadWrite,
}

impl TryFrom<i32> for Shutdown {
    type Error = Error;

    fn try_from(how: i32) -> Result<Self, Self::Error> {
        match how {
            SHUT_RD => Ok(Shutdown::Read),
            SHUT_WR => Ok(Shutdown::Write),
            SHUT_RDWR => Ok(Shutdown::ReadWrite),
            _unsupported_how => {
                let reason: &str = "unsupported shutdown operation";
                Err(Error::new(ErrorCode::OperationNotSupportedOnSocket, reason))
            },
        }
    }
}

impl TryFrom<&SocketAddrV4> for sockaddr_in {
    type Error = Error;

    fn try_from(addr: &SocketAddrV4) -> Result<Self, Self::Error> {
        Ok(Self {
            sin_len: mem::size_of::<sockaddr_in>() as u8,
            sin_family: socket_address_family::AF_INET.try_into().map_err(|_| {
                Error::new(ErrorCode::ValueOutOfRange, "failed to convert socket address family")
            })?,
            sin_port: addr.port().to_be(),
            sin_addr: in_addr {
                s_addr: u32::from_be_bytes(addr.addr().octets()).to_be(),
            },
            sin_zero: [0; 8],
        })
    }
}

impl From<&sockaddr_in> for SocketAddrV4 {
    fn from(addr: &sockaddr_in) -> Self {
        SocketAddrV4::new(
            Ipv4Addr::new(u32::from_be(addr.sin_addr.s_addr).to_be_bytes()),
            u16::from_be(addr.sin_port),
        )
    }
}

impl From<&SocketAddrV6> for sockaddr_in6 {
    fn from(addr: &SocketAddrV6) -> Self {
        Self {
            sin6_len: mem::size_of::<sockaddr_in6>() as u8,
            sin6_family: AF_INET6 as sa_family_t,
            sin6_port: addr.port().to_be(),
            sin6_flowinfo: addr.flowinfo().to_be(),
            sin6_addr: in6_addr {
                s6_addr: addr.addr().octets(),
            },
            // The scope identifier is in host byte order.
            sin6_scope_id: addr.scope_id(),
        }
    }
}

impl From<&sockaddr_in6> for SocketAddrV6 {
    fn from(addr: &sockaddr_in6) -> Self {
        SocketAddrV6::new(
            Ipv6Addr::new(addr.sin6_addr.s6_addr),
            u16::from_be(addr.sin6_port),
            u32::from_be(addr.sin6_flowinfo),
            addr.sin6_scope_id,
        )
    }
}

impl From<SocketAddrV4> for sockaddr {
    fn from(sockaddr: SocketAddrV4) -> Self {
        Self::from(&sockaddr)
    }
}

impl From<&SocketAddrV4> for sockaddr {
    fn from(sockaddr: &SocketAddrV4) -> Self {
        let mut sa_data: [u8; 14] = [0u8; 14];
        sa_data[0..2].copy_from_slice(&sockaddr.port().to_be_bytes());
        sa_data[2..6].copy_from_slice(&sockaddr.addr().octets());
        sockaddr {
            sa_len: mem::size_of::<sockaddr_in>() as u8,
            sa_family: AF_INET as u8,
            sa_data,
        }
    }
}

impl From<&sockaddr> for SocketAddrV4 {
    fn from(addr: &sockaddr) -> Self {
        SocketAddrV4::new(
            Ipv4Addr::new(addr.sa_data[2..6].try_into().unwrap()),
            u16::from_be_bytes([addr.sa_data[0], addr.sa_data[1]]),
        )
    }
}

impl TryFrom<&SocketAddrUnix> for sockaddr_un {
    type Error = Error;

    fn try_from(addr: &SocketAddrUnix) -> Result<Self, Self::Error> {
        let mut sun_path: [u8; SUNPATHLEN] = [0u8; SUNPATHLEN];
        let path: &str = addr.path();
        let path: &[u8] = path.as_bytes();
        if path.len() > sun_path.len() {
            return Err(Error::new(ErrorCode::NameTooLong, "path is too long"));
        }
        sun_path[0..path.len()].copy_from_slice(path);
        Ok(Self {
            sun_len: mem::size_of::<sockaddr_un>() as u8,
            sun_family: socket_address_family::AF_UNIX.try_into().map_err(|_| {
                Error::new(ErrorCode::ValueOutOfRange, "failed to convert socket address family")
            })?,
            sun_path: sun_path.map(|b| b as i8),
        })
    }
}

impl From<SocketAddrUnix> for sockaddr {
    fn from(sockaddr: SocketAddrUnix) -> Self {
        Self::from(&sockaddr)
    }
}

impl From<&SocketAddrUnix> for sockaddr {
    fn from(sockaddr: &SocketAddrUnix) -> Self {
        let mut sa_data: [u8; 14] = [0u8; 14];
        let path: &str = sockaddr.path();
        let path: &[u8] = path.as_bytes();
        sa_data[0..min(path.len(), 14)].copy_from_slice(path);
        sockaddr {
            sa_len: mem::size_of::<sockaddr>() as c_uchar,
            sa_family: AF_UNIX as u8,
            sa_data,
        }
    }
}

impl TryFrom<&sockaddr_un> for SocketAddrUnix {
    type Error = Error;

    fn try_from(addr: &sockaddr_un) -> Result<Self, Self::Error> {
        let path: String = String::from_utf8(addr.sun_path.iter().map(|&b| b as u8).collect())
            .map_err(|_| {
                Error::new(ErrorCode::InvalidArgument, "failed to convert socket address path")
            })?
            .trim_end_matches('\0')
            .to_string();
        Ok(SocketAddrUnix::new(&path))
    }
}

impl TryFrom<&sockaddr> for SocketAddrUnix {
    type Error = Error;

    fn try_from(addr: &sockaddr) -> Result<Self, Self::Error> {
        let path: String = String::from_utf8(addr.sa_data.to_vec())
            .map_err(|_| {
                Error::new(ErrorCode::InvalidArgument, "failed to convert socket address path")
            })?
            .trim_end_matches('\0')
            .to_string();
        Ok(SocketAddrUnix::new(&path))
    }
}

/// Represents a socket address.
#[repr(C)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SocketAddr {
    /// IPv4 socket address.
    V4(SocketAddrV4),
    /// IPv6 socket address.
    V6(SocketAddrV6),
    /// Unix socket address.
    Unix(SocketAddrUnix),
}

impl TryFrom<&sockaddr_in> for SocketAddr {
    type Error = Error;

    fn try_from(addr: &sockaddr_in) -> Result<Self, Self::Error> {
        Ok(SocketAddr::V4(SocketAddrV4::from(addr)))
    }
}

impl TryFrom<&sockaddr> for SocketAddr {
    type Error = Error;

    fn try_from(addr: &sockaddr) -> Result<Self, Self::Error> {
        match addr.sa_family as i32 {
            socket_address_family::AF_INET => Ok(SocketAddr::V4(SocketAddrV4::from(addr))),
            socket_address_family::AF_UNIX => Ok(SocketAddr::Unix(SocketAddrUnix::try_from(addr)?)),
            _unsupported => {
                let reason: &str = "unsupported socket address family";
                Err(Error::new(ErrorCode::AddressFamilyNotSupported, reason))
            },
        }
    }
}

impl SocketAddr {
    ///
    /// # Description
    ///
    /// Reads the socket address that a C caller passes in the first `len` bytes at `addr`, without
    /// forming a reference to it.
    ///
    /// C callers commonly leave the bytes of an address that its family does not use uninitialized,
    /// such as the length and the padding of a `sockaddr_in` (`sin_len` and `sin_zero`), or the
    /// bytes that follow the path of a `sockaddr_un`, and reading them is undefined behavior in
    /// Rust. So, within the first `len` bytes, this function reads only the family of the address
    /// and the members that this family requires: the port and the address of an IPv4 address, the
    /// port, the flow information, the address, and the scope identifier of an IPv6 address, and
    /// the path of a Unix address, up to its terminating null byte.
    ///
    /// As on Linux, an IPv6 address may also have the size that RFC 2133 defined, which ends before
    /// the scope identifier: it then has no scope (0).
    ///
    /// # Parameters
    ///
    /// - `addr`: Socket address of the caller.
    /// - `len`: Length of the socket address, in bytes.
    ///
    /// # Returns
    ///
    /// On success, this function returns the socket address. On failure, it returns an error
    /// instead.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::InvalidArgument`]: `len` does not cover the family of the address and the
    ///   members that this family requires, or the path of a Unix address is not valid UTF-8.
    /// - [`ErrorCode::AddressFamilyNotSupported`]: the family of the address is not supported.
    ///
    /// # Safety
    ///
    /// The first `len` bytes at `addr`, up to the size of the structure of the family of the address
    /// (a `sockaddr_in`, a `sockaddr_in6`, or a `sockaddr_un`), must be valid for reads, and the
    /// members of the address that this function reads must be initialized.
    ///
    pub unsafe fn try_from_raw(addr: *const sockaddr, len: socklen_t) -> Result<Self, Error> {
        // No supported address is larger than a `sockaddr_in6`, so no byte past it is read.
        let len: usize = min(len as usize, mem::size_of::<sockaddr_in6>());
        let bytes: *const u8 = addr.cast::<u8>();

        // The address must cover its family.
        if len < mem::offset_of!(sockaddr, sa_family) + mem::size_of::<sa_family_t>() {
            return Err(Error::new(ErrorCode::InvalidArgument, "invalid socket address length"));
        }
        // SAFETY: the family is within the first `len` bytes at `addr`, which the caller ensures
        // are valid for reads, and it is a member that the caller must initialize.
        let family: sa_family_t = unsafe { (*addr).sa_family };

        match c_int::from(family) {
            socket_address_family::AF_INET => {
                // Read the port and the address, but not the padding that follows them.
                let port_offset: usize = mem::offset_of!(sockaddr_in, sin_port);
                let address_offset: usize = mem::offset_of!(sockaddr_in, sin_addr);
                if len < address_offset + mem::size_of::<in_addr>() {
                    let reason: &str = "invalid socket address length";
                    return Err(Error::new(ErrorCode::InvalidArgument, reason));
                }
                // SAFETY: the port and the address are within the first `len` bytes at `addr`, and
                // they are members that the caller must initialize. Byte arrays need no alignment.
                let (port, octets): ([u8; 2], [u8; 4]) = unsafe {
                    (
                        bytes.add(port_offset).cast::<[u8; 2]>().read(),
                        bytes.add(address_offset).cast::<[u8; 4]>().read(),
                    )
                };
                let port: u16 = u16::from_be_bytes(port);
                Ok(SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(octets), port)))
            },
            socket_address_family::AF_INET6 => {
                // Read the port, the flow information, and the address, and the scope identifier if
                // the address covers it.
                let scope_offset: usize = mem::offset_of!(sockaddr_in6, sin6_scope_id);
                if len < scope_offset {
                    let reason: &str = "invalid socket address length";
                    return Err(Error::new(ErrorCode::InvalidArgument, reason));
                }
                // SAFETY: the port, the flow information, and the address are within the first
                // `len` bytes at `addr`, and they are members that the caller must initialize. Byte
                // arrays need no alignment.
                let (port, flowinfo, octets): ([u8; 2], [u8; 4], [u8; 16]) = unsafe {
                    (
                        bytes
                            .add(mem::offset_of!(sockaddr_in6, sin6_port))
                            .cast::<[u8; 2]>()
                            .read(),
                        bytes
                            .add(mem::offset_of!(sockaddr_in6, sin6_flowinfo))
                            .cast::<[u8; 4]>()
                            .read(),
                        bytes
                            .add(mem::offset_of!(sockaddr_in6, sin6_addr))
                            .cast::<[u8; 16]>()
                            .read(),
                    )
                };
                let scope_id: u32 = if len >= mem::size_of::<sockaddr_in6>() {
                    // SAFETY: the scope identifier is within the first `len` bytes at `addr`, and
                    // it is a member that the caller must initialize.
                    u32::from_ne_bytes(unsafe { bytes.add(scope_offset).cast::<[u8; 4]>().read() })
                } else {
                    0
                };
                Ok(SocketAddr::V6(SocketAddrV6::new(
                    Ipv6Addr::new(octets),
                    u16::from_be_bytes(port),
                    u32::from_be_bytes(flowinfo),
                    scope_id,
                )))
            },
            socket_address_family::AF_UNIX => {
                // Read the path up to its terminating null byte, or up to the end of the address,
                // but not the bytes that follow it.
                let path_offset: usize = mem::offset_of!(sockaddr_un, sun_path);
                let mut path: [u8; SUNPATHLEN] = [0; SUNPATHLEN];
                let mut path_len: usize = 0;
                for (c, offset) in path.iter_mut().zip(path_offset..len) {
                    // SAFETY: the byte is within the first `len` bytes at `addr`, and it belongs to
                    // the path, which the caller must initialize.
                    let byte: u8 = unsafe { bytes.add(offset).read() };
                    if byte == 0 {
                        break;
                    }
                    *c = byte;
                    path_len += 1;
                }
                let path: &str = ::core::str::from_utf8(&path[..path_len]).map_err(|_| {
                    Error::new(ErrorCode::InvalidArgument, "failed to convert socket address path")
                })?;
                Ok(SocketAddr::Unix(SocketAddrUnix::new(path)))
            },
            _unsupported => {
                let reason: &str = "unsupported socket address family";
                Err(Error::new(ErrorCode::AddressFamilyNotSupported, reason))
            },
        }
    }

    ///
    /// # Description
    ///
    /// Stores the socket address in the buffer of `*len` bytes at `addr` that a C caller passes,
    /// as the calls that return an address do: the address is truncated to the size of the buffer
    /// if it does not fit, and `*len` receives the length of the address, which then exceeds the
    /// size of the buffer.
    ///
    /// The address takes the layout of the structure of its family, with its length in its first
    /// byte: a `sockaddr_in`, a `sockaddr_in6`, or a whole `sockaddr_un`.
    ///
    /// # Parameters
    ///
    /// - `addr`: Buffer of the caller.
    /// - `len`: Size of the buffer, in bytes, which receives the length of the address.
    ///
    /// # Returns
    ///
    /// On success, this function returns empty. On failure, it returns an error instead, and
    /// changes neither the buffer nor its size.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::NameTooLong`]: the path of a Unix address does not fit in a `sockaddr_un`.
    ///
    /// # Safety
    ///
    /// `len` must be valid for reads and writes, and the first `*len` bytes at `addr`, up to the
    /// length of the address, must be valid for writes.
    ///
    pub unsafe fn store_raw(&self, addr: *mut sockaddr, len: *mut socklen_t) -> Result<(), Error> {
        let address: SocketAddress = SocketAddress::try_from(self)?;
        let bytes: [u8; SocketAddress::SIZE] = address.to_bytes();
        // SAFETY: the caller ensures that `len` is valid for reads.
        let size: usize = unsafe { len.read() } as usize;
        // SAFETY: the caller ensures that the first `size` bytes at `addr` are valid for writes, and
        // at most these bytes are written. Bytes need no alignment.
        unsafe {
            ptr::copy_nonoverlapping(bytes.as_ptr(), addr.cast::<u8>(), min(size, address.length()))
        };
        // SAFETY: the caller ensures that `len` is valid for writes. The length of an address fits in
        // its first byte.
        unsafe { len.write(address.length() as socklen_t) };
        Ok(())
    }
}

impl TryFrom<&SocketAddr> for sockaddr {
    type Error = Error;

    /// Converts a socket address to a generic socket address, which holds an IPv4 or a Unix
    /// address, but not an IPv6 one, which is larger.
    fn try_from(addr: &SocketAddr) -> Result<Self, Self::Error> {
        match addr {
            SocketAddr::V4(addr) => Ok(sockaddr::from(addr)),
            SocketAddr::Unix(addr) => Ok(sockaddr::from(addr)),
            SocketAddr::V6(_) => Err(Error::new(
                ErrorCode::AddressFamilyNotSupported,
                "an IPv6 socket address does not fit in a sockaddr",
            )),
        }
    }
}

#[cfg(test)]
mod test;
