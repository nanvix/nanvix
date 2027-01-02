// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Backend-neutral filesystem metadata.

//==================================================================================================
// Structures
//==================================================================================================

/// File metadata returned by VFS operations.
///
/// Filesystem backends translate native metadata into this type before it is
/// converted to an outward-facing POSIX [`sysapi::sys_stat::stat`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stat {
    /// Size of the file in bytes (0 for directories).
    size: u64,
    /// Whether this is a directory.
    is_dir: bool,
    /// Last access time (Unix seconds).
    atime: i64,
    /// Last modification time (Unix seconds).
    mtime: i64,
    /// Last status change time (Unix seconds).
    ctime: i64,
    /// Inode number, if the backing filesystem tells its files apart by number.
    ino: Option<u64>,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl Stat {
    /// Creates a new `Stat` instance.
    ///
    /// # Parameters
    ///
    /// - `size`: File size in bytes (0 for directories).
    /// - `is_dir`: Whether this entry is a directory.
    /// - `atime`: Last access time (Unix seconds).
    /// - `mtime`: Last modification time (Unix seconds).
    /// - `ctime`: Last status change time (Unix seconds).
    pub fn new(size: u64, is_dir: bool, atime: i64, mtime: i64, ctime: i64) -> Self {
        Self {
            size,
            is_dir,
            atime,
            mtime,
            ctime,
            ino: None,
        }
    }

    /// Records the inode number of the entry.
    ///
    /// # Parameters
    ///
    /// - `ino`: The number, which no other file of the backing filesystem has while the file
    ///   exists.
    #[must_use]
    pub fn with_ino(mut self, ino: u64) -> Self {
        self.ino = Some(ino);
        self
    }

    /// Returns the file size in bytes (0 for directories).
    #[must_use]
    pub fn size(&self) -> u64 {
        self.size
    }

    /// Returns whether this entry is a directory.
    #[must_use]
    pub fn is_dir(&self) -> bool {
        self.is_dir
    }

    /// Returns the last access time (Unix seconds).
    #[must_use]
    pub fn atime(&self) -> i64 {
        self.atime
    }

    /// Returns the last modification time (Unix seconds).
    #[must_use]
    pub fn mtime(&self) -> i64 {
        self.mtime
    }

    /// Returns the last status change time (Unix seconds).
    #[must_use]
    pub fn ctime(&self) -> i64 {
        self.ctime
    }

    /// Returns the inode number of the entry, if the backing filesystem tells its files apart by
    /// number.
    #[must_use]
    pub fn ino(&self) -> Option<u64> {
        self.ino
    }
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(test)]
mod tests;
