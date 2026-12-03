// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Directory descriptor handle.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    filesystem::{
        self,
        DirEntry,
    },
    path::AnchoredPath,
};
use ::alloc::{
    string::String,
    vec::Vec,
};
use ::fat32::Fat32Error;
use ::sysapi::{
    fcntl::atflags::AT_FDCWD,
    ffi::c_int,
    sys_types::off_t,
    unistd::file_seek::{
        SEEK_CUR,
        SEEK_SET,
    },
};

//==================================================================================================
// Structures
//==================================================================================================

/// Handle for an open directory.
///
/// Stores the resolved path and lazily-loaded directory entries.
/// Entries are loaded on the first `getdents()` call and returned
/// in subsequent calls via an internal cursor.
pub struct DirectoryHandle {
    /// Absolute path of the directory in the VFS.
    path: String,
    /// Cached directory entries (populated on first read).
    entries: Option<Vec<DirEntry>>,
    /// Cursor into `entries` for sequential reads.
    cursor: usize,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl DirectoryHandle {
    /// Creates a new directory handle for the given VFS path.
    pub fn new(path: String) -> Self {
        Self {
            path,
            entries: None,
            cursor: 0,
        }
    }

    /// Returns the absolute path of this directory.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Returns the next batch of directory entries.
    ///
    /// Lazily loads entries from the VFS on the first call and returns
    /// up to `count` entries per invocation.
    pub fn read_entries(&mut self, count: usize) -> Result<Vec<DirEntry>, Fat32Error> {
        if self.entries.is_none() {
            let path = AnchoredPath::new(AT_FDCWD, self.path.clone())?;
            self.entries = Some(filesystem::read_dir(path)?);
        }
        let all: &[DirEntry] = self.entries.as_ref().unwrap();
        let remaining: &[DirEntry] = if self.cursor < all.len() {
            &all[self.cursor..]
        } else {
            &[]
        };
        let take: usize = core::cmp::min(count, remaining.len());
        let batch: Vec<DirEntry> = remaining[..take].to_vec();
        self.cursor += take;
        Ok(batch)
    }

    /// Moves the read position of the directory.
    ///
    /// The position of a directory is the index of the entry that the next read returns.
    /// Seeking to position zero rewinds the directory: it also drops the cached entries, so the
    /// next read reflects the current contents of the directory, as `rewinddir()` requires.
    ///
    /// # Errors
    ///
    /// Fails with [`Fat32Error::InvalidArgument`] if `whence` is not `SEEK_SET` or `SEEK_CUR`
    /// (a directory has no end to seek from), and with [`Fat32Error::InvalidSeek`] if the new
    /// position would be negative.
    pub fn seek(&mut self, offset: off_t, whence: c_int) -> Result<off_t, Fat32Error> {
        let position: off_t = seek_position(self.cursor as off_t, offset, whence)?;
        self.cursor = usize::try_from(position).map_err(|_| Fat32Error::InvalidSeek)?;
        if self.cursor == 0 {
            self.entries = None;
        }
        Ok(position)
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Computes the position that a directory seek moves to.
///
/// Directory positions are entry indices, so only `SEEK_SET` and `SEEK_CUR` are meaningful.
pub(super) fn seek_position(
    current: off_t,
    offset: off_t,
    whence: c_int,
) -> Result<off_t, Fat32Error> {
    let position: off_t = match whence {
        SEEK_SET => offset,
        SEEK_CUR => current.checked_add(offset).ok_or(Fat32Error::InvalidSeek)?,
        _ => return Err(Fat32Error::InvalidArgument),
    };
    if position < 0 {
        return Err(Fat32Error::InvalidSeek);
    }
    Ok(position)
}
