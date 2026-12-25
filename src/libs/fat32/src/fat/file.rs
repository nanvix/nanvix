// Copyright (c) The Maintainers of Nanvix.
// Licensed under the MIT license.

//! FAT file handle implementation.
//!
//! Provides a `FatFile` type that reads and writes a file through its node, and tracks read/write
//! permissions and the position of the handle in the file. This type is deliberately marked
//! `!Send + !Sync` to prevent accidental sharing across threads.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    error::Fat32Error,
    fat::{
        epoch::Epoch,
        filesystem::{
            fat_stat,
            FatStat,
        },
        node::NodeIndex,
        tree::{
            Cursor,
            Tree,
        },
        MAX_FILE_SIZE,
    },
};
use ::core::{
    fmt,
    marker::PhantomData,
};

//==================================================================================================
// Enumerations
//==================================================================================================

/// A position in a file to seek to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeekFrom {
    /// An offset from the start of the file.
    Start(u64),
    /// An offset from the end of the file.
    End(i64),
    /// An offset from the current position.
    Current(i64),
}

//==================================================================================================
// Structures
//==================================================================================================

/// A file handle for a file on a FAT filesystem.
///
/// Reads and writes the file through its node, and tracks read/write permissions.
///
/// # Node
///
/// The node of the file keeps its directory entry, which holds the size of the file, its first
/// cluster and its timestamps, and writes the entry to the filesystem on every change. Every handle
/// of the file, [`Fat::stat()`](super::Fat::stat) and the handles opened afterwards therefore see
/// the changes made through this handle right away. The node follows the entry of the file when the
/// file is renamed, and a file that is removed while this handle is open keeps its data until the
/// last of its handles is dropped.
///
/// # Modification Epoch
///
/// A write or a truncation through this handle modifies the filesystem without
/// going through [`Fat`](super::Fat) again, and so does dropping the last handle
/// of a removed file, which frees the data of the file, so this handle advances
/// the modification epoch of the filesystem, see [`Fat::epoch()`](super::Fat::epoch),
/// before it modifies anything.
///
/// # Thread Safety
///
/// This type is intentionally `!Send + !Sync` because file handles have
/// mutable internal state (position, buffers) and the FAT filesystem itself
/// is not thread-safe. The `PhantomData<*const ()>` marker ensures that if
/// multi-threading is ever added to guests, code that tries to share file
/// handles across threads will fail to compile.
pub struct FatFile<'a> {
    /// Files and directories of the filesystem of the file.
    tree: &'a Tree,
    /// Node of the file.
    node: NodeIndex,
    /// Position of the handle in the file.
    position: u64,
    /// Where the handle was last in the chain of the file.
    cursor: Cursor,
    /// Whether this file is open for reading.
    can_read: bool,
    /// Whether this file is open for writing.
    can_write: bool,
    /// Modification epoch of the filesystem that this file belongs to.
    epoch: &'a Epoch,
    /// Marker to make this type `!Send + !Sync`.
    _not_send_sync: PhantomData<*const ()>,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl<'a> FatFile<'a> {
    /// Opens a handle of a file.
    ///
    /// # Parameters
    ///
    /// - `tree`: Files and directories of the filesystem of the file.
    /// - `node`: Node of the file.
    /// - `can_read`: Whether the file is open for reading.
    /// - `can_write`: Whether the file is open for writing.
    /// - `epoch`: Modification epoch of the filesystem that the file belongs to.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::TooManyOpenFiles`] if the file has as many handles as it can count.
    /// - [`Fat32Error::IoError`] if the node does not exist.
    pub(super) fn open(
        tree: &'a Tree,
        node: NodeIndex,
        can_read: bool,
        can_write: bool,
        epoch: &'a Epoch,
    ) -> Result<Self, Fat32Error> {
        tree.open(node)?;
        Ok(Self {
            tree,
            node,
            position: 0,
            cursor: Cursor::default(),
            can_read,
            can_write,
            epoch,
            _not_send_sync: PhantomData,
        })
    }

    /// Returns true if this file is open for reading.
    #[inline]
    #[must_use]
    pub fn can_read(&self) -> bool {
        self.can_read
    }

    /// Returns true if this file is open for writing.
    #[inline]
    #[must_use]
    pub fn can_write(&self) -> bool {
        self.can_write
    }

    /// Gets the current file size in bytes.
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

    /// Gets the metadata of the file, which its node keeps whatever has become of its path.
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
    /// The number of bytes read, or an error.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::PermissionDenied`] if file is not open for reading.
    /// - [`Fat32Error::IoError`] on read failure.
    pub fn read(&mut self, buf: &mut [u8]) -> Result<usize, Fat32Error> {
        if !self.can_read {
            return Err(Fat32Error::PermissionDenied);
        }
        let count: usize = self
            .tree
            .read_at(self.node, self.position, buf, &mut self.cursor)?;
        self.position += count as u64;
        Ok(count)
    }

    /// Writes data to the file.
    ///
    /// The file grows as the write needs, and the write stamps it as modified.
    ///
    /// # Parameters
    ///
    /// - `buf`: The data to write.
    ///
    /// # Returns
    ///
    /// The number of bytes written, which is less than the size of `buf` if the filesystem fills up.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::ReadOnly`] if file is not open for writing.
    /// - [`Fat32Error::NoSpace`] if filesystem is full.
    /// - [`Fat32Error::FileTooLarge`] if the position is at the largest size of a file.
    /// - [`Fat32Error::IoError`] on write failure.
    pub fn write(&mut self, buf: &[u8]) -> Result<usize, Fat32Error> {
        if !self.can_write {
            return Err(Fat32Error::ReadOnly);
        }
        self.epoch.advance();
        let count: usize = self
            .tree
            .write_at(self.node, self.position, buf, &mut self.cursor)?;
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
    ///   of a file, [`MAX_FILE_SIZE`].
    /// - [`Fat32Error::IoError`] if the node of the file does not exist.
    pub fn seek(&mut self, pos: SeekFrom) -> Result<u64, Fat32Error> {
        let size: u64 = self.len()?;
        self.position = seek_target(self.position, size, pos)?;
        Ok(self.position)
    }

    /// Flushes any buffered data to the filesystem.
    ///
    /// Writes go to the filesystem right away, so there is nothing to flush.
    ///
    /// # Errors
    ///
    /// None.
    pub fn flush(&mut self) -> Result<(), Fat32Error> {
        Ok(())
    }

    /// Truncates the file at the current position.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::ReadOnly`] if file is not open for writing.
    /// - [`Fat32Error::IoError`] on truncate failure.
    pub fn truncate(&mut self) -> Result<(), Fat32Error> {
        if !self.can_write {
            return Err(Fat32Error::ReadOnly);
        }
        self.epoch.advance();
        self.tree
            .set_len(self.node, self.position, &mut self.cursor)
    }
}

//==================================================================================================
// Trait Implementations
//==================================================================================================

impl fmt::Debug for FatFile<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FatFile")
            .field("can_read", &self.can_read)
            .field("can_write", &self.can_write)
            .finish_non_exhaustive()
    }
}

impl Drop for FatFile<'_> {
    fn drop(&mut self) {
        if self.tree.frees_on_close(self.node) {
            self.epoch.advance();
        }
        // Closing fails only if the chain of a file that was removed while it was open is broken,
        // whose clusters then stay allocated, which a handle that is dropped cannot report.
        let _ = self.tree.close(self.node);
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Returns the position that a seek reaches in a file.
///
/// # Parameters
///
/// - `position`: The current position in the file.
/// - `size`: The size of the file.
/// - `pos`: The target seek position.
///
/// # Returns
///
/// The target position, clamped to the end of the file.
///
/// # Errors
///
/// - [`Fat32Error::InvalidPath`] if the target position is negative, or past the largest size of a
///   file, [`MAX_FILE_SIZE`].
pub(super) fn seek_target(position: u64, size: u64, pos: SeekFrom) -> Result<u64, Fat32Error> {
    let target: Option<u64> = match pos {
        SeekFrom::Start(offset) => Some(offset),
        SeekFrom::End(offset) => size.checked_add_signed(offset),
        SeekFrom::Current(offset) => position.checked_add_signed(offset),
    };
    target
        .filter(|&target: &u64| target <= MAX_FILE_SIZE)
        .map(|target: u64| target.min(size))
        .ok_or(Fat32Error::InvalidPath)
}
