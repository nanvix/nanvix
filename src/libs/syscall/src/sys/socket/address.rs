// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    netinet::in_::{
        SocketAddrV4,
        SocketAddrV6,
    },
    sys::{
        socket::SocketAddr,
        un::SocketAddrUnix,
    },
};
use ::core::{
    fmt,
    mem,
};
use ::sys::error::{
    Error,
    ErrorCode,
};
use ::sysapi::{
    ffi::{
        c_char,
        c_int,
    },
    netinet_in::{
        in6_addr,
        in_addr,
        sockaddr_in,
        sockaddr_in6,
    },
    sys_socket::{
        sa_family_t,
        socket_address_family::{
            AF_INET,
            AF_INET6,
            AF_UNIX,
            AF_UNSPEC,
        },
    },
    sys_un::{
        sockaddr_un,
        SUNPATHLEN,
    },
};

//==================================================================================================
// Constants
//==================================================================================================

/// Size, in bytes, of the header that starts every socket address: its length and its family.
const HEADER_SIZE: usize = mem::size_of::<u8>() + mem::size_of::<sa_family_t>();

//==================================================================================================
// SocketAddressError
//==================================================================================================

///
/// # Description
///
/// Reason why a socket address is not valid.
///
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SocketAddressError {
    /// The family of the address is not supported, or not the expected one.
    UnsupportedFamily(sa_family_t),
    /// The length of the address is not valid for its family.
    InvalidLength {
        /// Family of the address.
        family: sa_family_t,
        /// Length of the address, in bytes.
        length: usize,
    },
}

impl From<SocketAddressError> for Error {
    fn from(error: SocketAddressError) -> Self {
        match error {
            SocketAddressError::UnsupportedFamily(_) => Error::new(
                ErrorCode::AddressFamilyNotSupported,
                "socket address family not supported",
            ),
            SocketAddressError::InvalidLength { .. } => {
                Error::new(ErrorCode::InvalidArgument, "invalid socket address length")
            },
        }
    }
}

//==================================================================================================
// SocketAddress
//==================================================================================================

///
/// # Description
///
/// A socket address in the length-aware and platform-neutral format that system call messages
/// carry.
///
/// The format is the image of a Nanvix socket address (`sockaddr_in`, `sockaddr_in6`, or
/// `sockaddr_un`), as laid out on the little-endian targets of Nanvix: a byte with the length of
/// the address and a byte with its family, then its remaining bytes, then zeros up to the size of
/// the largest address of a supported family. Fields in network byte order keep it.
///
/// Unlike [`SocketAddr`], a socket address does not interpret the address, so it carries any
/// supported family to the host. It always holds a family and a length that are valid together (see
/// [`SocketAddress::try_from_bytes()`]), and zeros past its length.
///
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(C)]
pub struct SocketAddress {
    /// Length of the address, in bytes, including its length and its family.
    len: u8,
    /// Family of the address (an `AF_*` value).
    family: sa_family_t,
    /// Bytes of the address that follow its length and its family, then zeros.
    data: [u8; Self::DATA_SIZE],
}
::static_assert::assert_eq_size!(SocketAddress, SocketAddress::SIZE);
::static_assert::assert_eq_align!(SocketAddress, mem::align_of::<u8>());
::static_assert::assert_eq!(mem::offset_of!(SocketAddress, len) == 0);
::static_assert::assert_eq!(mem::offset_of!(SocketAddress, family) == mem::size_of::<u8>());
::static_assert::assert_eq!(mem::offset_of!(SocketAddress, data) == HEADER_SIZE);
// The length byte holds the length of every address.
::static_assert::assert_eq!(SocketAddress::SIZE <= u8::MAX as usize);
// Every supported address fits, and it starts with its length and its family.
::static_assert::assert_eq!(mem::size_of::<sockaddr_in>() <= SocketAddress::SIZE);
::static_assert::assert_eq!(mem::size_of::<sockaddr_un>() <= SocketAddress::SIZE);
::static_assert::assert_eq!(
    mem::offset_of!(sockaddr_in, sin_len) == 0
        && mem::offset_of!(sockaddr_in, sin_family) == mem::size_of::<u8>()
);
::static_assert::assert_eq!(
    mem::offset_of!(sockaddr_in6, sin6_len) == 0
        && mem::offset_of!(sockaddr_in6, sin6_family) == mem::size_of::<u8>()
);
::static_assert::assert_eq!(
    mem::offset_of!(sockaddr_un, sun_len) == 0
        && mem::offset_of!(sockaddr_un, sun_family) == mem::size_of::<u8>()
);

impl SocketAddress {
    /// Size, in bytes, of a socket address in a system call message: the size of the largest
    /// address of a supported family, `sockaddr_in6`.
    pub const SIZE: usize = mem::size_of::<sockaddr_in6>();

    /// Number of bytes of an address that follow its length and its family.
    const DATA_SIZE: usize = Self::SIZE - HEADER_SIZE;

    /// Address that names no socket, which a receive reports when the host does not tell where the
    /// data came from.
    pub const UNSPECIFIED: Self = Self {
        len: 0,
        family: AF_UNSPEC as sa_family_t,
        data: [0; Self::DATA_SIZE],
    };

    ///
    /// # Description
    ///
    /// Creates a socket address of a family from the bytes that follow its length and its family.
    ///
    /// The only address of the `AF_UNSPEC` family is [`SocketAddress::UNSPECIFIED`], which is empty,
    /// without even a length and a family, so `data` must be empty for that family.
    ///
    /// # Parameters
    ///
    /// - `family`: Family of the address (an `AF_*` value).
    /// - `data`: Bytes of the address that follow its length and its family.
    ///
    /// # Returns
    ///
    /// On success, this function returns the socket address. On failure, it returns an error
    /// instead.
    ///
    /// # Errors
    ///
    /// - [`SocketAddressError::UnsupportedFamily`]: `family` is not a supported family.
    /// - [`SocketAddressError::InvalidLength`]: `data` is too short or too long for `family`.
    ///
    pub fn new(family: sa_family_t, data: &[u8]) -> Result<Self, SocketAddressError> {
        if c_int::from(family) == AF_UNSPEC && data.is_empty() {
            return Ok(Self::UNSPECIFIED);
        }
        let length: usize = HEADER_SIZE.saturating_add(data.len());
        validate(family, length)?;
        let mut address: Self = Self::empty(family, length);
        address.data[..data.len()].copy_from_slice(data);
        Ok(address)
    }

    ///
    /// # Description
    ///
    /// Decodes a socket address from the format that system call messages carry.
    ///
    /// Messages are decoded from payloads that another process wrote, so the length that the first
    /// byte encodes must be valid for the family that the second byte encodes. The bytes past that
    /// length are ignored.
    ///
    /// # Parameters
    ///
    /// - `bytes`: Socket address in the format that system call messages carry.
    ///
    /// # Returns
    ///
    /// On success, this function returns the socket address. On failure, it returns an error
    /// instead.
    ///
    /// # Errors
    ///
    /// - [`SocketAddressError::UnsupportedFamily`]: the family is not supported.
    /// - [`SocketAddressError::InvalidLength`]: the length is too short, too long, or otherwise not
    ///   valid for the family.
    ///
    pub fn try_from_bytes(bytes: [u8; Self::SIZE]) -> Result<Self, SocketAddressError> {
        let [len, family, data @ ..] = bytes;
        let length: usize = usize::from(len);
        validate(family, length)?;
        let mut address: Self = Self::empty(family, length);
        let end: usize = length.saturating_sub(HEADER_SIZE);
        address.data[..end].copy_from_slice(&data[..end]);
        Ok(address)
    }

    ///
    /// # Description
    ///
    /// Encodes the socket address in the format that system call messages carry.
    ///
    /// # Returns
    ///
    /// This function returns the encoded socket address.
    ///
    pub fn to_bytes(&self) -> [u8; Self::SIZE] {
        let mut bytes: [u8; Self::SIZE] = [0; Self::SIZE];
        bytes[0] = self.len;
        bytes[1] = self.family;
        bytes[HEADER_SIZE..].copy_from_slice(&self.data);
        bytes
    }

    ///
    /// # Description
    ///
    /// Returns the family of the socket address.
    ///
    /// # Returns
    ///
    /// This function returns the family of the socket address (an `AF_*` value).
    ///
    pub fn family(&self) -> sa_family_t {
        self.family
    }

    ///
    /// # Description
    ///
    /// Returns the length of the socket address.
    ///
    /// # Returns
    ///
    /// This function returns the length of the socket address, in bytes, including its length and
    /// its family.
    ///
    pub fn length(&self) -> usize {
        usize::from(self.len)
    }

    ///
    /// # Description
    ///
    /// Returns the bytes of the socket address that follow its length and its family.
    ///
    /// # Returns
    ///
    /// This function returns the bytes of the socket address that follow its length and its
    /// family.
    ///
    pub fn data(&self) -> &[u8] {
        &self.data[..self.length().saturating_sub(HEADER_SIZE)]
    }

    /// Returns an address of `family` with `length`, whose bytes are zeros. The caller ensures that
    /// the length is valid for the family.
    fn empty(family: sa_family_t, length: usize) -> Self {
        Self {
            // The length of a valid address fits in its length byte.
            len: length as u8,
            family,
            data: [0; Self::DATA_SIZE],
        }
    }

    /// Writes `bytes` at `offset` of the image of the address. The offset is that of a field of a
    /// supported address, which follows the length and the family.
    fn put(&mut self, offset: usize, bytes: &[u8]) {
        let start: usize = offset - HEADER_SIZE;
        self.data[start..start + bytes.len()].copy_from_slice(bytes);
    }

    /// Reads the `N` bytes at `offset` of the image of the address. The offset is that of a field
    /// of a supported address, which follows the length and the family.
    fn get<const N: usize>(&self, offset: usize) -> [u8; N] {
        let start: usize = offset - HEADER_SIZE;
        let mut bytes: [u8; N] = [0; N];
        bytes.copy_from_slice(&self.data[start..start + N]);
        bytes
    }

    /// Checks that the address is of `family`.
    fn check_family(&self, family: c_int) -> Result<(), SocketAddressError> {
        if c_int::from(self.family) == family {
            Ok(())
        } else {
            Err(SocketAddressError::UnsupportedFamily(self.family))
        }
    }
}

impl fmt::Debug for SocketAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SocketAddress")
            .field("family", &self.family)
            .field("length", &self.len)
            .field("data", &self.data())
            .finish()
    }
}

impl From<&sockaddr_in> for SocketAddress {
    fn from(addr: &sockaddr_in) -> Self {
        let mut address: Self = Self::empty(AF_INET as sa_family_t, mem::size_of::<sockaddr_in>());
        address.put(mem::offset_of!(sockaddr_in, sin_port), &addr.sin_port.to_ne_bytes());
        address.put(mem::offset_of!(sockaddr_in, sin_addr), &addr.sin_addr.s_addr.to_ne_bytes());
        address.put(mem::offset_of!(sockaddr_in, sin_zero), &addr.sin_zero);
        address
    }
}

impl TryFrom<&SocketAddress> for sockaddr_in {
    type Error = SocketAddressError;

    fn try_from(address: &SocketAddress) -> Result<Self, Self::Error> {
        address.check_family(AF_INET)?;
        Ok(Self {
            sin_len: address.len,
            sin_family: address.family,
            sin_port: u16::from_ne_bytes(address.get(mem::offset_of!(sockaddr_in, sin_port))),
            sin_addr: in_addr {
                s_addr: u32::from_ne_bytes(address.get(mem::offset_of!(sockaddr_in, sin_addr))),
            },
            sin_zero: address.get(mem::offset_of!(sockaddr_in, sin_zero)),
        })
    }
}

impl From<&sockaddr_in6> for SocketAddress {
    fn from(addr: &sockaddr_in6) -> Self {
        let mut address: Self =
            Self::empty(AF_INET6 as sa_family_t, mem::size_of::<sockaddr_in6>());
        address.put(mem::offset_of!(sockaddr_in6, sin6_port), &addr.sin6_port.to_ne_bytes());
        address
            .put(mem::offset_of!(sockaddr_in6, sin6_flowinfo), &addr.sin6_flowinfo.to_ne_bytes());
        address.put(mem::offset_of!(sockaddr_in6, sin6_addr), &addr.sin6_addr.s6_addr);
        // The scope identifier is in host byte order, which is little endian on Nanvix.
        address
            .put(mem::offset_of!(sockaddr_in6, sin6_scope_id), &addr.sin6_scope_id.to_le_bytes());
        address
    }
}

impl TryFrom<&SocketAddress> for sockaddr_in6 {
    type Error = SocketAddressError;

    fn try_from(address: &SocketAddress) -> Result<Self, Self::Error> {
        address.check_family(AF_INET6)?;
        Ok(Self {
            sin6_len: address.len,
            sin6_family: address.family,
            sin6_port: u16::from_ne_bytes(address.get(mem::offset_of!(sockaddr_in6, sin6_port))),
            sin6_flowinfo: u32::from_ne_bytes(
                address.get(mem::offset_of!(sockaddr_in6, sin6_flowinfo)),
            ),
            sin6_addr: in6_addr {
                s6_addr: address.get(mem::offset_of!(sockaddr_in6, sin6_addr)),
            },
            sin6_scope_id: u32::from_le_bytes(
                address.get(mem::offset_of!(sockaddr_in6, sin6_scope_id)),
            ),
        })
    }
}

impl TryFrom<&sockaddr_un> for SocketAddress {
    type Error = SocketAddressError;

    fn try_from(addr: &sockaddr_un) -> Result<Self, Self::Error> {
        // The length of a Unix address depends on its path, so it is the one that the address
        // declares, and only the bytes of the path within it belong to the address.
        let family: sa_family_t = AF_UNIX as sa_family_t;
        let length: usize = usize::from(addr.sun_len);
        validate(family, length)?;
        let path: [u8; SUNPATHLEN] = addr.sun_path.map(|c| c as u8);
        Self::new(family, &path[..length - HEADER_SIZE])
    }
}

impl TryFrom<&SocketAddress> for sockaddr_un {
    type Error = SocketAddressError;

    fn try_from(address: &SocketAddress) -> Result<Self, Self::Error> {
        address.check_family(AF_UNIX)?;
        let mut sun_path: [c_char; SUNPATHLEN] = [0; SUNPATHLEN];
        for (c, byte) in sun_path.iter_mut().zip(address.data()) {
            *c = *byte as c_char;
        }
        Ok(Self {
            sun_len: address.len,
            sun_family: address.family,
            sun_path,
        })
    }
}

impl TryFrom<&SocketAddr> for SocketAddress {
    type Error = Error;

    fn try_from(addr: &SocketAddr) -> Result<Self, Self::Error> {
        match addr {
            SocketAddr::V4(addr) => Ok(Self::from(&sockaddr_in::try_from(addr)?)),
            SocketAddr::V6(addr) => Ok(Self::from(&sockaddr_in6::from(addr))),
            SocketAddr::Unix(addr) => Ok(Self::try_from(&sockaddr_un::try_from(addr)?)?),
        }
    }
}

impl TryFrom<&SocketAddress> for SocketAddr {
    type Error = Error;

    fn try_from(address: &SocketAddress) -> Result<Self, Self::Error> {
        match c_int::from(address.family) {
            AF_INET => Ok(SocketAddr::V4(SocketAddrV4::from(&sockaddr_in::try_from(address)?))),
            AF_INET6 => Ok(SocketAddr::V6(SocketAddrV6::from(&sockaddr_in6::try_from(address)?))),
            AF_UNIX => {
                Ok(SocketAddr::Unix(SocketAddrUnix::try_from(&sockaddr_un::try_from(address)?)?))
            },
            _ => Err(SocketAddressError::UnsupportedFamily(address.family).into()),
        }
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Checks that a length is valid for a socket address of a family: an unspecified address is empty,
/// an Internet address has the size of its structure, and a Unix address holds at most a full path.
///
/// # Parameters
///
/// - `family`: Family of the address (an `AF_*` value).
/// - `length`: Length of the address, in bytes, including its length and its family.
///
/// # Returns
///
/// This function returns empty if the length is valid for the family, and an error otherwise.
///
/// # Errors
///
/// - [`SocketAddressError::UnsupportedFamily`]: `family` is not a supported family.
/// - [`SocketAddressError::InvalidLength`]: `length` is not valid for `family`.
///
fn validate(family: sa_family_t, length: usize) -> Result<(), SocketAddressError> {
    let valid: bool = match c_int::from(family) {
        AF_UNSPEC => length == 0,
        AF_INET => length == mem::size_of::<sockaddr_in>(),
        AF_INET6 => length == mem::size_of::<sockaddr_in6>(),
        AF_UNIX => (HEADER_SIZE..=mem::size_of::<sockaddr_un>()).contains(&length),
        _ => return Err(SocketAddressError::UnsupportedFamily(family)),
    };
    if valid {
        Ok(())
    } else {
        Err(SocketAddressError::InvalidLength { family, length })
    }
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(test)]
mod tests;
