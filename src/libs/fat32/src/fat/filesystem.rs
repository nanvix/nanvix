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
        error::map_fatfs_error,
        file::{
            FatFile,
            IntoFileInner,
        },
        image::Image,
        name::is_entry_name,
        node::NodeIndex,
        readonly_file::ReadOnlyFatFile,
        storage::RawMemoryStorage,
        time::{
            is_fat_timestamp,
            now_secs,
            unix_to_datetime,
            NanvixTimeProvider,
        },
        tree::{
            Listing,
            NodeStat,
            Tree,
        },
        volume::Volume,
        InternalFatFs,
    },
    FatResolvedPath,
};
use ::alloc::boxed::Box;
use ::core::fmt;
use ::fatfs::Write;

//==================================================================================================
// Internal Enum
//==================================================================================================

/// Internal filesystem backend that wraps either a read-write or read-only storage.
enum FatInner {
    /// Read-write filesystem backed by [`RawMemoryStorage`].
    ReadWrite(InternalFatFs),
    /// Read-only filesystem, which the native FAT implementation reads in place.
    ReadOnly(Box<Tree>),
}

/// Runs a closure on the `fatfs::FileSystem` of a read-write filesystem, or returns
/// [`Fat32Error::ReadOnly`] from the calling function on a read-only filesystem.
macro_rules! read_write {
    ($self:expr, |$fs:ident| $body:expr) => {
        match &$self.inner {
            FatInner::ReadWrite($fs) => $body,
            FatInner::ReadOnly(_) => return Err(Fat32Error::ReadOnly),
        }
    };
}

//==================================================================================================
// Structures
//==================================================================================================

/// High-level FAT filesystem wrapper.
///
/// Wraps a `fatfs::FileSystem` over [`RawMemoryStorage`] (read-write), or reads a read-only image in
/// place with the native FAT implementation, and provides a clean API that returns [`Fat32Error`]
/// instead of fatfs error types. The native FAT implementation also answers the queries of a
/// read-write filesystem: metadata, listings, canonical paths and the data that can be read in
/// place.
///
/// # Description
///
/// This is the FAT backend for the VFS. Given a pointer to a memory region
/// containing a FAT image, this type allows reading and writing files.
pub struct Fat {
    /// The underlying fatfs FileSystem.
    inner: FatInner,
    /// Base pointer to the FAT image in memory.
    base_ptr: *const u8,
    /// Size of the FAT image in bytes.
    size: usize,
    /// Modification epoch, shared with the files opened from this filesystem.
    epoch: Epoch,
}

// SAFETY: Fat is only accessed through the VFS Mutex, which ensures
// exclusive access. The raw pointer represents memory managed by the
// state module and is only used for zero-copy reads.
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
        matches!(self.inner, FatInner::ReadOnly(_))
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
    /// of this [`Fat`], such as another [`Fat`] over the same region, because
    /// [`Fat::epoch()`] only tracks the modifications that are made through this [`Fat`] and the
    /// files that are opened from it.
    pub unsafe fn from_memory(ptr: *mut u8, size: usize) -> Result<Self, Fat32Error> {
        // SAFETY: Caller guarantees memory region validity.
        let storage: RawMemoryStorage = unsafe { RawMemoryStorage::new(ptr, size)? };
        let options = ::fatfs::FsOptions::new().time_provider(NanvixTimeProvider);
        let fs: InternalFatFs =
            ::fatfs::FileSystem::new(storage, options).map_err(map_fatfs_error)?;
        Ok(Self {
            inner: FatInner::ReadWrite(fs),
            base_ptr: ptr as *const u8,
            size,
            epoch: Epoch::new(),
        })
    }

    /// Opens an existing FAT filesystem from a read-only memory region.
    ///
    /// The native FAT implementation reads the image in place, and never writes to it. Write
    /// operations through the returned [`Fat`] will fail at runtime.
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
        let tree: Tree = Tree::new(Volume::new(image)?, now_secs);
        Ok(Self {
            inner: FatInner::ReadOnly(Box::new(tree)),
            base_ptr: ptr,
            size,
            epoch: Epoch::new(),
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
    /// The number of free clusters of a FAT32 filesystem is read from its FS Information Sector. A
    /// FAT12 or FAT16 filesystem has none, so its free clusters are counted in its allocation table
    /// the first time that they are asked for. Either way, the filesystem keeps the number up to
    /// date as clusters are allocated and freed, so the next calls do not count them again.
    ///
    /// # Returns
    ///
    /// The size of a cluster, and the numbers of clusters and of free clusters.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::IoError`] if the allocation table cannot be read.
    pub fn stats(&self) -> Result<FatStats, Fat32Error> {
        if let FatInner::ReadOnly(tree) = &self.inner {
            let volume: &Volume = tree.volume();
            return Ok(FatStats {
                cluster_size: volume.boot().cluster_size(),
                total_clusters: volume.boot().cluster_count(),
                free_clusters: volume.free_clusters()?,
            });
        }
        read_write!(self, |fs| {
            let stats: ::fatfs::FileSystemStats = fs.stats().map_err(map_fatfs_error)?;
            Ok(FatStats {
                cluster_size: stats.cluster_size(),
                total_clusters: stats.total_clusters(),
                free_clusters: stats.free_clusters(),
            })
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
    /// - [`Fat32Error::IoError`] if path refers to a directory.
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
        if let FatInner::ReadOnly(tree) = &self.inner {
            let file: ReadOnlyFatFile<'_> = ReadOnlyFatFile::new(tree, file_node(tree, path)?);
            return Ok(FatFile::new(file.into_file_inner(), read, write, &self.epoch));
        }
        read_write!(self, |fs| {
            let root = fs.root_dir();

            // fatfs writes the directory entry of a file back only when the file is flushed or
            // dropped. Write a truncation back right away, like `FatFile::truncate()` does, so
            // that it is visible before anything is written to the truncated file.
            if create {
                match root.open_file(path) {
                    Ok(mut file) => {
                        if truncate {
                            self.epoch.advance();
                            file.truncate().map_err(map_fatfs_error)?;
                            Write::flush(&mut file).map_err(map_fatfs_error)?;
                        }
                        Ok(FatFile::new(file.into_file_inner(), read, write, &self.epoch))
                    },
                    Err(::fatfs::Error::NotFound) => {
                        self.epoch.advance();
                        let file = root.create_file(path).map_err(map_fatfs_error)?;
                        Ok(FatFile::new(file.into_file_inner(), read, write, &self.epoch))
                    },
                    Err(e) => Err(map_fatfs_error(e)),
                }
            } else {
                let mut file = root.open_file(path).map_err(map_fatfs_error)?;
                if truncate && write {
                    self.epoch.advance();
                    file.truncate().map_err(map_fatfs_error)?;
                    Write::flush(&mut file).map_err(map_fatfs_error)?;
                }
                Ok(FatFile::new(file.into_file_inner(), read, write, &self.epoch))
            }
        })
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
        match &self.inner {
            FatInner::ReadOnly(tree) => {
                Ok(ReadOnlyFatFile::new(tree, file_node(tree, path.as_str())?))
            },
            FatInner::ReadWrite(_) => Err(Fat32Error::NotSupported),
        }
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
    /// - [`Fat32Error::AlreadyExists`] if file already exists.
    /// - [`Fat32Error::NotFound`] if parent directory doesn't exist.
    pub fn create_new(
        &self,
        path: &FatResolvedPath,
        read: bool,
        write: bool,
    ) -> Result<FatFile<'_>, Fat32Error> {
        let path: &str = path.as_str();
        if self.is_readonly() {
            return Err(Fat32Error::ReadOnly);
        }
        read_write!(self, |fs| {
            let root = fs.root_dir();

            // fatfs::Dir::create_file does NOT fail if file exists - it opens it.
            // We must explicitly check for existence first.
            if root.open_file(path).is_ok() {
                return Err(Fat32Error::AlreadyExists);
            }

            self.epoch.advance();
            let file = root.create_file(path).map_err(map_fatfs_error)?;
            Ok(FatFile::new(file.into_file_inner(), read, write, &self.epoch))
        })
    }

    /// Sets access and/or modification times on a file.
    ///
    /// `None` leaves that timestamp unchanged (POSIX `UTIME_OMIT`). Times are
    /// Unix seconds. FAT stores access as a date only, so sub-day access
    /// precision is dropped. Directory targets are a no-op (fatfs exposes no
    /// writable directory time entry).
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
        let path: &str = path.as_str();
        if atime.is_none() && mtime.is_none() {
            return Ok(());
        }
        if atime
            .into_iter()
            .chain(mtime)
            .any(|secs| !is_fat_timestamp(secs))
        {
            return Err(Fat32Error::InvalidArgument);
        }
        if self.is_readonly() {
            return Err(Fat32Error::ReadOnly);
        }
        read_write!(self, |fs| {
            let root = fs.root_dir();
            let mut file = match root.open_file(path) {
                Ok(file) => file,
                // Directories have no writable time entry in fatfs; treat as no-op.
                Err(_) if root.open_dir(path).is_ok() => return Ok(()),
                Err(e) => return Err(map_fatfs_error(e)),
            };
            self.epoch.advance();
            if let Some(secs) = mtime {
                file.set_modified(unix_to_datetime(secs));
            }
            if let Some(secs) = atime {
                file.set_accessed(unix_to_datetime(secs).date);
            }
            // Flush the dir entry now so I/O errors surface here, not on drop.
            Write::flush(&mut file).map_err(map_fatfs_error)?;
            Ok(())
        })
    }

    /// Gets file/directory metadata.
    ///
    /// # Parameters
    ///
    /// - `path`: Checked path relative to the FAT root.
    ///
    /// # Returns
    ///
    /// File metadata, or an error.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::NotFound`] if path doesn't exist.
    /// - [`Fat32Error::NotADirectory`] if a component of the path other than the last is a file.
    pub fn stat(&self, path: &FatResolvedPath) -> Result<FatStat, Fat32Error> {
        self.with_tree(|tree: &Tree| {
            let node: NodeIndex = tree.lookup(path.as_str())?;
            let stat: NodeStat = tree.stat(node)?;
            Ok(FatStat {
                size: stat.size,
                is_dir: stat.is_dir,
                atime: stat.accessed,
                mtime: stat.modified,
                ctime: stat.created,
                entries: tree.slots(node)? as usize,
            })
        })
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
        let path: &str = path.as_str();
        self.with_tree(|tree: &Tree| Ok(tree.canonical_path(path)))
            .unwrap_or_else(|_| alloc::string::String::from(path))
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
        self.with_tree(|tree: &Tree| tree.raw_region(tree.lookup(path.as_str())?))
            .ok()
            .flatten()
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
        let listings: alloc::vec::Vec<Listing> =
            self.with_tree(|tree: &Tree| tree.read_dir(tree.lookup(path.as_str())?))?;
        Ok(listings
            .into_iter()
            .map(|listing: Listing| FatDirEntry {
                name: listing.name,
                is_dir: listing.stat.is_dir,
                size: listing.stat.size,
            })
            .collect())
    }

    /// Returns `true` if any proper ancestor of `path` exists but is not a
    /// directory. Disambiguates fatfs's `InvalidPath` (which conflates "bad
    /// path" with "non-directory component in the traversal") into a proper
    /// `NotADirectory` for POSIX `ENOTDIR` semantics. Walks from the immediate
    /// parent up to the root, stopping at the first existing non-directory.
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

    /// Calls a function with the files and directories of this filesystem.
    ///
    /// A read-only filesystem keeps them. A read-write filesystem, which rust-fatfs modifies, has them
    /// read afresh for each call, so that no node keeps an entry that rust-fatfs has changed since.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::IoError`] if the FAT image is invalid or corrupted.
    /// - Any error that `f` returns.
    fn with_tree<T>(
        &self,
        f: impl FnOnce(&Tree) -> Result<T, Fat32Error>,
    ) -> Result<T, Fat32Error> {
        match &self.inner {
            FatInner::ReadOnly(tree) => f(tree),
            FatInner::ReadWrite(_) => {
                // SAFETY: The image is valid for the lifetime of this filesystem, see
                // `from_memory()`, and the tree only reads it, while rust-fatfs is not running.
                let image: Image =
                    unsafe { Image::new(self.base_ptr.cast_mut(), self.size, false)? };
                f(&Tree::new(Volume::new(image)?, now_secs))
            },
        }
    }

    /// Checks that fatfs can give a new entry the name of the last component of `path`.
    ///
    /// # Description
    ///
    /// fatfs checks the name of an entry only when it writes the entry, after it has started to
    /// change the filesystem to rename an entry or to create a directory: it first removes the
    /// entry of the source of a rename, or allocates the cluster of a new directory. Check the name
    /// before calling fatfs, so that a name that fatfs rejects changes nothing.
    ///
    /// fatfs looks the parent directory of the new entry up before it checks the name, so this does
    /// too for a rejected name, and fails as fatfs does if the lookup fails.
    ///
    /// # Parameters
    ///
    /// - `path`: Path of the new entry, relative to the FAT root.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::NotFound`] or [`Fat32Error::InvalidPath`] if fatfs rejects the name, and the
    ///   parent directory does not exist or is not a directory.
    /// - [`Fat32Error::InvalidPath`] if fatfs rejects the name.
    fn check_new_name(&self, path: &str) -> Result<(), Fat32Error> {
        let (parent, name): (&str, &str) = path.rsplit_once('/').unwrap_or(("", path));
        if is_entry_name(name) {
            return Ok(());
        }
        if !parent.is_empty() {
            read_write!(self, |fs| {
                fs.root_dir().open_dir(parent).map_err(map_fatfs_error)?;
            });
        }
        Err(Fat32Error::InvalidPath)
    }

    /// Creates a directory.
    ///
    /// # Parameters
    ///
    /// - `path`: Path for the new directory.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::AlreadyExists`] if directory already exists.
    /// - [`Fat32Error::NotFound`] if parent directory doesn't exist.
    /// - [`Fat32Error::InvalidPath`] if fatfs cannot give an entry the name of the directory.
    pub fn mkdir(&self, path: &FatResolvedPath) -> Result<(), Fat32Error> {
        let path_str: &str = path.as_str();
        // Empty path means the caller resolved to the root — reject
        // before reaching fatfs, which would panic on an empty name.
        if path_str.is_empty() {
            return Err(Fat32Error::NotFound);
        }
        if self.is_readonly() {
            return Err(Fat32Error::ReadOnly);
        }

        read_write!(self, |fs| {
            let root = fs.root_dir();

            // fatfs::Dir::create_dir does NOT fail if the directory exists — it
            // silently opens it. Check explicitly so callers get AlreadyExists.
            if root.open_dir(path_str).is_ok() {
                return Err(Fat32Error::AlreadyExists);
            }

            // fatfs allocates the cluster of the directory before it checks the name, so a name
            // that it rejects would leak the cluster.
            self.check_new_name(path_str)
                .and_then(|()| {
                    self.epoch.advance();
                    root.create_dir(path_str).map_err(map_fatfs_error)
                })
                .map_err(|e| match e {
                    Fat32Error::InvalidPath if self.has_non_directory_ancestor(path) => {
                        Fat32Error::NotADirectory
                    },
                    e => e,
                })?;
            Ok(())
        })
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
        // Empty path means the caller resolved to the root — reject
        // before reaching fatfs, which would panic on an empty name.
        if path.is_empty() {
            return Err(Fat32Error::NotFound);
        }
        if self.is_readonly() {
            return Err(Fat32Error::ReadOnly);
        }

        read_write!(self, |fs| {
            let root = fs.root_dir();

            // Verify it is a directory, not a file.
            if root.open_file(path).is_ok() {
                return Err(Fat32Error::NotADirectory);
            }

            // Verify directory exists before removing.
            root.open_dir(path).map_err(map_fatfs_error)?;

            self.epoch.advance();
            root.remove(path).map_err(map_fatfs_error)
        })
    }

    /// Deletes a file.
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
        // Empty path means the caller resolved to the root — reject
        // before reaching fatfs, which would panic on an empty name.
        if path.is_empty() {
            return Err(Fat32Error::NotFound);
        }
        if self.is_readonly() {
            return Err(Fat32Error::ReadOnly);
        }

        read_write!(self, |fs| {
            let root = fs.root_dir();

            // Verify it is a file, not a directory.
            if root.open_dir(path).is_ok() {
                return Err(Fat32Error::NotAFile);
            }

            // Verify file exists before removing.
            root.open_file(path).map_err(map_fatfs_error)?;

            self.epoch.advance();
            root.remove(path).map_err(map_fatfs_error)
        })
    }

    /// Renames/moves a file or directory.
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
    /// - [`Fat32Error::InvalidPath`] if fatfs cannot give an entry the last component of
    ///   `new_path` as its name.
    pub fn rename(
        &self,
        old_path: &FatResolvedPath,
        new_path: &FatResolvedPath,
    ) -> Result<(), Fat32Error> {
        let old_path_str: &str = old_path.as_str();
        let new_path_str: &str = new_path.as_str();
        // Empty path means the caller resolved to the root — reject
        // before reaching fatfs, which would panic on an empty name.
        if old_path_str.is_empty() || new_path_str.is_empty() {
            return Err(Fat32Error::NotFound);
        }
        if self.is_readonly() {
            return Err(Fat32Error::ReadOnly);
        }
        // fatfs removes the entry of the source before it checks the new name, so a name that it
        // rejects would lose the file. It looks the source up first, though, so report a missing
        // source first.
        if let Err(error) = self.check_new_name(new_path_str) {
            self.stat(old_path)?;
            return Err(error);
        }

        read_write!(self, |fs| {
            let root = fs.root_dir();
            self.epoch.advance();
            root.rename(old_path_str, &root, new_path_str)
                .map_err(map_fatfs_error)
        })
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
    /// Last modification time (Unix seconds).
    pub mtime: i64,
    /// Creation time (Unix seconds).
    pub ctime: i64,
    /// Number of directory entries that the entry spans: one for its short name, and one for each
    /// 13 characters of its long name, if it has one (0 for the root).
    pub entries: usize,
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

/// Looks a file up.
///
/// # Errors
///
/// - [`Fat32Error::InvalidPath`] if the path names a directory, as rust-fatfs reports it.
/// - Any error that [`Tree::lookup()`] returns.
fn file_node(tree: &Tree, path: &str) -> Result<NodeIndex, Fat32Error> {
    let node: NodeIndex = tree.lookup(path)?;
    if tree.stat(node)?.is_dir {
        return Err(Fat32Error::InvalidPath);
    }
    Ok(node)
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
