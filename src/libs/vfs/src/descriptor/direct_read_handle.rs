// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Zero-copy direct-read descriptor handle.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    filesystem::Stat,
    mount::MountId,
};
use ::fat32::Fat32Error;
use ::sysapi::{
    ffi::c_int,
    sys_types::off_t,
    unistd::file_seek,
};

//==================================================================================================
// Structures
//==================================================================================================

/// Zero-copy direct memory access handle for file reads.
///
/// When a file's data is stored contiguously in an in-memory filesystem
/// image, reads can be served directly from the image buffer via memcpy,
/// bypassing all cluster chain traversal.
///
/// The handle is not counted as an open file of the mount whose image it reads, so the VFS only
/// creates one for a file of a permanent mount, whose image is never freed, see
/// [`file_raw_region()`](crate::file::file_raw_region), and only if the filesystem of the mount is
/// read-only, as the data of a file of any other one can move, or be freed and reused, while it is
/// read.
pub struct DirectReadHandle {
    /// Pointer to the file's data within the filesystem image.
    data: *const u8,
    /// File size in bytes.
    size: usize,
    /// Current read position.
    position: usize,
    /// The mount whose image holds the data, if it is known.
    mount_id: Option<MountId>,
    /// Metadata of the file when it was opened, if they are known, which never change, as the
    /// filesystem of the file is read-only.
    metadata: Option<Stat>,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl DirectReadHandle {
    /// Creates a handle that reads `size` bytes at `data` in place.
    ///
    /// # Parameters
    ///
    /// - `data`: Pointer to the data of the file.
    /// - `size`: Size of the file in bytes.
    ///
    /// # Returns
    ///
    /// A handle positioned at the start of the data.
    ///
    /// # Safety
    ///
    /// Nothing tells the handle when the memory that it reads is freed or modified, so the caller
    /// must ensure that:
    ///
    /// - `data` is valid for reads of `size` bytes for as long as the handle exists.
    /// - Nothing writes to these bytes while [`DirectReadHandle::read()`] copies them.
    pub unsafe fn new(data: *const u8, size: usize) -> Self {
        Self {
            data,
            size,
            position: 0,
            mount_id: None,
            metadata: None,
        }
    }

    /// Records the metadata of the file that the handle reads.
    ///
    /// # Parameters
    ///
    /// - `metadata`: The metadata of the file.
    ///
    /// # Returns
    ///
    /// The handle, which now knows the metadata of its file.
    pub(crate) fn with_metadata(mut self, metadata: Stat) -> Self {
        self.metadata = Some(metadata);
        self
    }

    /// Returns the metadata of the file that the handle reads, if they are known.
    pub(crate) fn metadata(&self) -> Option<Stat> {
        self.metadata
    }

    /// Records the mount whose image holds the data that the handle reads.
    ///
    /// # Parameters
    ///
    /// - `mount_id`: The mount whose image holds the data.
    ///
    /// # Returns
    ///
    /// The handle, which now knows its mount.
    pub(crate) fn on_mount(mut self, mount_id: MountId) -> Self {
        self.mount_id = Some(mount_id);
        self
    }

    /// Returns the mount whose image holds the data that the handle reads, if it is known.
    pub(crate) fn mount_id(&self) -> Option<MountId> {
        self.mount_id
    }

    /// Reads data from the direct memory region.
    pub fn read(&mut self, buf: &mut [u8]) -> usize {
        let remaining: usize = self.size.saturating_sub(self.position);
        let to_read: usize = buf.len().min(remaining);
        if to_read == 0 {
            return 0;
        }
        // SAFETY: The caller of `new()` guarantees that `data` is valid for reads of `size` bytes
        // while the handle exists, and that nothing writes to them during the copy. Also,
        // position + to_read <= size (guaranteed by min above).
        unsafe {
            let src: *const u8 = self.data.add(self.position);
            core::ptr::copy_nonoverlapping(src, buf.as_mut_ptr(), to_read);
        }
        self.position += to_read;
        to_read
    }

    /// Seeks to a position in the direct memory region.
    pub fn seek(&mut self, offset: off_t, whence: c_int) -> Result<off_t, Fat32Error> {
        let new_pos: i64 = match whence {
            file_seek::SEEK_SET => offset,
            file_seek::SEEK_CUR => self.position as i64 + offset,
            file_seek::SEEK_END => self.size as i64 + offset,
            _ => return Err(Fat32Error::InvalidArgument),
        };
        if new_pos < 0 || new_pos > self.size as i64 {
            return Err(Fat32Error::InvalidSeek);
        }
        self.position = new_pos as usize;
        Ok(new_pos as off_t)
    }

    /// Returns the file size.
    pub fn size(&self) -> usize {
        self.size
    }
}
