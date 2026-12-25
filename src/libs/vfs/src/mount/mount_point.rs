// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Mounted FAT filesystem.

//==================================================================================================
// Imports
//==================================================================================================

use super::metadata_cache::MetadataCache;
use crate::filesystem::Stat;
use ::alloc::string::String;
use ::fat32::{
    Fat,
    Fat32Error,
    FatResolvedPath,
};

//==================================================================================================
// Structures
//==================================================================================================

/// A single mount point in the VFS.
///
/// # Metadata Cache
///
/// A mount caches the answers to the lookups that it serves, see [`Mount::stat()`],
/// [`Mount::file_raw_region()`] and [`Mount::has_non_directory_ancestor()`]. The cache is validated
/// against the modification epoch of the mounted filesystem, so it stays correct whether the
/// filesystem is modified through the [`Fat`] that [`Mount::fat()`] returns, or through the files
/// that are opened from it. The cache lives and dies with the filesystem, because a mount never
/// gives its [`Fat`] out by value or by mutable reference.
///
/// # Permanence
///
/// A mount is permanent when it can never be removed from the VFS, see [`Mount::into_permanent()`].
/// A file that is opened from a permanent mount cannot outlive the mount, so the VFS does not need
/// to count the open files of such a mount, which is what keeps any other mount from being removed
/// while it is in use.
pub struct Mount {
    /// Absolute path where this mount is rooted.
    path: String,
    /// FAT filesystem mounted at this path.
    fat: Fat,
    /// Whether the mount rejects mutating operations.
    readonly: bool,
    /// Whether the mount can never be removed from the VFS.
    permanent: bool,
    /// Cache of the lookups answered by `fat`.
    cache: MetadataCache,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl Mount {
    /// Creates a mount point that can be removed from the VFS.
    ///
    /// # Errors
    ///
    /// Returns [`Fat32Error::InvalidPath`] when `path` is not absolute.
    pub fn new(path: String, fat: Fat, readonly: bool) -> Result<Self, Fat32Error> {
        if !path.starts_with('/') {
            return Err(Fat32Error::InvalidPath);
        }
        Ok(Self {
            path,
            fat,
            readonly,
            permanent: false,
            cache: MetadataCache::new(),
        })
    }

    /// Makes this mount permanent, so that it can never be removed from the VFS.
    ///
    /// [`Vfs::remove_mount()`](super::Vfs::remove_mount) rejects a permanent mount.
    #[must_use]
    pub fn into_permanent(mut self) -> Self {
        self.permanent = true;
        self
    }

    /// Returns the mount path.
    #[inline]
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Returns the mounted FAT filesystem.
    #[inline]
    pub fn fat(&self) -> &Fat {
        &self.fat
    }

    /// Returns whether this mount is read-only.
    #[inline]
    pub fn readonly(&self) -> bool {
        self.readonly
    }

    /// Returns whether this mount can never be removed from the VFS.
    #[inline]
    pub fn is_permanent(&self) -> bool {
        self.permanent
    }

    /// Gets file or directory metadata, answering from the metadata cache when it can.
    ///
    /// The answer is always the one that [`Fat::stat()`] would give now, because the cache is
    /// validated against the modification epoch of the filesystem.
    ///
    /// # Parameters
    ///
    /// - `path`: Checked path relative to this mount.
    ///
    /// # Returns
    ///
    /// The metadata of the entry.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::NotFound`] if the path doesn't exist.
    /// - Any other error that [`Fat::stat()`] returns.
    pub(crate) fn stat(&mut self, path: &FatResolvedPath) -> Result<Stat, Fat32Error> {
        let fat: &Fat = &self.fat;
        self.cache.stat(fat.epoch(), path.as_str(), || {
            fat.stat(path).map(|info| {
                Stat::new(info.size, info.is_dir, info.atime, info.mtime, info.ctime)
                    .with_ino(info.ino)
            })
        })
    }

    /// Gets the location of the data of a file that can be read in place, answering from the
    /// metadata cache when it can.
    ///
    /// The answer is always the one that [`Fat::file_raw_region()`] would give now, because the
    /// cache is validated against the modification epoch of the filesystem. The cache only vouches
    /// for it at the time of the lookup and does not track the pointer after that, so whoever keeps
    /// it, such as a descriptor that reads the file in place, is not told when the file is modified
    /// or when this mount is removed, which is no different from when the lookup is not cached.
    /// This is why the VFS only reads the files of permanent mounts in place, see
    /// [`crate::filesystem::file_raw_region()`].
    ///
    /// # Parameters
    ///
    /// - `path`: Checked path relative to this mount.
    ///
    /// # Returns
    ///
    /// A pointer to the data of the file, inside the FAT image of this mount, and its size, if the
    /// file is not empty and is stored contiguously. `None` otherwise.
    pub(crate) fn file_raw_region(&mut self, path: &FatResolvedPath) -> Option<(*const u8, usize)> {
        let fat: &Fat = &self.fat;
        self.cache
            .raw_region(fat.epoch(), path.as_str(), || fat.file_raw_region(path))
    }

    /// Tells whether a proper ancestor of a path exists and is not a directory.
    ///
    /// This is [`Fat::has_non_directory_ancestor()`], except that the ancestors are looked up with
    /// [`Mount::stat()`], so a path whose ancestors were looked up before is answered from the
    /// metadata cache.
    ///
    /// # Parameters
    ///
    /// - `path`: Checked path relative to this mount.
    ///
    /// # Returns
    ///
    /// `true` if an ancestor of the path exists and is not a directory, `false` otherwise.
    pub(crate) fn has_non_directory_ancestor(&mut self, path: &FatResolvedPath) -> bool {
        let path: &str = path.as_str();
        let mut end: usize = path.len();
        while let Some(slash) = path[..end].rfind('/') {
            let ancestor: FatResolvedPath = match FatResolvedPath::new(String::from(&path[..slash]))
            {
                Ok(ancestor) => ancestor,
                Err(_) => return false,
            };
            if self.stat(&ancestor).is_ok_and(|stat| !stat.is_dir()) {
                return true;
            }
            end = slash;
        }
        false
    }

    /// Returns the path relative to this mount when `path` belongs to it.
    pub fn matches<'a>(&self, path: &'a str) -> Option<&'a str> {
        if self.path == "/" {
            Some(path.strip_prefix('/').unwrap_or(path))
        } else if path == self.path {
            Some("")
        } else if path.starts_with(&self.path) {
            let rest: &str = &path[self.path.len()..];
            rest.strip_prefix('/')
        } else {
            None
        }
    }
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests;
