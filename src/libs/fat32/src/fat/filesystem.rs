// Copyright (c) The Maintainers of Nanvix.
// Licensed under the MIT license.

//! High-level FAT filesystem wrapper.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    error::Fat32Error,
    fat::{
        epoch::Epoch,
        file::FatFile,
        image::Image,
        node::NodeIndex,
        readonly_file::ReadOnlyFatFile,
        timestamp::{
            is_representable,
            now_secs,
        },
        tree::{
            Cursor,
            Listing,
            NodeStat,
            Tree,
        },
        volume::Volume,
    },
    FatResolvedPath,
};
use ::alloc::boxed::Box;
use ::core::fmt;

//==================================================================================================
// Structures
//==================================================================================================

/// High-level FAT filesystem wrapper.
///
/// Reads and writes a FAT image in place, in either a read-write or a read-only memory region, and
/// returns [`Fat32Error`] on failure.
///
/// # Description
///
/// This is the FAT backend for the VFS. Given a pointer to a memory region
/// containing a FAT image, this type allows reading and writing files.
///
/// # Files and Directories
///
/// The filesystem gives each file and directory that it looks up a node, which keeps the directory
/// entry of the file, and whose number identifies the file for as long as it exists, see
/// [`FatStat::ino`]. Renaming a file moves its node along with its entry, so the files that are
/// open keep reading and writing the right file. A file that is removed while it is open keeps its
/// data until the last of its handles is dropped.
///
/// # Times of Directories
///
/// Creating, removing and renaming an entry sets the modification time of its directory, and that
/// of both directories if the entry moves between two. The root directory has no directory entry to
/// hold its times, so the filesystem keeps them in memory, and they start at the FAT epoch every
/// time that it is opened.
pub struct Fat {
    /// Files and directories of the filesystem, on the heap, like the epoch: the files that are
    /// opened from the filesystem borrow both, which stay where they are when the filesystem moves.
    tree: Box<Tree>,
    /// Modification epoch, shared with the files opened from this filesystem.
    epoch: Box<Epoch>,
}

// SAFETY: Fat is only accessed through the VFS Mutex, which ensures
// exclusive access. The image that it reads and writes is memory managed
// by the state module.
unsafe impl Send for Fat {}

//==================================================================================================
// Implementations
//==================================================================================================

impl Fat {
    /// Returns `true` if this filesystem is backed by read-only storage.
    ///
    /// # Description
    ///
    /// A read-only filesystem rejects every modification, and its files can be opened with
    /// [`Fat::open_readonly()`], which only a read-only filesystem supports.
    #[inline]
    #[must_use]
    pub fn is_readonly(&self) -> bool {
        !self.tree.volume().image().is_writable()
    }

    /// Opens an existing FAT filesystem from a memory region.
    ///
    /// # Parameters
    ///
    /// - `ptr`: Pointer to the start of the FAT image in memory.
    /// - `size`: Size of the memory region in bytes.
    ///
    /// # Returns
    ///
    /// A new [`Fat`] instance, or an error.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::InvalidArgument`] if `ptr` is null or `size` is zero.
    /// - [`Fat32Error::IoError`] if the FAT image is invalid or corrupted.
    ///
    /// # Safety
    ///
    /// The caller must ensure the memory region is valid, properly aligned,
    /// and remains valid for the lifetime of this [`Fat`].
    ///
    /// The caller must also ensure that nothing else modifies the memory region for the lifetime
    /// of this [`Fat`], such as another [`Fat`] over the same region, because this [`Fat`] keeps
    /// the directory entries of the files that it looked up in memory, and because
    /// [`Fat::epoch()`] only tracks the modifications that are made through this [`Fat`] and the
    /// files that are opened from it.
    pub unsafe fn from_memory(ptr: *mut u8, size: usize) -> Result<Self, Fat32Error> {
        // SAFETY: Caller guarantees memory region validity.
        let image: Image = unsafe { Image::new(ptr, size, true)? };
        Self::new(image)
    }

    /// Opens an existing FAT filesystem from a read-only memory region.
    ///
    /// The filesystem never writes to the memory region, and rejects every modification with
    /// [`Fat32Error::ReadOnly`]. It reads its files in place, see [`Fat::open_readonly()`].
    ///
    /// # Parameters
    ///
    /// - `ptr`: Immutable pointer to the start of the FAT image in memory.
    /// - `size`: Size of the memory region in bytes.
    ///
    /// # Returns
    ///
    /// A new [`Fat`] instance backed by read-only storage, or an error.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::InvalidArgument`] if `ptr` is null or `size` is zero.
    /// - [`Fat32Error::IoError`] if the FAT image is invalid or corrupted.
    ///
    /// # Safety
    ///
    /// The caller must ensure the memory region is valid, properly aligned,
    /// and remains valid for the lifetime of this [`Fat`].
    ///
    /// The caller must also ensure that nothing modifies the memory region for the lifetime of
    /// this [`Fat`], because [`Fat::epoch()`] never changes for a read-only filesystem.
    pub unsafe fn from_memory_readonly(ptr: *const u8, size: usize) -> Result<Self, Fat32Error> {
        // SAFETY: Caller guarantees memory region validity, and a read-only image never writes to
        // the region, so the pointer need not allow writes.
        let image: Image = unsafe { Image::new(ptr.cast_mut(), size, false)? };
        Self::new(image)
    }

    /// Opens the filesystem that an image holds.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::IoError`] if the FAT image is invalid or corrupted.
    fn new(image: Image) -> Result<Self, Fat32Error> {
        let volume: Volume = Volume::new(image)?;
        Ok(Self {
            tree: Box::new(Tree::new(volume, now_secs)),
            epoch: Box::new(Epoch::new()),
        })
    }

    /// Returns the modification epoch of this filesystem.
    ///
    /// # Description
    ///
    /// The epoch changes whenever the filesystem is, or is about to be, modified through this
    /// [`Fat`] or through any [`FatFile`] opened from it, and it never changes for a read-only
    /// filesystem. A caller that caches the result of a read-only query, such as [`Fat::stat()`]
    /// or [`Fat::file_raw_region()`], can record the epoch along with the result, and trust the
    /// result for as long as the epoch stays the same.
    ///
    /// The epoch may also change without the filesystem having changed, for example when an
    /// operation fails after it has started.
    ///
    /// Modifications that are made to the memory region by other means are not tracked, see the
    /// safety requirements of [`Fat::from_memory()`].
    ///
    /// # Returns
    ///
    /// The current epoch. Only whether two epochs of the same filesystem are equal is meaningful.
    #[inline]
    #[must_use]
    pub fn epoch(&self) -> u64 {
        self.epoch.get()
    }

    /// Gets the statistics of this filesystem.
    ///
    /// # Description
    ///
    /// The free clusters are counted in the allocation table the first time that they are asked
    /// for, and the filesystem keeps their number up to date as clusters are allocated and freed,
    /// so the next calls do not count them again.
    ///
    /// # Returns
    ///
    /// The size of a cluster, and the numbers of clusters and of free clusters.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::IoError`] if the allocation table cannot be read.
    pub fn stats(&self) -> Result<FatStats, Fat32Error> {
        let volume: &Volume = self.tree.volume();
        Ok(FatStats {
            cluster_size: volume.boot().cluster_size(),
            total_clusters: volume.boot().cluster_count(),
            free_clusters: volume.free_clusters()?,
        })
    }

    /// Opens a file with the specified mode.
    ///
    /// # Parameters
    ///
    /// - `path`: Path relative to the FAT root (e.g., "subdir/file.txt").
    /// - `read`: Open for reading.
    /// - `write`: Open for writing.
    /// - `create`: Create file if it doesn't exist.
    /// - `truncate`: Truncate file to zero length.
    ///
    /// # Returns
    ///
    /// A new [`FatFile`] handle, or an error.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::NotFound`] if file doesn't exist and `create` is false.
    /// - [`Fat32Error::InvalidPath`] if path refers to a directory.
    /// - [`Fat32Error::NotADirectory`] if a component of the path other than the last is a file.
    pub fn open(
        &self,
        path: &FatResolvedPath,
        read: bool,
        write: bool,
        create: bool,
        truncate: bool,
    ) -> Result<FatFile<'_>, Fat32Error> {
        let path: &str = path.as_str();
        // Reject mutating open modes on a read-only filesystem.
        if self.is_readonly() && (write || create || truncate) {
            return Err(Fat32Error::ReadOnly);
        }
        let node: NodeIndex = match self.file(path) {
            Ok(node) => {
                if truncate && (create || write) {
                    self.epoch.advance();
                    self.tree.set_len(node, 0, &mut Cursor::default())?;
                }
                node
            },
            Err(Fat32Error::NotFound) if create => self.create(path, false)?,
            Err(error) => return Err(error),
        };
        FatFile::open(&self.tree, node, read, write, &self.epoch)
    }

    /// Opens an existing file of a read-only filesystem for reading.
    ///
    /// # Description
    ///
    /// Unlike [`Fat::open()`], this returns a [`ReadOnlyFatFile`], which can only read and which
    /// does not check what it was opened for. A file of a read-only filesystem can never be
    /// written, so the reads of that file need not pay for the checks of a file that might be.
    ///
    /// # Parameters
    ///
    /// - `path`: Path relative to the FAT root (e.g., "subdir/file.txt").
    ///
    /// # Returns
    ///
    /// A new [`ReadOnlyFatFile`] handle, or an error.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::NotSupported`] if this filesystem is not read-only, see
    ///   [`Fat::is_readonly()`].
    /// - [`Fat32Error::NotFound`] if the file doesn't exist.
    /// - [`Fat32Error::InvalidPath`] if the path refers to a directory.
    pub fn open_readonly(&self, path: &FatResolvedPath) -> Result<ReadOnlyFatFile<'_>, Fat32Error> {
        if !self.is_readonly() {
            return Err(Fat32Error::NotSupported);
        }
        let node: NodeIndex = self.file(path.as_str())?;
        Ok(ReadOnlyFatFile::new(&self.tree, node))
    }

    /// Creates a new file, failing if it already exists.
    ///
    /// Implements `O_CREAT | O_EXCL` semantics.
    ///
    /// # Parameters
    ///
    /// - `path`: Path relative to the FAT root.
    /// - `read`: Whether the file handle should allow reading.
    /// - `write`: Whether the file handle should allow writing.
    ///
    /// # Returns
    ///
    /// A new [`FatFile`] handle, or an error.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::AlreadyExists`] if a file or directory already exists at the path.
    /// - [`Fat32Error::NotFound`] if parent directory doesn't exist.
    /// - [`Fat32Error::InvalidPath`] if no directory entry can have the name of the file.
    pub fn create_new(
        &self,
        path: &FatResolvedPath,
        read: bool,
        write: bool,
    ) -> Result<FatFile<'_>, Fat32Error> {
        if self.is_readonly() {
            return Err(Fat32Error::ReadOnly);
        }
        let node: NodeIndex = self.create(path.as_str(), false)?;
        FatFile::open(&self.tree, node, read, write, &self.epoch)
    }

    /// Sets access and/or modification times on a file or directory.
    ///
    /// `None` leaves that timestamp unchanged (POSIX `UTIME_OMIT`). Times are
    /// Unix seconds. FAT stores access as a date only, so sub-day access
    /// precision is dropped, and modification at a 2-second resolution. The
    /// root directory has no directory entry, so it keeps its times in memory
    /// only.
    ///
    /// # Errors
    ///
    /// POSIX requires `EINVAL` for timestamps unsupported by the filesystem:
    /// <https://pubs.opengroup.org/onlinepubs/9799919799/functions/utimensat.html>.
    ///
    /// - [`Fat32Error::InvalidArgument`] if a timestamp is outside the FAT range.
    /// - [`Fat32Error::ReadOnly`] if the mount is read-only.
    /// - [`Fat32Error::NotFound`] if the path does not exist.
    pub fn set_times(
        &self,
        path: &FatResolvedPath,
        atime: Option<i64>,
        mtime: Option<i64>,
    ) -> Result<(), Fat32Error> {
        if atime.is_none() && mtime.is_none() {
            return Ok(());
        }
        if atime
            .into_iter()
            .chain(mtime)
            .any(|secs: i64| !is_representable(secs))
        {
            return Err(Fat32Error::InvalidArgument);
        }
        if self.is_readonly() {
            return Err(Fat32Error::ReadOnly);
        }
        let node: NodeIndex = self.tree.lookup(path.as_str())?;
        self.epoch.advance();
        self.tree.set_times(node, atime, mtime)
    }

    /// Gets file/directory metadata.
    ///
    /// # Parameters
    ///
    /// - `path`: Checked path relative to the FAT root.
    ///
    /// # Returns
    ///
    /// File metadata, or an error. The root directory has no directory entry, so it reports the
    /// FAT epoch as its times until they are set, or its entries change.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::NotFound`] if path doesn't exist.
    /// - [`Fat32Error::NotADirectory`] if a component of the path other than the last is a file.
    pub fn stat(&self, path: &FatResolvedPath) -> Result<FatStat, Fat32Error> {
        let node: NodeIndex = self.tree.lookup(path.as_str())?;
        fat_stat(&self.tree, node)
    }

    /// Looks up the node of a file or a directory, which identifies it for as long as it exists.
    ///
    /// # Parameters
    ///
    /// - `path`: Checked path relative to the FAT root.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::NotFound`] if path doesn't exist.
    /// - [`Fat32Error::NotADirectory`] if a component of the path other than the last is a file.
    pub fn node(&self, path: &FatResolvedPath) -> Result<FatNode, Fat32Error> {
        let index: NodeIndex = self.tree.lookup(path.as_str())?;
        Ok(FatNode {
            index,
            number: self.tree.stat(index)?.number,
        })
    }

    /// Gets the metadata of a file or a directory from its node, whatever has become of its path.
    ///
    /// # Parameters
    ///
    /// - `node`: Node of the file or the directory, see [`Fat::node()`].
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::NotFound`] if the file or the directory no longer exists.
    pub fn stat_node(&self, node: FatNode) -> Result<FatStat, Fat32Error> {
        match fat_stat(&self.tree, node.index) {
            Ok(stat) if stat.ino == node.number => Ok(stat),
            _ => Err(Fat32Error::NotFound),
        }
    }

    /// Returns the canonical spelling of `path`, in which each component that names an entry is
    /// spelled as the long name of the entry, or as its short name if it has none.
    ///
    /// FAT compares names regardless of the case of ASCII letters, and an entry that has a long name
    /// is also known by its short (8.3) name, which may differ from the long name other than in
    /// case: `LONGFI~1.TXT` for `Long File Name.txt`, or `FOO` for `foo.`. The paths that name an
    /// entry in these ways have one canonical spelling, up to the case of ASCII letters. The
    /// component that names no entry, if any, and those that follow it keep their spelling.
    ///
    /// # Parameters
    ///
    /// - `path`: Checked path relative to the FAT root.
    ///
    /// # Returns
    ///
    /// The canonical path, relative to the FAT root.
    pub fn canonical_path(&self, path: &FatResolvedPath) -> alloc::string::String {
        self.tree.canonical_path(path.as_str())
    }

    /// Returns a pointer and size for zero-copy access to a file's data.
    ///
    /// If the file's clusters are stored contiguously in the FAT image,
    /// returns `Some((data_ptr, file_size))` where `data_ptr` points directly
    /// into the in-memory FAT image. Returns `None` if the file is empty,
    /// not found, or its clusters are not contiguous.
    ///
    /// # Parameters
    ///
    /// - `path`: Path relative to the FAT root.
    pub fn file_raw_region(&self, path: &FatResolvedPath) -> Option<(*const u8, usize)> {
        let node: NodeIndex = self.tree.lookup(path.as_str()).ok()?;
        self.tree.raw_region(node).ok().flatten()
    }

    /// Reads directory contents.
    ///
    /// # Parameters
    ///
    /// - `path`: Path to the directory.
    ///
    /// # Returns
    ///
    /// A vector of directory entries (excluding `.` and `..`).
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::NotFound`] if directory doesn't exist.
    /// - [`Fat32Error::NotADirectory`] if path is a file.
    pub fn read_dir(
        &self,
        path: &FatResolvedPath,
    ) -> Result<alloc::vec::Vec<FatDirEntry>, Fat32Error> {
        let node: NodeIndex = self.tree.lookup(path.as_str())?;
        let listings: alloc::vec::Vec<Listing> = self.tree.read_dir(node)?;
        Ok(listings
            .into_iter()
            .map(|listing: Listing| FatDirEntry {
                name: listing.name,
                is_dir: listing.stat.is_dir,
                size: listing.stat.size,
                ino: listing.stat.number,
            })
            .collect())
    }

    /// Returns `true` if any proper ancestor of `path` exists but is not a
    /// directory, which makes the path name nothing, as POSIX `ENOTDIR`
    /// tells. Walks from the immediate parent up to the root, stopping at
    /// the first existing non-directory.
    pub fn has_non_directory_ancestor(&self, path: &FatResolvedPath) -> bool {
        let path: &str = path.as_str();
        let mut end: usize = path.len();
        while let Some(slash) = path[..end].rfind('/') {
            let prefix: FatResolvedPath =
                match FatResolvedPath::new(alloc::string::String::from(&path[..slash])) {
                    Ok(prefix) => prefix,
                    Err(_) => return false,
                };
            if let Ok(stat) = self.stat(&prefix) {
                if !stat.is_dir {
                    return true;
                }
            }
            end = slash;
        }
        false
    }

    /// Creates a directory.
    ///
    /// # Parameters
    ///
    /// - `path`: Path for the new directory.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::AlreadyExists`] if a file or directory already exists at the path.
    /// - [`Fat32Error::NotFound`] if parent directory doesn't exist.
    /// - [`Fat32Error::NotADirectory`] if the parent is a file.
    /// - [`Fat32Error::InvalidPath`] if no directory entry can have the name of the directory.
    pub fn mkdir(&self, path: &FatResolvedPath) -> Result<(), Fat32Error> {
        let path: &str = path.as_str();
        // An empty path names the root, which always exists.
        if path.is_empty() {
            return Err(Fat32Error::NotFound);
        }
        if self.is_readonly() {
            return Err(Fat32Error::ReadOnly);
        }
        self.create(path, true)?;
        Ok(())
    }

    /// Removes an empty directory.
    ///
    /// # Parameters
    ///
    /// - `path`: Path to the directory to remove.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::NotFound`] if directory doesn't exist.
    /// - [`Fat32Error::NotEmpty`] if directory is not empty.
    /// - [`Fat32Error::NotADirectory`] if path is a file.
    pub fn rmdir(&self, path: &FatResolvedPath) -> Result<(), Fat32Error> {
        let path: &str = path.as_str();
        // An empty path names the root, which cannot be removed.
        if path.is_empty() {
            return Err(Fat32Error::NotFound);
        }
        if self.is_readonly() {
            return Err(Fat32Error::ReadOnly);
        }
        let (parent, name): (&str, &str) = split(path);
        let parent: NodeIndex = self.directory(parent)?;
        self.epoch.advance();
        self.tree.rmdir(parent, name)
    }

    /// Deletes a file.
    ///
    /// A file that is open keeps its data until the last of its handles is dropped.
    ///
    /// # Parameters
    ///
    /// - `path`: Path to the file to delete.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::NotFound`] if file doesn't exist.
    /// - [`Fat32Error::NotAFile`] if path is a directory.
    pub fn unlink(&self, path: &FatResolvedPath) -> Result<(), Fat32Error> {
        let path: &str = path.as_str();
        // An empty path names the root, which is not a file.
        if path.is_empty() {
            return Err(Fat32Error::NotFound);
        }
        if self.is_readonly() {
            return Err(Fat32Error::ReadOnly);
        }
        let (parent, name): (&str, &str) = split(path);
        let parent: NodeIndex = self.directory(parent)?;
        self.epoch.advance();
        self.tree.unlink(parent, name)
    }

    /// Renames/moves a file or directory.
    ///
    /// The file or directory keeps its node, so the files that are open keep reading and writing
    /// it, and it keeps its number.
    ///
    /// # Parameters
    ///
    /// - `old_path`: Current path of the file or directory.
    /// - `new_path`: New path for the file or directory.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::NotFound`] if source doesn't exist.
    /// - [`Fat32Error::AlreadyExists`] if destination already exists.
    /// - [`Fat32Error::InvalidPath`] if no directory entry can have the last component of
    ///   `new_path` as its name.
    /// - [`Fat32Error::InvalidArgument`] if a directory would move into itself or below.
    pub fn rename(
        &self,
        old_path: &FatResolvedPath,
        new_path: &FatResolvedPath,
    ) -> Result<(), Fat32Error> {
        let old_path: &str = old_path.as_str();
        let new_path: &str = new_path.as_str();
        // An empty path names the root, which cannot be renamed or replaced.
        if old_path.is_empty() || new_path.is_empty() {
            return Err(Fat32Error::NotFound);
        }
        if self.is_readonly() {
            return Err(Fat32Error::ReadOnly);
        }
        // Report a missing source, or a missing destination directory, before a name that no entry
        // can have.
        self.tree.lookup(old_path)?;
        let (old_parent, old_name): (&str, &str) = split(old_path);
        let (new_parent, new_name): (&str, &str) = split(new_path);
        let old_parent: NodeIndex = self.directory(old_parent)?;
        let new_parent: NodeIndex = self.directory(new_parent)?;
        self.epoch.advance();
        self.tree.rename(old_parent, old_name, new_parent, new_name)
    }

    /// Creates a file or a directory.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::NotFound`] if the parent directory does not exist.
    /// - [`Fat32Error::NotADirectory`] if the parent is a file.
    /// - Any error that [`Tree::create()`] returns.
    fn create(&self, path: &str, directory: bool) -> Result<NodeIndex, Fat32Error> {
        let (parent, name): (&str, &str) = split(path);
        let parent: NodeIndex = self.directory(parent)?;
        self.epoch.advance();
        self.tree.create(parent, name, directory)
    }

    /// Looks a directory up.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::NotADirectory`] if the path names a file.
    /// - Any error that [`Tree::lookup()`] returns.
    fn directory(&self, path: &str) -> Result<NodeIndex, Fat32Error> {
        let node: NodeIndex = self.tree.lookup(path)?;
        if !self.tree.stat(node)?.is_dir {
            return Err(Fat32Error::NotADirectory);
        }
        Ok(node)
    }

    /// Looks a file up.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::InvalidPath`] if the path names a directory.
    /// - Any error that [`Tree::lookup()`] returns.
    fn file(&self, path: &str) -> Result<NodeIndex, Fat32Error> {
        let node: NodeIndex = self.tree.lookup(path)?;
        if self.tree.stat(node)?.is_dir {
            return Err(Fat32Error::InvalidPath);
        }
        Ok(node)
    }
}
//==================================================================================================
// Trait Implementations
//==================================================================================================

impl fmt::Debug for Fat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Fat").finish_non_exhaustive()
    }
}

//==================================================================================================
// Supporting Types
//==================================================================================================

/// File metadata from a FAT filesystem.
///
/// Returned by [`Fat::stat()`] to describe a file or directory.
#[derive(Debug, Clone, Copy)]
pub struct FatStat {
    /// File size in bytes (0 for directories).
    pub size: u64,
    /// True if this is a directory.
    pub is_dir: bool,
    /// Last access time (Unix seconds). FAT stores this date-only.
    pub atime: i64,
    /// Last modification time (Unix seconds). FAT stores this at a 2-second resolution.
    pub mtime: i64,
    /// Last status change time (Unix seconds). FAT stores none, so this is the same as `mtime`.
    pub ctime: i64,
    /// Number of directory entries that the entry spans: one for its short name, and one for each
    /// 13 characters of its long name, if it has one (0 for the root).
    pub entries: usize,
    /// Number of the file, which no other file of the filesystem has while the file exists, and
    /// which the file keeps when it is renamed.
    pub ino: u64,
}

/// Directory entry from a FAT filesystem.
///
/// Returned by [`Fat::read_dir()`] for each file or subdirectory.
/// Does not include `.` or `..` pseudo-entries.
#[derive(Debug, Clone)]
pub struct FatDirEntry {
    /// Entry name (filename only, not full path).
    pub name: alloc::string::String,
    /// True if this is a directory.
    pub is_dir: bool,
    /// Size in bytes (0 for directories).
    pub size: u64,
    /// Number of the file, see [`FatStat::ino`].
    pub ino: u64,
}

/// Node of a file or a directory, which identifies it for as long as it exists, whatever becomes
/// of its path.
///
/// Returned by [`Fat::node()`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FatNode {
    /// Index of the node in the tree.
    index: NodeIndex,
    /// Number of the node, which tells it apart from a node that takes its index once it is gone.
    number: u64,
}

impl FatNode {
    /// Returns the number of the file or the directory, see [`FatStat::ino`].
    #[must_use]
    pub fn number(&self) -> u64 {
        self.number
    }
}

/// Statistics of a FAT filesystem.
///
/// Returned by [`Fat::stats()`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FatStats {
    /// Size of a cluster in bytes.
    pub cluster_size: u32,
    /// Number of clusters that can hold data.
    pub total_clusters: u32,
    /// Number of free clusters.
    pub free_clusters: u32,
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Returns the metadata of the file of a node.
///
/// FAT keeps no time of the last status change, so the time of the last modification stands for it.
/// The time of creation does not: it never changes, and as it alone keeps odd seconds, a file that
/// is created and written in one would report that its status changed after it was modified.
pub(super) fn fat_stat(tree: &Tree, node: NodeIndex) -> Result<FatStat, Fat32Error> {
    let stat: NodeStat = tree.stat(node)?;
    Ok(FatStat {
        size: stat.size,
        is_dir: stat.is_dir,
        atime: stat.accessed,
        mtime: stat.modified,
        ctime: stat.modified,
        entries: tree.slots(node)? as usize,
        ino: stat.number,
    })
}

/// Splits a path into the path of its parent directory and its last component.
fn split(path: &str) -> (&str, &str) {
    path.rsplit_once('/').unwrap_or(("", path))
}
//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(all(test, feature = "std"))]
#[allow(clippy::expect_used)]
mod tests;

//==================================================================================================
// Unit Tests (Read-Only)
//==================================================================================================

#[cfg(all(test, feature = "std"))]
#[allow(clippy::expect_used)]
mod readonly_tests;
