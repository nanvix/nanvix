// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::platform::{
    message_flag_mappings,
    shutdown_to_platform,
    In6Addr,
    InAddr,
    SaFamilyT,
    SockaddrIn,
    SockaddrIn6,
    SockaddrStorage,
    SockaddrUn,
    SocklenT,
    AF_INET,
    AF_INET6,
    AF_UNIX,
    AF_UNSPEC,
    IPPROTO_IP,
    IPPROTO_TCP,
    IPPROTO_UDP,
    SOCK_DGRAM,
    SOCK_RAW,
    SOCK_SEQPACKET,
    SOCK_STREAM,
};
use ::core::{
    cmp,
    mem,
    ptr,
};
use ::sys::error::{
    Error,
    ErrorCode,
};
use ::sysapi::{
    netinet_in::{
        in6_addr,
        in_addr,
        sockaddr_in,
        sockaddr_in6,
    },
    sys_socket::{
        sa_family_t,
        socket_address_family,
    },
    sys_un::SUNPATHLEN,
};
use ::syscall::{
    netinet::in_::Protocol,
    sys::socket::{
        AddressFamily,
        Shutdown,
        SocketAddress,
        SocketType,
    },
};

//==================================================================================================
// LibcSocketDomain
//==================================================================================================

pub(crate) struct LibcSocketDomain(SaFamilyT);

impl LibcSocketDomain {
    pub(crate) fn inner(&self) -> SaFamilyT {
        self.0
    }

    pub(crate) fn try_from_nanvix(domain: AddressFamily) -> Result<Self, Error> {
        match domain {
            AddressFamily::Inet => Ok(Self(AF_INET as SaFamilyT)),
            AddressFamily::Inet6 => Ok(Self(AF_INET6 as SaFamilyT)),
            AddressFamily::Unix => Ok(Self(AF_UNIX as SaFamilyT)),
            _ => Err(Error::new(ErrorCode::InvalidArgument, "invalid socket domain")),
        }
    }
}

//==================================================================================================
// LibcSocketType
//==================================================================================================

pub(crate) struct LibcSocketType(libc::c_int);

impl LibcSocketType {
    pub(crate) fn inner(&self) -> libc::c_int {
        self.0
    }

    pub(crate) fn from_nanvix(type_: SocketType) -> Self {
        match type_ {
            SocketType::Datagram => Self(SOCK_DGRAM),
            SocketType::Stream => Self(SOCK_STREAM),
            SocketType::Raw => Self(SOCK_RAW),
            SocketType::SeqPacket => Self(SOCK_SEQPACKET),
        }
    }
}

//==================================================================================================
// LibcSocketProtocol
//==================================================================================================

#[derive(Debug)]
pub(crate) struct LibcSocketProtocol(libc::c_int);

impl LibcSocketProtocol {
    pub(crate) fn inner(&self) -> libc::c_int {
        self.0
    }

    pub(crate) fn from_nanvix(protocol: Protocol) -> Self {
        match protocol {
            Protocol::Ip => Self(IPPROTO_IP),
            Protocol::Tcp => Self(IPPROTO_TCP),
            Protocol::Udp => Self(IPPROTO_UDP),
        }
    }
}

//==================================================================================================
// LibcSocketAddress
//==================================================================================================

///
/// # Description
///
/// Socket address in the format of the host: the storage of the host for an address of any family,
/// and the actual length of the address in it.
///
pub(crate) struct LibcSocketAddress {
    /// Storage of the address.
    storage: SockaddrStorage,
    /// Length of the address, in bytes.
    len: SocklenT,
}

impl LibcSocketAddress {
    /// Returns storage into which the host writes an address, with its capacity as its length.
    pub(crate) fn empty() -> Self {
        Self {
            // SAFETY: the storage is plain data, in which zeros are an unspecified address.
            storage: unsafe { mem::zeroed() },
            len: mem::size_of::<SockaddrStorage>() as SocklenT,
        }
    }

    /// Returns a pointer to the address, to pass to the host.
    pub(crate) fn as_ptr(&self) -> *const libc::sockaddr {
        (&raw const self.storage).cast()
    }

    /// Returns a pointer to the storage, into which the host writes an address.
    pub(crate) fn as_mut_ptr(&mut self) -> *mut libc::sockaddr {
        (&raw mut self.storage).cast()
    }

    /// Returns the length of the address.
    pub(crate) fn length(&self) -> SocklenT {
        self.len
    }

    /// Returns the length of the address, which the host updates when it writes an address.
    pub(crate) fn length_mut(&mut self) -> &mut SocklenT {
        &mut self.len
    }

    /// Stores `address`, whose length is `len`.
    fn store<T: Copy>(address: T, len: usize) -> Self {
        const {
            assert!(mem::size_of::<T>() <= mem::size_of::<SockaddrStorage>());
            assert!(mem::align_of::<T>() <= mem::align_of::<SockaddrStorage>());
        }
        let mut this: Self = Self::empty();
        // SAFETY: the storage is large enough and aligned for the address, as asserted above.
        unsafe { ptr::write((&raw mut this.storage).cast::<T>(), address) };
        this.len = len as SocklenT;
        this
    }

    /// Loads the address of type `T` from the storage.
    fn load<T: Copy>(&self) -> T {
        const {
            assert!(mem::size_of::<T>() <= mem::size_of::<SockaddrStorage>());
            assert!(mem::align_of::<T>() <= mem::align_of::<SockaddrStorage>());
        }
        // SAFETY: the storage is large enough and aligned for the address, as asserted above, and
        // it is initialized. The address is plain data, so any bytes are valid for it.
        unsafe { ptr::read((&raw const self.storage).cast::<T>()) }
    }
}

impl TryFrom<&SocketAddress> for LibcSocketAddress {
    type Error = Error;

    fn try_from(address: &SocketAddress) -> Result<Self, Self::Error> {
        match AddressFamily::try_from(i32::from(address.family()))? {
            AddressFamily::Inet => {
                let addr: sockaddr_in = sockaddr_in::try_from(address)?;
                let host: SockaddrIn = SockaddrIn {
                    sin_family: AF_INET as SaFamilyT,
                    sin_port: addr.sin_port,
                    sin_addr: InAddr {
                        s_addr: addr.sin_addr.s_addr,
                    },
                    sin_zero: [0; 8],
                };
                Ok(Self::store(host, mem::size_of::<SockaddrIn>()))
            },
            AddressFamily::Inet6 => {
                let addr: sockaddr_in6 = sockaddr_in6::try_from(address)?;
                let host: SockaddrIn6 = SockaddrIn6 {
                    sin6_family: AF_INET6 as SaFamilyT,
                    sin6_port: addr.sin6_port,
                    sin6_flowinfo: addr.sin6_flowinfo,
                    sin6_addr: In6Addr {
                        s6_addr: addr.sin6_addr.s6_addr,
                    },
                    sin6_scope_id: addr.sin6_scope_id,
                };
                Ok(Self::store(host, mem::size_of::<SockaddrIn6>()))
            },
            AddressFamily::Unix => {
                let path: &[u8] = address.data();
                // SAFETY: the address is plain data, in which zeros are an empty path.
                let mut host: SockaddrUn = unsafe { mem::zeroed() };
                host.sun_family = AF_UNIX as SaFamilyT;
                for (c, byte) in host.sun_path.iter_mut().zip(path) {
                    *c = *byte as libc::c_char;
                }
                Ok(Self::store(host, mem::offset_of!(SockaddrUn, sun_path) + path.len()))
            },
            AddressFamily::Unspec => {
                Err(Error::new(ErrorCode::AddressFamilyNotSupported, "unspecified socket address"))
            },
        }
    }
}

impl TryFrom<&LibcSocketAddress> for SocketAddress {
    type Error = Error;

    fn try_from(address: &LibcSocketAddress) -> Result<Self, Self::Error> {
        // A length past the storage means that the host truncated the address.
        let length: usize =
            cmp::min(usize::try_from(address.len).unwrap_or(0), mem::size_of::<SockaddrStorage>());
        // The host reports no address when it does not tell where data came from.
        let family: i32 = i32::from(address.storage.ss_family);
        if length < mem::size_of::<SaFamilyT>() || family == AF_UNSPEC {
            return Ok(SocketAddress::UNSPECIFIED);
        }
        match family {
            AF_INET if length >= mem::size_of::<SockaddrIn>() => {
                let host: SockaddrIn = address.load();
                Ok(SocketAddress::from(&sockaddr_in {
                    sin_len: mem::size_of::<sockaddr_in>() as u8,
                    sin_family: socket_address_family::AF_INET as sa_family_t,
                    sin_port: host.sin_port,
                    sin_addr: in_addr {
                        s_addr: host.sin_addr.s_addr,
                    },
                    sin_zero: [0; 8],
                }))
            },
            AF_INET6 if length >= mem::size_of::<SockaddrIn6>() => {
                let host: SockaddrIn6 = address.load();
                Ok(SocketAddress::from(&sockaddr_in6 {
                    sin6_len: mem::size_of::<sockaddr_in6>() as u8,
                    sin6_family: socket_address_family::AF_INET6 as sa_family_t,
                    sin6_port: host.sin6_port,
                    sin6_flowinfo: host.sin6_flowinfo,
                    sin6_addr: in6_addr {
                        s6_addr: host.sin6_addr.s6_addr,
                    },
                    sin6_scope_id: host.sin6_scope_id,
                }))
            },
            AF_UNIX => {
                let host: SockaddrUn = address.load();
                // A path longer than a Nanvix Unix address holds is truncated, as a call truncates
                // an address longer than the buffer of the caller.
                let length: usize = cmp::min(
                    length.saturating_sub(mem::offset_of!(SockaddrUn, sun_path)),
                    SUNPATHLEN,
                );
                let mut path: [u8; SUNPATHLEN] = [0; SUNPATHLEN];
                for (byte, c) in path.iter_mut().zip(host.sun_path) {
                    *byte = c as u8;
                }
                SocketAddress::new(socket_address_family::AF_UNIX as sa_family_t, &path[..length])
                    .map_err(Error::from)
            },
            AF_INET | AF_INET6 => {
                Err(Error::new(ErrorCode::InvalidArgument, "host socket address is too short"))
            },
            _ => Err(Error::new(
                ErrorCode::AddressFamilyNotSupported,
                "host socket address family not supported",
            )),
        }
    }
}

//==================================================================================================
// LibcShutdownReason
//==================================================================================================

pub(crate) struct LibcShutdownReason(libc::c_int);

impl LibcShutdownReason {
    pub(crate) fn inner(&self) -> libc::c_int {
        self.0
    }
}

impl From<Shutdown> for LibcShutdownReason {
    fn from(how: Shutdown) -> Self {
        Self(shutdown_to_platform(how))
    }
}

//==================================================================================================
// LibcMessageFlags
//==================================================================================================

pub(crate) struct LibcMessageFlags(libc::c_int);

impl LibcMessageFlags {
    pub(crate) fn inner(&self) -> libc::c_int {
        self.0
    }

    pub(crate) fn try_from_nanvix(flags: i32) -> Result<Self, Error> {
        let mut flags = flags;
        let mut libc_flags = 0;

        let (flag_mappings, strip_flags) = message_flag_mappings();

        for &(posix_flag, libc_flag) in flag_mappings {
            if flags & posix_flag != 0 {
                libc_flags |= libc_flag;
                flags &= !posix_flag;
            }
        }

        // Strip platform-unsupported flags silently.
        for &strip_flag in strip_flags {
            flags &= !strip_flag;
        }

        if flags != 0 {
            return Err(Error::new(ErrorCode::InvalidArgument, "invalid message flags"));
        }

        Ok(Self(libc_flags))
    }
}

//==================================================================================================
// Tests
//==================================================================================================

#[cfg(test)]
mod test;
