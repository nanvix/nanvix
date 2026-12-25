// Copyright (c) The Maintainers of Nanvix.
// Licensed under the MIT license.

//! Read-only FAT file handle implementation.
//!
//! Provides a `ReadOnlyFatFile` type that reads a file of a read-only FAT filesystem in place.
//! Unlike [`FatFile`](super::FatFile), it can only read: it has no write or truncate methods, and
//! it needs neither permission flags nor a modification epoch to tell them apart. This type is
//! deliberately marked `!Send + !Sync` to prevent accidental sharing across threads.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    error::Fat32Error,
    fat::{
        file::{
            seek_target,
            SeekFrom,
        },
        filesystem::{
            fat_stat,
            FatStat,
        },
        node::NodeIndex,
        tree::{
            Cursor,
            Tree,
        },
    },
};
use ::core::{
    fmt,
    marker::PhantomData,
};

//==================================================================================================
// Structures
//==================================================================================================

/// A file handle for a file on a read-only FAT filesystem.
///
/// Reads the file in place, from the image of the filesystem. Only a read-only
/// [`Fat`](super::Fat) opens one, see [`Fat::open_readonly()`](super::Fat::open_readonly).
///
/// # Read-Only
///
/// Nothing can change a read-only filesystem, so this handle is always readable and never
/// writable, and its type says so: it has no write or truncate methods, and it does not track
/// permissions. This sets it apart from [`FatFile`](super::FatFile), which checks what the file
/// was opened for on every read and write. Nothing can remove the file either, so the handle does
/// not count itself as a handle of the file.
///
/// # Thread Safety
///
/// This type is intentionally `!Send + !Sync` because file handles have mutable internal state
/// (position, buffers) and the FAT filesystem itself is not thread-safe. The
/// `PhantomData<*const ()>` marker ensures that if multi-threading is ever added to guests, code
/// that tries to share file handles across threads will fail to compile.
pub struct ReadOnlyFatFile<'a> {
    /// Files and directories of the filesystem of the file.
    tree: &'a Tree,
    /// Node of the file.
    node: NodeIndex,
    /// Position of the handle in the file.
    position: u64,
    /// Where the handle was last in the chain of the file.
    cursor: Cursor,
    /// Marker to make this type `!Send + !Sync`.
    _not_send_sync: PhantomData<*const ()>,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl<'a> ReadOnlyFatFile<'a> {
    /// Creates a new file handle.
    ///
    /// # Parameters
    ///
    /// - `tree`: Files and directories of the read-only filesystem of the file.
    /// - `node`: Node of the file.
    pub(super) fn new(tree: &'a Tree, node: NodeIndex) -> Self {
        Self {
            tree,
            node,
            position: 0,
            cursor: Cursor::default(),
            _not_send_sync: PhantomData,
        }
    }

    /// Gets the file size in bytes.
    ///
    /// # Returns
    ///
    /// The file size, which the node of the file keeps.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::IoError`] if the node of the file does not exist.
    pub fn len(&mut self) -> Result<u64, Fat32Error> {
        Ok(self.tree.stat(self.node)?.size)
    }

    /// Gets the metadata of the file.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::IoError`] if the node of the file does not exist.
    pub fn stat(&mut self) -> Result<FatStat, Fat32Error> {
        Ok(fat_stat(self.tree.stat(self.node)?))
    }

    /// Returns true if the file is empty.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::IoError`] if determining size fails.
    pub fn is_empty(&mut self) -> Result<bool, Fat32Error> {
        Ok(self.len()? == 0)
    }

    /// Reads data from the file.
    ///
    /// # Parameters
    ///
    /// - `buf`: The buffer to read data into.
    ///
    /// # Returns
    ///
    /// The number of bytes read, or 0 at the end of the file.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::IoError`] on read failure.
    pub fn read(&mut self, buf: &mut [u8]) -> Result<usize, Fat32Error> {
        let count: usize = self
            .tree
            .read_at(self.node, self.position, buf, &mut self.cursor)?;
        self.position += count as u64;
        Ok(count)
    }

    /// Seeks to a position in the file.
    ///
    /// A position past the end of the file is clamped to the end of the file.
    ///
    /// # Parameters
    ///
    /// - `pos`: The target seek position.
    ///
    /// # Returns
    ///
    /// The new file position, or an error.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::InvalidPath`] if the target position is negative, or past the largest size
    ///   of a file, [`MAX_FILE_SIZE`](super::MAX_FILE_SIZE).
    /// - [`Fat32Error::IoError`] if the node of the file does not exist.
    pub fn seek(&mut self, pos: SeekFrom) -> Result<u64, Fat32Error> {
        let size: u64 = self.len()?;
        self.position = seek_target(self.position, size, pos)?;
        Ok(self.position)
    }
}

//==================================================================================================
// Trait Implementations
//==================================================================================================

impl fmt::Debug for ReadOnlyFatFile<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReadOnlyFatFile").finish_non_exhaustive()
    }
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(all(test, feature = "std"))]
#[allow(clippy::expect_used)]
mod tests;
