// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Modules
//==================================================================================================

#[cfg(feature = "test")]
pub(super) mod test;

//==================================================================================================
// Imports
//==================================================================================================

use crate::hal::mem::types::address::{
    Address,
    VirtualAddress,
};
use ::sys::{
    config::memory_layout::{
        USER_BASE,
        USER_END,
    },
    error::{
        Error,
        ErrorCode,
    },
};

//==================================================================================================
// Structures
//==================================================================================================

///
/// # Description
///
/// A virtual address that lies in user space.
///
/// # Notes
///
/// The constructors of this type are the only way to build a value of it, and they check that the
/// address, or the whole memory region that starts at it, lies in user space. Holding a value thus
/// proves that the check was done.
///
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct UserAddress(VirtualAddress);

///
/// # Description
///
/// A virtual address that lies in kernel space.
///
/// # Notes
///
/// Kernel space is the part of the virtual address space that is not user space: the range below
/// user space, which holds the kernel image and pool, and the range above it, which holds
/// memory-mapped devices.
///
/// The constructors of this type are the only way to build a value of it, and they check that the
/// address, or the whole memory region that starts at it, lies in kernel space. Holding a value
/// thus proves that the check was done.
///
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct KernelAddress(VirtualAddress);

//==================================================================================================
// Implementations
//==================================================================================================

impl UserAddress {
    ///
    /// # Description
    ///
    /// Instantiates a [`UserAddress`] from a virtual address that lies in user space.
    ///
    /// # Parameters
    ///
    /// - `addr`: Virtual address.
    ///
    /// # Returns
    ///
    /// Upon success, the user address is returned. Upon failure, an error is returned instead.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::BadAddress`]: `addr` does not lie in user space.
    ///
    pub fn new(addr: VirtualAddress) -> Result<Self, Error> {
        if !is_user(addr) {
            return Err(Error::new(ErrorCode::BadAddress, "address does not lie in user space"));
        }

        Ok(Self(addr))
    }

    ///
    /// # Description
    ///
    /// Instantiates a [`UserAddress`] from the start address of a memory region that lies entirely
    /// in user space.
    ///
    /// # Parameters
    ///
    /// - `start`: Start address of the region.
    /// - `size`: Size of the region in bytes.
    ///
    /// # Returns
    ///
    /// Upon success, the user address of the start of the region is returned. Upon failure, an
    /// error is returned instead.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::BadAddress`]: The region is empty, extends beyond the end of the virtual
    ///   address space, or does not lie entirely in user space.
    ///
    pub fn from_region(start: VirtualAddress, size: usize) -> Result<Self, Error> {
        // User space is a single range of addresses, so it holds a region if it holds the first and
        // last bytes of the region.
        match last_byte(start, size) {
            Some(last) if is_user(start) && is_user(last) => Ok(Self(start)),
            _ => {
                Err(Error::new(ErrorCode::BadAddress, "region does not lie entirely in user space"))
            },
        }
    }

    ///
    /// # Description
    ///
    /// Converts the target [`UserAddress`] into a raw value.
    ///
    /// # Returns
    ///
    /// The raw value of the target [`UserAddress`].
    ///
    pub fn into_raw_value(self) -> usize {
        self.0.into_raw_value()
    }
}

impl KernelAddress {
    ///
    /// # Description
    ///
    /// Instantiates a [`KernelAddress`] from a virtual address that lies in kernel space.
    ///
    /// # Parameters
    ///
    /// - `addr`: Virtual address.
    ///
    /// # Returns
    ///
    /// Upon success, the kernel address is returned. Upon failure, an error is returned instead.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::BadAddress`]: `addr` does not lie in kernel space.
    ///
    pub fn new(addr: VirtualAddress) -> Result<Self, Error> {
        if is_user(addr) {
            return Err(Error::new(ErrorCode::BadAddress, "address does not lie in kernel space"));
        }

        Ok(Self(addr))
    }

    ///
    /// # Description
    ///
    /// Instantiates a [`KernelAddress`] from the start address of a memory region that lies
    /// entirely in kernel space.
    ///
    /// # Parameters
    ///
    /// - `start`: Start address of the region.
    /// - `size`: Size of the region in bytes.
    ///
    /// # Returns
    ///
    /// Upon success, the kernel address of the start of the region is returned. Upon failure, an
    /// error is returned instead.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::BadAddress`]: The region is empty, extends beyond the end of the virtual
    ///   address space, or does not lie entirely in kernel space.
    ///
    pub fn from_region(start: VirtualAddress, size: usize) -> Result<Self, Error> {
        // Kernel space is made of the ranges below and above user space, so a region lies in it if
        // it ends below user space or starts above it. Checking only its first and last bytes would
        // accept a region that spans the whole user space.
        match last_byte(start, size) {
            Some(last) if last < USER_BASE || start >= USER_END => Ok(Self(start)),
            _ => Err(Error::new(
                ErrorCode::BadAddress,
                "region does not lie entirely in kernel space",
            )),
        }
    }

    ///
    /// # Description
    ///
    /// Converts the target [`KernelAddress`] into a raw value.
    ///
    /// # Returns
    ///
    /// The raw value of the target [`KernelAddress`].
    ///
    pub fn into_raw_value(self) -> usize {
        self.0.into_raw_value()
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Asserts whether a virtual address lies in user space.
///
/// # Parameters
///
/// - `addr`: Virtual address.
///
/// # Returns
///
/// `true` if `addr` lies in user space, `false` otherwise.
///
fn is_user(addr: VirtualAddress) -> bool {
    addr >= USER_BASE && addr < USER_END
}

///
/// # Description
///
/// Computes the address of the last byte of a memory region.
///
/// # Parameters
///
/// - `start`: Start address of the region.
/// - `size`: Size of the region in bytes.
///
/// # Returns
///
/// The address of the last byte of the region, or [`None`] if the region is empty or extends beyond
/// the end of the virtual address space.
///
fn last_byte(start: VirtualAddress, size: usize) -> Option<VirtualAddress> {
    start.checked_add(size.checked_sub(1)?)
}
