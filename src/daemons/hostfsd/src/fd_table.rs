// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! File descriptor table for the host filesystem daemon.
//!
//! Maps remote file descriptors (returned to the guest) to host-side file handles.

use crate::{
    mount::MountAccess,
    namespace::MountId,
    sandbox::same_name,
};
use std::{
    collections::HashMap,
    ffi::OsString,
    fs::File,
    io,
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
    /// Whether the descriptor was opened with `O_APPEND`, so that its writes without an offset
    /// append. The host file is not in append mode, so that its positional writes honor their
    /// offset.
    pub append: bool,
    /// Names of the nodes of the mount tree below the directory, which its listings show.
    nodes: Vec<OsString>,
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
    /// The entry, whose listings show no node of the mount tree, and whose writes do not append.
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
            append: false,
            nodes: Vec::new(),
            dir_cache: None,
        }
    }

    /// Makes the writes of the descriptor without an offset append if `append` is set.
    pub fn with_append(mut self, append: bool) -> Self {
        self.append = append;
        self
    }

    /// Makes listings of the directory show `nodes`, the names of the nodes of the mount tree below
    /// it, in place of the host entries that have their names.
    pub fn with_nodes(mut self, nodes: Vec<OsString>) -> Self {
        self.nodes = nodes;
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
    /// rename of the open directory.
    pub fn readdir_at(&mut self, offset: usize) -> Option<&DirCacheEntry> {
        if offset == 0 || self.dir_cache.is_none() {
            let entries: Vec<DirCacheEntry> = self.build_dir_cache();
            self.dir_cache = Some(entries);
        }
        self.dir_cache
            .as_ref()
            .and_then(|entries| entries.get(offset))
    }

    /// Lists the nodes below the directory, then its host entries, without those that the nodes
    /// hide: those that the names of the nodes reach, however the host lists them.
    fn build_dir_cache(&self) -> Vec<DirCacheEntry> {
        let nodes = self.nodes.iter().map(|name| DirCacheEntry {
            name: name.clone(),
            is_dir: true,
            size: 0,
        });
        let (host, hidden): (Vec<(OsString, bool, u64)>, Vec<OsString>) = match &self.file {
            Some(dir) => (
                crate::sandbox::read_dir(dir).unwrap_or_default(),
                crate::sandbox::hidden_names(dir, &self.nodes),
            ),
            None => (Vec::new(), Vec::new()),
        };
        let hidden = |name: &OsString| hidden.iter().any(|node| same_name(node, name));
        nodes
            .chain(
                host.into_iter()
                    .filter(|(name, ..)| !hidden(name))
                    .map(|(name, is_dir, size)| DirCacheEntry { name, is_dir, size }),
            )
            .collect()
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
