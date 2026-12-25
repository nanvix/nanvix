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
    mount::MountId,
    path::AnchoredPath,
};
use ::alloc::{
    string::String,
    vec::Vec,
};
use ::fat32::{
    Fat32Error,
    FatNode,
};
use ::sysapi::fcntl::atflags::AT_FDCWD;

//==================================================================================================
// Structures
//==================================================================================================

/// Handle for an open directory.
///
/// Stores the resolved path and lazily-loaded directory entries.
/// Entries are loaded on the first `getdents()` call and returned
/// in subsequent calls via an internal cursor. Rewinding the handle
/// drops them, so that the next call loads them again.
pub struct DirectoryHandle {
    /// Absolute path of the directory in the VFS.
    path: String,
    /// The mount that the directory is opened from, if a mount serves it.
    mount_id: Option<MountId>,
    /// The node of the directory in its mount, if a mount serves it.
    node: Option<FatNode>,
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
            mount_id: None,
            node: None,
            entries: None,
            cursor: 0,
        }
    }

    /// Records the mount that the directory is opened from.
    ///
    /// # Parameters
    ///
    /// - `mount_id`: The mount that serves the directory.
    ///
    /// # Returns
    ///
    /// The handle, which now knows its mount.
    pub(crate) fn on_mount(mut self, mount_id: MountId) -> Self {
        self.mount_id = Some(mount_id);
        self
    }

    /// Returns the mount that the directory is opened from, or `None` for a directory of devfs.
    pub(crate) fn mount_id(&self) -> Option<MountId> {
        self.mount_id
    }

    /// Records the node of the directory in the mount that it is opened from.
    ///
    /// # Parameters
    ///
    /// - `node`: The node of the directory, which follows it whatever becomes of its path.
    ///
    /// # Returns
    ///
    /// The handle, which now knows its node.
    pub(crate) fn with_node(mut self, node: FatNode) -> Self {
        self.node = Some(node);
        self
    }

    /// Returns the node of the directory in the mount that it is opened from, if it is known.
    pub(crate) fn node(&self) -> Option<FatNode> {
        self.node
    }

    /// Returns the absolute path of this directory.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Rewinds the handle to the first entry of the directory.
    ///
    /// Drops the cached entries, so that the next read lists the directory
    /// again and reflects its current contents, as a new open would. Like
    /// the first read and the other operations on a directory descriptor,
    /// that read resolves the path stored at open time, so it does not follow
    /// a rename of the open directory.
    pub fn rewind(&mut self) {
        self.entries = None;
        self.cursor = 0;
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
}
