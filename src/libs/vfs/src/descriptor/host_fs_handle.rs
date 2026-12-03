// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Host filesystem descriptor handle.

//==================================================================================================
// Imports
//==================================================================================================

use ::alloc::string::String;
use ::fat32::Fat32Error;
use ::sysapi::{
    ffi::c_int,
    sys_types::off_t,
};

//==================================================================================================
// Structures
//==================================================================================================

/// Handle for a file opened on the host filesystem via hostfsd.
///
/// This handle stores the remote file descriptor returned by hostfsd.
/// The VFS cannot perform I/O on this handle directly — all operations
/// must be forwarded via IKC by the owning daemon (vfsd).
///
/// The `is_dir` flag is set once at open time and never re-checked. If the
/// host-side path changes type out-of-band (e.g., replaced by a directory),
/// subsequent operations will use the stale classification.
pub struct HostFsHandle {
    /// Remote file descriptor on the host side.
    remote_fd: i32,
    /// Whether this is a directory.
    is_dir: bool,
    /// Absolute path used to open this handle (stored only for directories to support dirfd).
    path: Option<String>,
    /// Next directory entry index to return on the following `getdents` call.
    readdir_offset: u32,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl HostFsHandle {
    /// Creates a new HostFs handle with the given remote file descriptor.
    ///
    /// The `path` argument is only meaningful for directory handles (used by dirfd resolution).
    /// Pass `None` for regular file handles to avoid unnecessary allocations.
    pub fn new(remote_fd: i32, is_dir: bool, path: Option<String>) -> Self {
        Self {
            remote_fd,
            is_dir,
            path: if is_dir { path } else { None },
            readdir_offset: 0,
        }
    }

    /// Returns the remote file descriptor.
    pub fn remote_fd(&self) -> i32 {
        self.remote_fd
    }

    /// Returns whether this is a directory handle.
    pub fn is_dir(&self) -> bool {
        self.is_dir
    }

    /// Returns the path used to open this handle (only available for directories).
    pub fn path(&self) -> Option<&str> {
        self.path.as_deref()
    }

    /// Returns the current directory iteration cursor.
    pub fn readdir_offset(&self) -> u32 {
        self.readdir_offset
    }

    /// Sets the directory iteration cursor.
    pub fn set_readdir_offset(&mut self, offset: u32) {
        self.readdir_offset = offset;
    }

    /// Moves the directory iteration cursor, as `lseek()` does on a directory.
    ///
    /// The position of a directory is the index of the entry that the next read returns, and it is
    /// kept here rather than on the host. Rewinding to position zero makes hostfsd list the
    /// directory afresh, because a read from the first entry rebuilds its cached listing.
    ///
    /// # Errors
    ///
    /// Fails with [`Fat32Error::NotADirectory`] if this handle is not a directory, with
    /// [`Fat32Error::InvalidArgument`] if `whence` is not `SEEK_SET` or `SEEK_CUR`, and with
    /// [`Fat32Error::InvalidSeek`] if the new position is negative or does not fit the cursor.
    pub fn seek_directory(&mut self, offset: off_t, whence: c_int) -> Result<off_t, Fat32Error> {
        if !self.is_dir {
            return Err(Fat32Error::NotADirectory);
        }
        let position: off_t =
            super::directory_handle::seek_position(self.readdir_offset.into(), offset, whence)?;
        self.readdir_offset = u32::try_from(position).map_err(|_| Fat32Error::InvalidSeek)?;
        Ok(position)
    }
}
