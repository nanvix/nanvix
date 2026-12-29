// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! In-memory FAT images.

//==================================================================================================
// Imports
//==================================================================================================

use crate::error::Fat32Error;
use ::core::ptr::NonNull;

//==================================================================================================
// Structures
//==================================================================================================

/// A FAT image in a memory region.
///
/// # Description
///
/// The native FAT implementation reads and writes its image in place, through this type, which
/// checks the bounds of every access. It copies bytes in and out of the image and never lends a
/// reference into it, so a write cannot invalidate a reference to the image that someone else
/// holds. Only [`Image::as_ptr()`] hands out the address of the image, for reads in place.
///
/// # Errors
///
/// An access fails with [`Fat32Error::IoError`] if it does not lie entirely in the image. An image
/// is either writable or read-only, and a write to a read-only image fails with
/// [`Fat32Error::ReadOnly`]. A failed access changes nothing.
#[derive(Debug)]
pub(crate) struct Image {
    /// Start of the memory region.
    base: NonNull<u8>,
    /// Size of the memory region in bytes.
    len: usize,
    /// Whether the image can be written.
    writable: bool,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl Image {
    /// Creates an image over a memory region.
    ///
    /// # Parameters
    ///
    /// - `base`: Start of the memory region.
    /// - `len`: Size of the memory region in bytes.
    /// - `writable`: Whether the image can be written.
    ///
    /// # Returns
    ///
    /// The image.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::InvalidArgument`] if `base` is null or `len` is zero.
    ///
    /// # Safety
    ///
    /// The caller must ensure that the `len` bytes at `base` are readable, and also writable if
    /// `writable` is `true`, for the lifetime of the image, and that nothing else accesses them in
    /// the meantime, other than through the pointers that [`Image::as_ptr()`] returns.
    pub(crate) unsafe fn new(
        base: *mut u8,
        len: usize,
        writable: bool,
    ) -> Result<Self, Fat32Error> {
        let base: NonNull<u8> = NonNull::new(base).ok_or(Fat32Error::InvalidArgument)?;
        if len == 0 {
            return Err(Fat32Error::InvalidArgument);
        }
        Ok(Self {
            base,
            len,
            writable,
        })
    }

    /// Returns the size of the image in bytes.
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    /// Returns whether the image can be written.
    pub(crate) fn is_writable(&self) -> bool {
        self.writable
    }

    /// Copies `buf.len()` bytes out of the image, from `offset` on, into `buf`.
    pub(crate) fn read(&self, offset: usize, buf: &mut [u8]) -> Result<(), Fat32Error> {
        let src: *const u8 = self.as_ptr(offset, buf.len())?;
        // SAFETY: `as_ptr()` checked that the bytes lie in the image, which the contract of `new()`
        // makes readable, and `buf` cannot overlap the image, which only this type accesses.
        unsafe { ::core::ptr::copy_nonoverlapping(src, buf.as_mut_ptr(), buf.len()) };
        Ok(())
    }

    /// Reads `N` bytes of the image, from `offset` on.
    pub(crate) fn read_array<const N: usize>(&self, offset: usize) -> Result<[u8; N], Fat32Error> {
        let mut bytes: [u8; N] = [0; N];
        self.read(offset, &mut bytes)?;
        Ok(bytes)
    }

    /// Reads a little-endian 16-bit value at `offset`.
    pub(crate) fn read_u16(&self, offset: usize) -> Result<u16, Fat32Error> {
        Ok(u16::from_le_bytes(self.read_array(offset)?))
    }

    /// Reads a little-endian 32-bit value at `offset`.
    pub(crate) fn read_u32(&self, offset: usize) -> Result<u32, Fat32Error> {
        Ok(u32::from_le_bytes(self.read_array(offset)?))
    }

    /// Copies `data` into the image, from `offset` on.
    pub(crate) fn write(&self, offset: usize, data: &[u8]) -> Result<(), Fat32Error> {
        let dst: *mut u8 = self.as_mut_ptr(offset, data.len())?;
        // SAFETY: `as_mut_ptr()` checked that the bytes lie in the image, which is writable, and
        // `data` cannot overlap the image, which only this type accesses.
        unsafe { ::core::ptr::copy_nonoverlapping(data.as_ptr(), dst, data.len()) };
        Ok(())
    }

    /// Writes a little-endian 16-bit value at `offset`.
    pub(crate) fn write_u16(&self, offset: usize, value: u16) -> Result<(), Fat32Error> {
        self.write(offset, &value.to_le_bytes())
    }

    /// Writes a little-endian 32-bit value at `offset`.
    pub(crate) fn write_u32(&self, offset: usize, value: u32) -> Result<(), Fat32Error> {
        self.write(offset, &value.to_le_bytes())
    }

    /// Sets the `len` bytes of the image from `offset` on to `value`.
    pub(crate) fn fill(&self, offset: usize, len: usize, value: u8) -> Result<(), Fat32Error> {
        let dst: *mut u8 = self.as_mut_ptr(offset, len)?;
        // SAFETY: `as_mut_ptr()` checked that the bytes lie in the image, which is writable.
        unsafe { ::core::ptr::write_bytes(dst, value, len) };
        Ok(())
    }

    /// Returns the address of the `len` bytes of the image from `offset` on, for reads in place.
    ///
    /// The bytes stay readable for the lifetime of the image, but a write to the image may change
    /// them in the meantime.
    pub(crate) fn as_ptr(&self, offset: usize, len: usize) -> Result<*const u8, Fat32Error> {
        match offset.checked_add(len) {
            // SAFETY: The offset lies within the memory region, or one byte past its end.
            Some(end) if end <= self.len => Ok(unsafe { self.base.as_ptr().add(offset) }),
            _ => Err(Fat32Error::IoError),
        }
    }

    /// Returns the address of the `len` bytes of the image from `offset` on, for writes.
    fn as_mut_ptr(&self, offset: usize, len: usize) -> Result<*mut u8, Fat32Error> {
        if !self.writable {
            return Err(Fat32Error::ReadOnly);
        }
        Ok(self.as_ptr(offset, len)?.cast_mut())
    }
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(all(test, feature = "std"))]
#[allow(clippy::expect_used)]
mod tests;
