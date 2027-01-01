// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! File descriptor table for the host filesystem daemon.
//!
//! Maps remote file descriptors (returned to the guest) to host-side file handles.

use crate::{
    mount::MountAccess,
    namespace::{
        MountId,
        Namespace,
        NodeId,
    },
};
use std::{
    collections::HashMap,
    ffi::OsString,
    fs::File,
    io::{
        self,
        ErrorKind,
    },
};

/// Maximum number of open file descriptors per guest.
const MAX_OPEN_FDS: usize = 256;

/// Manages the mapping between remote FDs (guest-visible) and host file handles.
pub struct FdTable {
    /// Maps remote FD → host File handle.
    entries: HashMap<i32, FdEntry>,
    /// Next remote FD to allocate.
    next_fd: i32,
}

/// An entry in the FD table.
pub struct FdEntry {
    /// The host-side file handle, or `None` for a synthetic directory of the namespace.
    pub file: Option<File>,
    /// Whether this entry is a directory (for readdir operations).
    pub is_dir: bool,
    /// Whether the descriptor is for execution/search rather than data I/O.
    pub execute_only: bool,
    /// Virtual seek position for execute/search descriptors.
    pub execute_position: u64,
    /// The mount that the descriptor was opened in, or `None` for a synthetic directory.
    ///
    /// The mount and its access are recorded when the descriptor is opened and never change, so
    /// descriptors that the guest duplicates or inherits keep them.
    pub mount: Option<MountId>,
    /// The access of the mount of the descriptor; a synthetic directory is read-only.
    pub access: MountAccess,
    /// The node of the mount tree of a synthetic directory, which keeps its name.
    pub node: Option<NodeId>,
    /// Names of the nodes of the mount tree below the directory, which its listings show.
    nodes: Vec<OsString>,
    /// Names of the denied paths in the directory, whose listings show only their names and types.
    denied: Vec<OsString>,
    /// Cached directory entries (rebuilt whenever a listing starts at its first entry).
    dir_cache: Option<Vec<DirCacheEntry>>,
}

/// A cached directory entry for O(1) indexed readdir access.
pub struct DirCacheEntry {
    /// Entry filename.
    pub name: OsString,
    /// Whether this entry is a directory.
    pub is_dir: bool,
    /// File size in bytes.
    pub size: u64,
}

impl FdEntry {
    ///
    /// # Description
    ///
    /// Creates an entry for a descriptor opened in `mount`.
    ///
    /// # Parameters
    ///
    /// - `file`: The host-side file handle, or `None` for a synthetic directory.
    /// - `is_dir`: Whether the descriptor is for a directory.
    /// - `execute_only`: Whether the descriptor is for execution/search rather than data I/O.
    /// - `mount`: The mount that the descriptor was opened in, or `None` for a synthetic directory.
    /// - `access`: The access of that mount.
    ///
    /// # Returns
    ///
    /// The entry, whose listings show no node of the mount tree and treat no host entry as denied.
    ///
    pub fn new(
        file: Option<File>,
        is_dir: bool,
        execute_only: bool,
        mount: Option<MountId>,
        access: MountAccess,
    ) -> Self {
        Self {
            file,
            is_dir,
            execute_only,
            execute_position: 0,
            mount,
            access,
            node: None,
            nodes: Vec::new(),
            denied: Vec::new(),
            dir_cache: None,
        }
    }

    /// Records that the entry is for the synthetic directory at `node` of the mount tree.
    pub fn at_node(mut self, node: NodeId) -> Self {
        self.node = Some(node);
        self
    }

    /// Makes listings of the directory show `nodes`, the names of the nodes of the mount tree below
    /// it, in place of the host entries that have their names.
    pub fn with_nodes(mut self, nodes: Vec<OsString>) -> Self {
        self.nodes = nodes;
        self
    }

    /// Makes listings of the directory show only the names and types of the host entries named
    /// `denied`, the names of the denied paths in it.
    pub fn with_denied(mut self, denied: Vec<OsString>) -> Self {
        self.denied = denied;
        self
    }

    /// Returns the host-side file handle.
    ///
    /// # Errors
    ///
    /// Fails with a read-only file system error for a synthetic directory, which has no handle.
    pub fn host(&self) -> io::Result<&File> {
        self.file
            .as_ref()
            .ok_or_else(|| io::ErrorKind::ReadOnlyFilesystem.into())
    }

    /// Returns the host-side file handle, for I/O.
    ///
    /// # Errors
    ///
    /// Fails with a read-only file system error for a synthetic directory, which has no handle.
    pub fn host_mut(&mut self) -> io::Result<&mut File> {
        self.file
            .as_mut()
            .ok_or_else(|| io::ErrorKind::ReadOnlyFilesystem.into())
    }

    /// Returns the directory entry at the given offset, populating the cache on first access.
    ///
    /// Returns `None` if the offset is past the end of the directory.
    ///
    /// A listing that starts at offset zero (the first one of the descriptor, or one that starts
    /// after the guest rewound the directory) rebuilds the cache, so that it reflects the contents
    /// of the directory when it starts, as POSIX `rewinddir()` requires. Later offsets read the
    /// cache, so they may miss files that are created or deleted outside hostfsd after the listing
    /// started. Every listing reads the directory that the descriptor refers to, so it follows a
    /// rename of the open directory, by the guest or by a host process, even if another directory
    /// takes its old name.
    ///
    /// # Errors
    ///
    /// Fails as the sandbox of the mount of the directory, which `namespace` holds, fails to list
    /// it: with a not-found error if the directory no longer lies in the root of that mount when
    /// the listing starts, because it was removed or a host process moved it out of the root. A
    /// listing that started before then goes on from the cache, which holds only the entries that
    /// it read in the root, as it goes on after other changes to the directory.
    pub fn readdir_at(
        &mut self,
        offset: usize,
        namespace: &Namespace,
    ) -> io::Result<Option<&DirCacheEntry>> {
        if offset == 0 || self.dir_cache.is_none() {
            // A failed listing leaves no cache, so that the next one reads the directory again.
            self.dir_cache = None;
            self.dir_cache = Some(self.build_dir_cache(namespace)?);
        }
        Ok(self
            .dir_cache
            .as_ref()
            .and_then(|entries| entries.get(offset)))
    }

    /// Lists the nodes below the directory, then its host entries, without those that the nodes
    /// hide: those that the names of the nodes reach, however the host lists them.
    fn build_dir_cache(&self, namespace: &Namespace) -> io::Result<Vec<DirCacheEntry>> {
        let nodes = self.nodes.iter().map(|name| DirCacheEntry {
            name: name.clone(),
            is_dir: true,
            size: 0,
        });
        let host: Vec<(OsString, bool, u64)> = match (&self.file, self.mount) {
            (Some(dir), Some(mount)) => {
                namespace
                    .mount(mount)
                    .sandbox()
                    .read_dir(dir, &self.nodes, &self.denied)?
            },
            // A host directory belongs to a mount, whose root it must lie in to be listed.
            (Some(_), None) => return Err(ErrorKind::NotFound.into()),
            (None, _) => Vec::new(),
        };
        Ok(nodes
            .chain(host.into_iter().map(|(name, is_dir, size)| DirCacheEntry {
                name,
                is_dir,
                size,
            }))
            .collect())
    }
}

impl FdTable {
    /// Creates a new empty FD table.
    pub fn new() -> Self {
        Self {
            entries: HashMap::new(),
            next_fd: 1, // Start at 1 (0 is reserved).
        }
    }

    /// Allocates a new remote FD for the given entry.
    ///
    /// Returns the remote FD, or an error if the table is full.
    pub fn alloc(&mut self, entry: FdEntry) -> io::Result<i32> {
        if self.entries.len() >= MAX_OPEN_FDS {
            return Err(io::Error::other("too many open file descriptors"));
        }
        let mut fd: i32 = self.next_fd;
        // Skip FDs that are already in use (handles wrap-around collisions).
        let mut attempts: usize = 0;
        while self.entries.contains_key(&fd) {
            fd = fd.wrapping_add(1);
            if fd <= 0 {
                fd = 1;
            }
            attempts += 1;
            if attempts >= MAX_OPEN_FDS {
                return Err(io::Error::other("too many open file descriptors"));
            }
        }
        self.next_fd = fd.wrapping_add(1);
        if self.next_fd <= 0 {
            self.next_fd = 1;
        }
        self.entries.insert(fd, entry);
        Ok(fd)
    }

    /// Retrieves a mutable reference to the file entry for the given remote FD.
    pub fn get_mut(&mut self, fd: i32) -> Option<&mut FdEntry> {
        self.entries.get_mut(&fd)
    }

    /// Retrieves a reference to the file entry for the given remote FD.
    pub fn get(&self, fd: i32) -> Option<&FdEntry> {
        self.entries.get(&fd)
    }

    /// Closes and removes the entry for the given remote FD.
    ///
    /// Returns `true` if the FD was valid and was removed.
    pub fn close(&mut self, fd: i32) -> bool {
        self.entries.remove(&fd).is_some()
    }

    /// Returns the number of open remote FDs.
    pub fn count(&self) -> usize {
        self.entries.len()
    }

    /// Invalidates all cached directory listings.
    ///
    /// Must be called after any operation that mutates the directory tree
    /// (mkdir, rmdir, unlink, rename) so that subsequent readdir calls
    /// return up-to-date results.
    pub fn invalidate_dir_caches(&mut self) {
        for entry in self.entries.values_mut() {
            entry.dir_cache = None;
        }
    }
}
