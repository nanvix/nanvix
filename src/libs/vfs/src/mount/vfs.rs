// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Virtual filesystem layer.
//!
//! This module provides the VFS mount table and path resolution logic that
//! routes filesystem operations to the appropriate FAT backend.
//!
//! # Architecture
//!
//! The VFS maintains:
//! - A mount table mapping paths to FAT backends (sorted by path length for
//!   longest-prefix matching), where each mount has an identifier that is never reused
//! - A path-resolution cache keyed by normalized absolute paths
//!
//! Callers provide the current working directory when resolving relative paths.

//==================================================================================================
// Imports
//==================================================================================================

use super::{
    path_cache::PathCache,
    Mount,
    MountId,
};
use crate::path::AnchoredPath;
use ::alloc::{
    string::String,
    vec::Vec,
};
use ::fat32::{
    Fat32Error,
    FatResolvedPath,
};

//==================================================================================================
// VFS Structure
//==================================================================================================

/// Internal result of resolving a path through the VFS mount table.
pub(crate) struct FatResolutionContext {
    /// Identifier of the selected mount.
    pub(crate) mount_id: MountId,
    /// Normalized absolute path used as the cache key.
    pub(crate) normalized_absolute: String,
    /// Checked path relative to the selected FAT mount.
    pub(crate) fat_path: FatResolvedPath,
}

/// A mount of the mount table.
struct MountEntry {
    /// Identifier that [`Vfs::add_mount()`] assigned to the mount.
    id: MountId,
    /// The mount.
    mount: Mount,
}

/// Virtual filesystem managing mounts and path resolution.
///
/// # Path Resolution
///
/// 1. Normalize the path (resolve `.`, `..`, make absolute using cwd)
/// 2. Search mounts in order (sorted by path length descending)
/// 3. Return first mount where path starts with mount.path
/// 4. Extract relative path by stripping mount prefix
///
/// # Mount Identity
///
/// [`Vfs::add_mount()`] assigns each mount an identifier that it never assigns again, and a
/// resolution names its mount by that identifier rather than by the position of the mount in the
/// mount table, which changes as mounts are added and removed. Thus a change of the mount table
/// between the resolution of a path and an operation on the path never redirects the operation to
/// another mount: the operation finds the mount gone if it was removed.
pub struct Vfs {
    /// Mount table, sorted by path length descending for
    /// longest-prefix matching.
    mounts: Vec<MountEntry>,
    /// Value of the identifier that [`Vfs::add_mount()`] assigns to the next mount that it adds.
    next_mount_id: u64,
    /// Cache mapping normalized paths to their resolution. Invalidated
    /// whenever the mount table changes.
    resolve_cache: PathCache,
}

//==================================================================================================
// VFS Implementations
//==================================================================================================

impl Vfs {
    /// Creates a new empty VFS.
    pub fn new() -> Self {
        Self {
            mounts: Vec::new(),
            next_mount_id: 0,
            resolve_cache: PathCache::new(),
        }
    }

    /// Adds a mount point.
    ///
    /// The mount is inserted at the correct position to maintain
    /// descending path length order, which may move other mounts in the mount table, and it is
    /// assigned an identifier that no other mount of this VFS ever had.
    ///
    /// # Parameters
    ///
    /// - `mount`: The mount point to add.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::AlreadyExists`] if a mount already exists at the same path.
    /// - [`Fat32Error::NoSpace`] if this VFS has assigned all of its mount identifiers.
    pub fn add_mount(&mut self, mount: Mount) -> Result<(), Fat32Error> {
        if self
            .mounts
            .iter()
            .any(|candidate| candidate.mount.path() == mount.path())
        {
            return Err(Fat32Error::AlreadyExists);
        }

        let id: MountId = MountId::new(self.next_mount_id);
        self.next_mount_id = self
            .next_mount_id
            .checked_add(1)
            .ok_or(Fat32Error::NoSpace)?;

        let pos: usize = self
            .mounts
            .iter()
            .position(|candidate| candidate.mount.path().len() < mount.path().len())
            .unwrap_or(self.mounts.len());

        self.mounts.insert(pos, MountEntry { id, mount });
        // The mount table changed: a cached path may now resolve to
        // another mount, so drop the cached resolutions.
        self.resolve_cache.clear();
        Ok(())
    }

    /// Removes a mount point.
    ///
    /// # Parameters
    ///
    /// - `path`: The mount path to remove.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::NotFound`] if no mount exists at this path.
    /// - [`Fat32Error::PermissionDenied`] if the mount is permanent, see
    ///   [`Mount::into_permanent()`].
    pub fn remove_mount(&mut self, path: &str) -> Result<Mount, Fat32Error> {
        let (pos, entry): (usize, &MountEntry) = self
            .mounts
            .iter()
            .enumerate()
            .find(|(_, entry)| entry.mount.path() == path)
            .ok_or(Fat32Error::NotFound)?;
        if entry.mount.is_permanent() {
            return Err(Fat32Error::PermissionDenied);
        }

        let removed: MountEntry = self.mounts.remove(pos);
        // The mount table changed: a cached path may now resolve to
        // another mount, so drop the cached resolutions.
        self.resolve_cache.clear();
        Ok(removed.mount)
    }

    /// Normalizes a path to an absolute path.
    ///
    /// - Resolves `.` (current directory)
    /// - Resolves `..` (parent directory)
    /// - Makes relative paths absolute using `cwd`
    /// - Removes trailing slashes (except for root)
    ///
    /// # Parameters
    ///
    /// - `path`: The path to normalize.
    /// - `cwd`: The absolute current working directory used to anchor relative paths.
    ///
    /// # Errors
    ///
    /// Returns [`Fat32Error::NotFound`] if the path is empty. Returns
    /// [`Fat32Error::InvalidPath`] if `path` contains an embedded null byte or a relative `path` is
    /// anchored to a `cwd` that is not absolute. `..` at the root clamps to the root, per POSIX.
    ///
    /// # References
    ///
    /// - [POSIX Base Definitions, Chapter 4 — Pathname Resolution](https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/V1_chap04.html)
    /// - [POSIX open() — `ENOENT` for empty path](https://pubs.opengroup.org/onlinepubs/9799919799/functions/open.html)
    pub fn normalize_path(&self, path: &str, cwd: &str) -> Result<String, Fat32Error> {
        normalize_path(path, cwd)
    }

    /// Resolves a raw anchored path to a checked FAT-local path.
    ///
    /// The path is anchored once, lexically normalized, matched against the longest mount prefix,
    /// and checked by the FAT path constructor. Successful resolutions are cached by normalized
    /// absolute path; cache hits reconstruct the same checked proof.
    ///
    /// # Parameters
    ///
    /// - `path`: Raw path provenance to consume.
    ///
    /// # Returns
    ///
    /// A checked path relative to the selected FAT mount.
    ///
    /// # Errors
    ///
    /// Returns an anchoring error from [`AnchoredPath`], [`Fat32Error::NotFound`] if no mount
    /// matches, or [`Fat32Error::InvalidPath`] if the VFS produces an invalid FAT-local path.
    pub fn resolve(&mut self, path: AnchoredPath) -> Result<FatResolvedPath, Fat32Error> {
        let absolute: String = path.into_absolute()?;
        let normalized: String = normalize_anchored(&absolute);
        let context: FatResolutionContext = self.resolve_context(normalized)?;
        debug_assert!(context.normalized_absolute.starts_with('/'));
        Ok(context.fat_path)
    }

    /// Resolves a normalized absolute path for a local filesystem operation.
    ///
    /// # Returns
    ///
    /// The identifier of the mount that handles the path, and the checked path relative to that
    /// mount.
    pub(crate) fn resolve_normalized(
        &mut self,
        normalized: &str,
    ) -> Result<(MountId, FatResolvedPath), Fat32Error> {
        let context: FatResolutionContext = self.resolve_context(String::from(normalized))?;
        Ok((context.mount_id, context.fat_path))
    }

    /// Resolves a normalized absolute path through the cache and mount table.
    fn resolve_context(&mut self, normalized: String) -> Result<FatResolutionContext, Fat32Error> {
        if let Some((mount_id, relative)) = self.resolve_cache.get(&normalized) {
            return Ok(FatResolutionContext {
                mount_id,
                normalized_absolute: normalized,
                fat_path: FatResolvedPath::new(relative)?,
            });
        }

        // Compute the mount match before mutating the cache to keep the borrows disjoint.
        let mut resolved: Option<(MountId, String)> = None;
        for entry in self.mounts.iter() {
            if let Some(relative) = entry.mount.matches(&normalized) {
                resolved = Some((entry.id, String::from(relative)));
                break;
            }
        }

        match resolved {
            Some((mount_id, relative)) => {
                let fat_path: FatResolvedPath = FatResolvedPath::new(relative)?;
                self.resolve_cache.insert(
                    normalized.clone(),
                    mount_id,
                    String::from(fat_path.as_str()),
                );
                Ok(FatResolutionContext {
                    mount_id,
                    normalized_absolute: normalized,
                    fat_path,
                })
            },
            None => Err(Fat32Error::NotFound),
        }
    }

    /// Gets a reference to a mount by its position in the mount table.
    ///
    /// Positions change as mounts are added and removed, so an operation on a resolved path looks
    /// its mount up by identifier instead.
    #[inline]
    pub fn get_mount(&self, index: usize) -> Option<&Mount> {
        self.mounts.get(index).map(|entry| &entry.mount)
    }

    /// Gets a mutable reference to a mount by its position in the mount table.
    ///
    /// Positions change as mounts are added and removed, so an operation on a resolved path looks
    /// its mount up by identifier instead.
    #[inline]
    pub fn get_mount_mut(&mut self, index: usize) -> Option<&mut Mount> {
        self.mounts.get_mut(index).map(|entry| &mut entry.mount)
    }

    /// Gets a reference to the mount that has the given identifier.
    ///
    /// # Parameters
    ///
    /// - `id`: The identifier that [`Vfs::add_mount()`] assigned to the mount.
    ///
    /// # Returns
    ///
    /// The mount, or `None` if the mount was removed.
    pub(crate) fn get_mount_by_id(&self, id: MountId) -> Option<&Mount> {
        self.mounts
            .iter()
            .find(|entry| entry.id == id)
            .map(|entry| &entry.mount)
    }

    /// Gets a mutable reference to the mount that has the given identifier.
    ///
    /// # Parameters
    ///
    /// - `id`: The identifier that [`Vfs::add_mount()`] assigned to the mount.
    ///
    /// # Returns
    ///
    /// The mount, or `None` if the mount was removed.
    pub(crate) fn get_mount_by_id_mut(&mut self, id: MountId) -> Option<&mut Mount> {
        self.mounts
            .iter_mut()
            .find(|entry| entry.id == id)
            .map(|entry| &mut entry.mount)
    }

    /// Returns the number of mounts.
    #[inline]
    pub fn mount_count(&self) -> usize {
        self.mounts.len()
    }

    /// Iterates over all mounts.
    pub fn mounts(&self) -> impl Iterator<Item = &Mount> {
        self.mounts.iter().map(|entry| &entry.mount)
    }
}

/// Anchors a path to an absolute working directory without normalizing its components.
pub(crate) fn anchor_path(path: &str, cwd: &str) -> Result<String, Fat32Error> {
    AnchoredPath::validate_raw(path)?;
    if path.starts_with('/') {
        Ok(String::from(path))
    } else if !cwd.starts_with('/') {
        Err(Fat32Error::InvalidPath)
    } else if cwd == "/" {
        Ok(alloc::format!("/{}", path))
    } else {
        Ok(alloc::format!("{}/{}", cwd, path))
    }
}

/// Normalizes a path after anchoring it to an absolute working directory.
pub(crate) fn normalize_path(path: &str, cwd: &str) -> Result<String, Fat32Error> {
    Ok(normalize_anchored(&anchor_path(path, cwd)?))
}

/// Lexically normalizes an anchored absolute path.
///
/// Folding `name/..` keeps the named entry because the local namespace has no symbolic links.
/// Normalization drops trailing separators, so callers that honor them check the anchored path.
pub(crate) fn normalize_anchored(path: &str) -> String {
    ::fs_core::path::normalize_lexically(path)
}

//==================================================================================================
// Trait Implementations
//==================================================================================================

impl Default for Vfs {
    fn default() -> Self {
        Self::new()
    }
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests;
