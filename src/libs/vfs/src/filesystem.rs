// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Process-independent filesystem operations.
//!
//! This module provides:
//! - [`File`]: A unified file handle for FAT filesystem files.
//! - [`ReadOnlyFile`]: A read-only file handle for the files of permanent read-only mounts.
//! - Free functions that consume anchored paths for local VFS operations.

//==================================================================================================
// Modules
//==================================================================================================

mod dir_entry;
mod handle;
mod open_files;
mod stat;

//==================================================================================================
// Re-Exports
//==================================================================================================

pub(crate) use self::open_files::{
    OpenFileId,
    OpenFiles,
};
pub use self::{
    dir_entry::DirEntry,
    handle::{
        File,
        ReadOnlyFile,
    },
    stat::Stat,
};

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    devfs::{
        self,
        DevicePath,
    },
    identity::FileName,
    mount::{
        normalize_anchored,
        MountId,
    },
    path::AnchoredPath,
    state::{
        self,
        VfsState,
    },
};
use ::alloc::{
    string::String,
    vec::Vec,
};
use ::fat32::{
    Fat,
    Fat32Error,
    FatFile,
    FatNode,
    FatResolvedPath,
    ReadOnlyFatFile,
};

//==================================================================================================
// Structures
//==================================================================================================

/// FAT resolution retained for one local filesystem operation.
struct FatPath {
    /// Identifier of the selected mount.
    mount_id: MountId,
    /// Checked path relative to the selected FAT mount.
    path: FatResolvedPath,
}

/// A path anchored and normalized in the VFS namespace, before it is resolved to a mount.
///
/// It is prepared without the VFS lock, as anchoring a path may read the process registry and the
/// descriptor table, which a thread never reads while it holds the VFS lock (see the lock order in
/// [`crate::state`]). An operation that takes the VFS lock once for its whole duration prepares its
/// path first, and then resolves it with [`NamespacePath::resolve_locked()`] under the lock.
pub(crate) struct NamespacePath {
    /// Normalized absolute namespace path.
    normalized: String,
    /// Synthetic-device classification, when the path belongs to devfs.
    device: Option<DevicePath>,
    /// Whether the raw path ended with a separator.
    has_trailing_separator: bool,
}

/// A path prepared for local VFS dispatch.
///
/// The FAT resolution names its mount by identifier, so an operation that dispatches the path in
/// another critical section than the one that resolved it reaches the mount that the path was
/// resolved to, whatever mounts were added in between, or fails with [`Fat32Error::NotFound`] if
/// that mount was removed. Each operation looks the mount up before it checks anything else about
/// the path, so this holds for the root of the mount as well.
pub(crate) struct VfsResolvedPath {
    /// Normalized absolute namespace path.
    normalized: String,
    /// Synthetic-device classification, when the path belongs to devfs.
    device: Option<DevicePath>,
    /// FAT resolution for paths outside devfs.
    fat: Result<FatPath, Fat32Error>,
    /// Whether the raw path ended with a separator.
    has_trailing_separator: bool,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl NamespacePath {
    /// Consumes raw path provenance, and anchors, normalizes and classifies the path.
    ///
    /// # Errors
    ///
    /// Fails if the path cannot be anchored, or if it traverses an entry of devfs that is missing
    /// or is not a directory.
    pub(crate) fn new(path: AnchoredPath) -> Result<Self, Fat32Error> {
        let joined: String = path.into_absolute()?;
        let has_trailing_separator: bool = joined.ends_with('/');
        let normalized: String = normalize_anchored(&joined);
        let device: Option<DevicePath> = devfs::resolve_joined(&joined, &normalized)?;
        Ok(Self {
            normalized,
            device,
            has_trailing_separator,
        })
    }

    /// Returns the synthetic-device classification.
    pub(crate) fn device(&self) -> Option<DevicePath> {
        self.device
    }

    /// Returns whether the raw path ended with a separator.
    pub(crate) fn has_trailing_separator(&self) -> bool {
        self.has_trailing_separator
    }

    /// Resolves the path to the mount that serves it.
    ///
    /// A path outside devfs is resolved under one acquisition of the VFS lock, and a path of devfs,
    /// which no mount serves, without the lock.
    pub(crate) fn resolve(self) -> VfsResolvedPath {
        let fat: Result<FatPath, Fat32Error> = match self.device {
            Some(_) => Err(Fat32Error::NotFound),
            None => state::with_state(|state| self.resolve_fat(state)),
        };
        self.into_resolved(fat)
    }

    /// Resolves the path to the mount that serves it, in the critical section of the caller.
    ///
    /// # Parameters
    ///
    /// - `state`: The VFS state, whose lock the caller holds.
    pub(crate) fn resolve_locked(self, state: &mut VfsState) -> VfsResolvedPath {
        let fat: Result<FatPath, Fat32Error> = match self.device {
            Some(_) => Err(Fat32Error::NotFound),
            None => self.resolve_fat(state),
        };
        self.into_resolved(fat)
    }

    /// Resolves a path outside devfs to the mount that serves it.
    fn resolve_fat(&self, state: &mut VfsState) -> Result<FatPath, Fat32Error> {
        let (mount_id, path): (MountId, FatResolvedPath) =
            state.vfs_mut().resolve_normalized(&self.normalized)?;
        Ok(FatPath { mount_id, path })
    }

    /// Pairs the path with its FAT resolution.
    fn into_resolved(self, fat: Result<FatPath, Fat32Error>) -> VfsResolvedPath {
        VfsResolvedPath {
            normalized: self.normalized,
            device: self.device,
            fat,
            has_trailing_separator: self.has_trailing_separator,
        }
    }
}

impl VfsResolvedPath {
    /// Consumes raw path provenance and prepares one local VFS operation.
    pub(crate) fn new(path: AnchoredPath) -> Result<Self, Fat32Error> {
        Ok(NamespacePath::new(path)?.resolve())
    }

    /// Returns the synthetic-device classification.
    pub(crate) fn device(&self) -> Option<DevicePath> {
        self.device
    }

    /// Returns whether the raw path ended with a separator.
    pub(crate) fn has_trailing_separator(&self) -> bool {
        self.has_trailing_separator
    }

    /// Returns the normalized absolute namespace path.
    pub(crate) fn normalized(&self) -> Result<&str, Fat32Error> {
        if !state::is_initialized() {
            return Err(Fat32Error::NotInitialized);
        }
        Ok(&self.normalized)
    }

    /// Consumes the path and returns its normalized absolute namespace path.
    ///
    /// Unlike [`VfsResolvedPath::normalized()`], it does not take the VFS lock to check that the
    /// VFS is initialized, so a caller that holds the lock, which proves it, can use it.
    pub(crate) fn into_normalized(self) -> String {
        self.normalized
    }

    /// Returns the FAT resolution.
    fn fat(&self) -> Result<&FatPath, Fat32Error> {
        self.fat.as_ref().map_err(|error| *error)
    }

    /// Returns the identifier of the mount that serves the path.
    ///
    /// # Errors
    ///
    /// Returns the error that the resolution of the path to a mount reported, which is
    /// [`Fat32Error::NotFound`] if no mount serves the path, as for a path of devfs.
    pub(crate) fn mount_id(&self) -> Result<MountId, Fat32Error> {
        self.fat().map(|fat_path: &FatPath| fat_path.mount_id)
    }

    /// Returns the name by which the VFS knows the file at the path, see [`crate::identity`]: its
    /// canonical path in the mount that serves it, whatever short (8.3) names spell it (see
    /// [`Fat::canonical_path()`](::fat32::Fat::canonical_path)), or its own path if no mount
    /// serves it.
    pub(crate) fn file_name(&self, state: &VfsState) -> FileName {
        match &self.fat {
            Ok(fat_path) => {
                let path: String = match state.vfs().get_mount_by_id(fat_path.mount_id) {
                    Some(mount) => mount.fat().canonical_path(&fat_path.path),
                    None => String::from(fat_path.path.as_str()),
                };
                FileName::mount(fat_path.mount_id, &path)
            },
            Err(_) => FileName::namespace(self.normalized.clone()),
        }
    }
}

//==================================================================================================
// Public API Functions
//==================================================================================================

/// Opens a file by path for reading.
///
/// Routes through the VFS to the appropriate FAT backend.
///
/// # Parameters
///
/// - `path`: The path to the file to open.
///
/// # Returns
///
/// A new [`File`] handle opened for reading.
///
/// # Errors
///
/// - [`Fat32Error::NotInitialized`] if the filesystem hasn't been initialized.
/// - [`Fat32Error::NotFound`] if the path doesn't exist.
pub(crate) fn open_anchored(path: AnchoredPath) -> Result<File, Fat32Error> {
    let path: VfsResolvedPath = VfsResolvedPath::new(path)?;
    open(&path, true, false, false, false, false)
}

/// Returns a pointer and size for zero-copy access to a file's data in
/// the in-memory FAT image of a permanent mount.
///
/// If the file is stored contiguously, returns `Some((data_ptr, file_size))`
/// where `data_ptr` points directly into the FAT image buffer. Returns
/// `None` if the file is empty, not found, fragmented, or no mount handles
/// the path, or if the mount that handles it is not permanent.
///
/// Whoever reads the data in place, such as a
/// [`DirectReadHandle`](crate::descriptor::DirectReadHandle), is not counted as an open file of the
/// mount, so nothing would keep the mount from being unmounted, and its image from being freed,
/// while the data is still read. Only a permanent mount therefore serves the data, as for
/// [`open_readonly_locked()`]: a permanent mount is never removed, see
/// [`Mount::into_permanent()`](crate::mount::Mount::into_permanent), so its image outlives every
/// reader. A file of any other mount is read through a [`File`], which is counted as open.
///
/// The mount that serves the path answers from its metadata cache when it
/// can, including for paths that have no data to read in place.
///
/// # Parameters
///
/// - `path`: The path to the file.
pub(crate) fn file_raw_region(path: &VfsResolvedPath) -> Option<(*const u8, usize)> {
    if path.device().is_some() {
        return None;
    }
    // A path that no mount serves has no data, which takes no lock to tell.
    path.fat().ok()?;
    state::with_state(|state| Ok(file_raw_region_locked(state, path)))
        .ok()
        .flatten()
}

/// Returns a pointer and size for zero-copy access to a file's data in the in-memory FAT image of a
/// permanent mount, in the critical section of the caller.
///
/// See [`file_raw_region()`].
///
/// # Parameters
///
/// - `state`: The VFS state, whose lock the caller holds.
/// - `path`: The path to the file.
pub(crate) fn file_raw_region_locked(
    state: &mut VfsState,
    path: &VfsResolvedPath,
) -> Option<(*const u8, usize)> {
    let fat_path: &FatPath = path.fat().ok()?;
    let (vfs, open_files) = state.mounts_and_open_files();
    let mount: &mut crate::mount::Mount = vfs.get_mount_by_id_mut(fat_path.mount_id)?;
    // IMPORTANT: Any change that allows a permanent mount to be removed, or that serves the data of
    // any other mount, must count whoever reads the data as open files of the mount; otherwise
    // reading it is unsound. See also `open_readonly_locked()`.
    if !mount.is_permanent() {
        return None;
    }
    // Neither is the hidden entry of an unlinked open file, see `OpenFiles::find()`.
    let canonical: FatResolvedPath = open_file_path(mount.fat(), &fat_path.path);
    open_files.find(fat_path.mount_id, &canonical).ok()?;
    mount.file_raw_region(&fat_path.path)
}

/// Returns a pointer and size for zero-copy access to the data of a file of a permanent mount of a
/// read-only filesystem, in the critical section of the caller.
///
/// Unlike [`file_raw_region_locked()`], it serves no file of a filesystem that can be written, as
/// the data of such a file can move, or be freed and reused, while it is read: only a [`File`]
/// follows the file, through its node, which keeps the data of the file until the file is closed.
///
/// # Parameters
///
/// - `state`: The VFS state, whose lock the caller holds.
/// - `path`: The path to the file.
pub(crate) fn readonly_raw_region_locked(
    state: &mut VfsState,
    path: &VfsResolvedPath,
) -> Option<(*const u8, usize)> {
    let fat_path: &FatPath = path.fat().ok()?;
    let mount: &crate::mount::Mount = state.vfs().get_mount_by_id(fat_path.mount_id)?;
    if !mount.fat().is_readonly() {
        return None;
    }
    file_raw_region_locked(state, path)
}

/// Opens a file of a permanent mount for reading, without counting it as open, in the critical
/// section of the caller.
///
/// This is the cheaper counterpart of [`open_locked()`] for a file that is only read: the handle
/// has no write path, its reads do not check what it was opened for, and the mount that it is
/// opened from does not count it as open. It is sound because a permanent mount is never removed,
/// see [`Mount::into_permanent()`](crate::mount::Mount::into_permanent), so nothing needs to be
/// told that the file is open in order to keep the filesystem alive.
///
/// Only a permanent mount of a read-only filesystem can serve the file, see
/// [`Fat::open_readonly()`](::fat32::Fat::open_readonly). It reports no errors: it returns `None`
/// for a path that it cannot serve, whatever the reason is, and the caller falls back to
/// [`open_locked()`], which reports the error that the path deserves. It is therefore only meant
/// for opens that neither write nor create, nor truncate.
///
/// Dropping the handle takes the VFS lock, so the caller must not drop it in the critical section.
///
/// # Parameters
///
/// - `state`: The VFS state, whose lock the caller holds.
/// - `path`: The path to the file.
///
/// # Returns
///
/// A handle to the file, or `None` if the path is not an existing file of a permanent mount of a
/// read-only filesystem.
pub(crate) fn open_readonly_locked(
    state: &mut VfsState,
    path: &VfsResolvedPath,
) -> Option<ReadOnlyFile> {
    let fat_path: &FatPath = path.fat().ok()?;
    let mount: &mut crate::mount::Mount = state.vfs_mut().get_mount_by_id_mut(fat_path.mount_id)?;
    if !mount.is_permanent() {
        return None;
    }
    let file: ReadOnlyFatFile<'_> = mount.fat().open_readonly(&fat_path.path).ok()?;

    // SAFETY: The file borrows from the FAT filesystem stored in the global VFS static, which is
    // never dropped. The mount that the file is opened from is permanent, and
    // `Vfs::remove_mount()` rejects the removal of a permanent mount, so the filesystem outlives
    // the file even though nothing counts the file as open. The caller holds the VFS lock while
    // the file is created.
    //
    // IMPORTANT: Any change that allows a permanent mount to be removed must count the files that
    // are opened here; otherwise this is unsound. See also `open_locked()`.
    let file: ReadOnlyFatFile<'static> =
        unsafe { core::mem::transmute::<ReadOnlyFatFile<'_>, ReadOnlyFatFile<'static>>(file) };
    Some(ReadOnlyFile::new(file, fat_path.mount_id))
}

/// Gets file metadata without opening the file.
///
/// The mount that serves the path answers from its metadata cache when it can, including for paths
/// that do not exist.
///
/// # Parameters
///
/// - `path`: The path to query.
///
/// # Returns
///
/// File metadata.
///
/// # Errors
///
/// - [`Fat32Error::NotInitialized`] if the filesystem hasn't been initialized.
/// - [`Fat32Error::NotFound`] if the path doesn't exist.
pub(crate) fn stat(path: &VfsResolvedPath) -> Result<Stat, Fat32Error> {
    // No mount serves a path of devfs, so its metadata takes no lock.
    if let Some(device) = path.device() {
        return stat_device(device, path);
    }
    // A path that no mount serves is reported without taking the lock.
    path.fat()?;
    state::with_state(|state| stat_locked(state, path))
}

/// Gets file metadata without opening the file, in the critical section of the caller.
///
/// See [`stat()`].
///
/// # Parameters
///
/// - `state`: The VFS state, whose lock the caller holds.
/// - `path`: The path to query.
pub(crate) fn stat_locked(
    state: &mut VfsState,
    path: &VfsResolvedPath,
) -> Result<Stat, Fat32Error> {
    if let Some(device) = path.device() {
        return stat_device(device, path);
    }
    let fat_path: &FatPath = path.fat()?;
    let mount = state
        .vfs_mut()
        .get_mount_by_id_mut(fat_path.mount_id)
        .ok_or(Fat32Error::NotFound)?;

    let stat: Stat = mount.stat(&fat_path.path)?;
    // POSIX treats a trailing slash as a directory requirement.
    if path.has_trailing_separator() && !stat.is_dir() {
        return Err(Fat32Error::NotADirectory);
    }
    Ok(stat)
}

/// Looks up the node of a file or a directory, in the critical section of the caller.
///
/// # Parameters
///
/// - `state`: The VFS state, whose lock the caller holds.
/// - `path`: The path to look up.
///
/// # Returns
///
/// The node, which follows the file or the directory whatever becomes of its path, or `None` if no
/// mount serves the path, or if it does not exist.
pub(crate) fn node_locked(state: &mut VfsState, path: &VfsResolvedPath) -> Option<FatNode> {
    let fat_path: &FatPath = path.fat().ok()?;
    let mount: &crate::mount::Mount = state.vfs().get_mount_by_id(fat_path.mount_id)?;
    mount.fat().node(&fat_path.path).ok()
}

/// Gets the metadata of a file or a directory of a mount from its node, whatever has become of its
/// path.
///
/// # Parameters
///
/// - `mount_id`: The mount of the file or the directory.
/// - `node`: The node of the file or the directory, see [`node_locked()`].
///
/// # Errors
///
/// - [`Fat32Error::NotInitialized`] if the filesystem hasn't been initialized.
/// - [`Fat32Error::NotFound`] if the mount, or the file or the directory, no longer exists.
pub(crate) fn stat_node(mount_id: MountId, node: FatNode) -> Result<Stat, Fat32Error> {
    state::with_state(|state| {
        let mount: &crate::mount::Mount = state
            .vfs()
            .get_mount_by_id(mount_id)
            .ok_or(Fat32Error::NotFound)?;
        let info = mount.fat().stat_node(node)?;
        Ok(Stat::new(info.size, info.is_dir, info.atime, info.mtime, info.ctime).with_ino(info.ino))
    })
}

/// Sets access and/or modification times on a path.
///
/// `None` leaves that timestamp unchanged (POSIX `UTIME_OMIT`).
///
/// # Errors
///
/// - [`Fat32Error::NotFound`] if the path doesn't exist.
/// - [`Fat32Error::ReadOnly`] if the mount is read-only.
pub(crate) fn set_times(
    path: &VfsResolvedPath,
    atime: Option<i64>,
    mtime: Option<i64>,
) -> Result<(), Fat32Error> {
    if atime.is_none() && mtime.is_none() {
        return Ok(());
    }

    reject_device_mutation(path.device())?;

    // Normalization drops trailing slashes, so enforce the directory requirement first.
    if path.has_trailing_separator() {
        stat(path)?;
    }

    let fat_path: &FatPath = path.fat()?;

    state::with_state(|state| {
        let (vfs, open_files) = state.mounts_and_open_files();
        let mount = vfs
            .get_mount_by_id(fat_path.mount_id)
            .ok_or(Fat32Error::NotFound)?;

        // Mount root has no writable time entry; nothing to do.
        if fat_path.path.as_str().is_empty() {
            return Ok(());
        }

        check_writable(mount)?;
        let fat: &Fat = mount.fat();
        let open: Option<OpenFileId> =
            open_files.find(fat_path.mount_id, &open_file_path(fat, &fat_path.path))?;
        fat.set_times(&fat_path.path, atime, mtime)?;
        // The FAT file of an open file starts again from the entry, which has the times that were
        // set.
        if let Some(id) = open {
            open_files.refresh(fat, id);
        }
        Ok(())
    })
}

/// Creates a directory.
///
/// # Parameters
///
/// - `path`: The path to the directory to create.
///
/// # Errors
///
/// - [`Fat32Error::NotInitialized`] if the filesystem hasn't been initialized.
/// - [`Fat32Error::ReadOnly`] if the mount is read-only.
/// - [`Fat32Error::AlreadyExists`] if path already exists (file or directory).
/// - [`Fat32Error::NotFound`] if parent directory doesn't exist.
/// - [`Fat32Error::NotADirectory`] if a path component is not a directory.
/// - [`Fat32Error::InvalidPath`] if the last component is not a valid FAT filename
///   (e.g. contains unsupported characters) and every ancestor is a directory.
///
/// # References
///
/// - [POSIX mkdir()](https://pubs.opengroup.org/onlinepubs/9799919799/functions/mkdir.html)
pub(crate) fn mkdir(path: AnchoredPath) -> Result<(), Fat32Error> {
    let path: VfsResolvedPath = VfsResolvedPath::new(path)?;
    match path.device() {
        Some(
            DevicePath::Directory
            | DevicePath::Null
            | DevicePath::Tty
            | DevicePath::Console
            | DevicePath::Ptmx
            | DevicePath::PtsDirectory
            | DevicePath::Pts(_)
            | DevicePath::Alias(_),
        ) => {
            return Err(Fat32Error::AlreadyExists);
        },
        Some(DevicePath::Missing) => return Err(Fat32Error::PermissionDenied),
        None => {},
    }
    let fat_path: &FatPath = path.fat()?;

    state::with_state(|state| {
        let mount = state
            .vfs_mut()
            .get_mount_by_id_mut(fat_path.mount_id)
            .ok_or(Fat32Error::NotFound)?;

        // Root of a mount always exists — return AlreadyExists (mirrors stat()).
        if fat_path.path.as_str().is_empty() {
            return Err(Fat32Error::AlreadyExists);
        }

        check_writable(mount)?;
        let fat = mount.fat();

        // If path already exists (file or dir), return AlreadyExists.
        if fat.stat(&fat_path.path).is_ok() {
            return Err(Fat32Error::AlreadyExists);
        }

        fat.mkdir(&fat_path.path)
    })
}

/// Removes an empty directory.
///
/// # Parameters
///
/// - `path`: The path to the directory to remove.
///
/// # Errors
///
/// - [`Fat32Error::NotInitialized`] if the filesystem hasn't been initialized.
/// - [`Fat32Error::ReadOnly`] if the mount is read-only.
/// - [`Fat32Error::NotFound`] if directory doesn't exist.
/// - [`Fat32Error::NotEmpty`] if directory is not empty.
/// - [`Fat32Error::NotADirectory`] if path is a file.
/// - [`Fat32Error::PermissionDenied`] if path names an existing synthetic namespace entry.
pub(crate) fn rmdir(path: AnchoredPath) -> Result<(), Fat32Error> {
    let path: VfsResolvedPath = VfsResolvedPath::new(path)?;
    reject_device_mutation(path.device())?;
    let fat_path: &FatPath = path.fat()?;

    state::with_state(|state| {
        let name: FileName = path.file_name(state);
        let mount = state
            .vfs_mut()
            .get_mount_by_id_mut(fat_path.mount_id)
            .ok_or(Fat32Error::NotFound)?;

        // Cannot remove the root of a mount.
        if fat_path.path.as_str().is_empty() {
            return Err(Fat32Error::NotFound);
        }

        check_writable(mount)?;
        mount.fat().rmdir(&fat_path.path)?;
        state.identities_mut().remove(&name);
        Ok(())
    })
}

/// Deletes a file.
///
/// # Parameters
///
/// - `path`: The path to the file to delete.
///
/// # Errors
///
/// - [`Fat32Error::NotInitialized`] if the filesystem hasn't been initialized.
/// - [`Fat32Error::ReadOnly`] if the mount is read-only.
/// - [`Fat32Error::NotFound`] if file doesn't exist.
/// - [`Fat32Error::NotAFile`] if path is a directory.
/// - [`Fat32Error::NotADirectory`] if path ends with a slash, which requires a directory, after a
///   file.
/// - [`Fat32Error::PermissionDenied`] if path names an existing synthetic namespace entry.
pub(crate) fn unlink(path: AnchoredPath) -> Result<(), Fat32Error> {
    let path: VfsResolvedPath = VfsResolvedPath::new(path)?;
    reject_device_mutation(path.device())?;
    let fat_path: &FatPath = path.fat()?;

    state::with_state(|state| {
        let name: FileName = path.file_name(state);
        let (vfs, open_files) = state.mounts_and_open_files();
        let mount = vfs
            .get_mount_by_id_mut(fat_path.mount_id)
            .ok_or(Fat32Error::NotFound)?;

        // Root of a mount is a directory, not a file.
        if fat_path.path.as_str().is_empty() {
            return Err(Fat32Error::NotFound);
        }

        check_writable(mount)?;
        // POSIX: a trailing slash requires a directory, which unlink() does not remove (`NotAFile`).
        if path.has_trailing_separator() && !mount.fat().stat(&fat_path.path)?.is_dir {
            return Err(Fat32Error::NotADirectory);
        }
        // An open file keeps its data until it is closed, see `OpenFiles::unlink()`.
        let open_path: FatResolvedPath = open_file_path(mount.fat(), &fat_path.path);
        match open_files.find(fat_path.mount_id, &open_path)? {
            Some(id) => open_files.unlink(mount.fat(), id)?,
            None => mount.fat().unlink(&fat_path.path)?,
        }
        state.identities_mut().remove(&name);
        Ok(())
    })
}

/// Lists the contents of a directory.
///
/// # Parameters
///
/// - `path`: The path to the directory to list.
///
/// # Returns
///
/// A vector of directory entries (direct children only, not recursive).
///
/// # Errors
///
/// - [`Fat32Error::NotInitialized`] if the filesystem hasn't been initialized.
/// - [`Fat32Error::NotFound`] if the path doesn't exist.
/// - [`Fat32Error::NotADirectory`] if the path is a file.
pub(crate) fn read_dir(path: AnchoredPath) -> Result<Vec<DirEntry>, Fat32Error> {
    let path: VfsResolvedPath = VfsResolvedPath::new(path)?;
    if let Some(device) = path.device() {
        return devfs::read_dir(device);
    }

    let normalized: &str = path.normalized()?;
    let mut entries: Vec<DirEntry> = match path.fat() {
        Ok(fat_path) => state::with_state(|state| {
            let (vfs, open_files) = state.mounts_and_open_files();
            let mount = vfs
                .get_mount_by_id(fat_path.mount_id)
                .ok_or(Fat32Error::NotFound)?;
            let fat_entries = mount.fat().read_dir(&fat_path.path)?;
            let root: bool = fat_path.path.as_str().is_empty();
            Ok(fat_entries
                .into_iter()
                // Unlinked files that are still open are not listed, see `OpenFiles::unlink()`.
                .filter(|entry| {
                    let hidden = |path| open_files.find(fat_path.mount_id, &path).is_err();
                    !root || !FatResolvedPath::new(entry.name.clone()).is_ok_and(hidden)
                })
                .map(|entry| DirEntry::new(entry.name, entry.ino, entry.is_dir, entry.size))
                .collect())
        })?,
        Err(Fat32Error::NotFound) if normalized == "/" => Vec::new(),
        Err(error) => return Err(error),
    };
    if normalized == "/" {
        let devfs_entry: DirEntry = devfs::directory_entry();
        entries.retain(|entry| entry.name() != devfs_entry.name());
        entries.push(devfs_entry);
    }
    Ok(entries)
}

/// Renames a file or directory.
///
/// Both paths must be on the same mount. A rename between two names of one entry, such as names
/// that differ in the case of ASCII letters, or its short (8.3) and long names, does nothing.
///
/// # Parameters
///
/// - `old_path`: Current path of the file or directory.
/// - `new_path`: New path for the file or directory.
///
/// # Errors
///
/// - [`Fat32Error::NotInitialized`] if the filesystem hasn't been initialized.
/// - [`Fat32Error::ReadOnly`] if the mount is read-only.
/// - [`Fat32Error::NotFound`] if `old_path` doesn't exist.
/// - [`Fat32Error::NotADirectory`] if source is a directory but destination is a file, or if
///   source is a file and `new_path` ends with a slash, which requires a directory, unless the
///   destination is a directory.
/// - [`Fat32Error::NotAFile`] if source is a file but destination is a directory.
/// - [`Fat32Error::NotEmpty`] if destination is a non-empty directory (via `rmdir`).
/// - [`Fat32Error::InvalidArgument`] if either path ends in a `.` or `..` component.
/// - [`Fat32Error::InvalidPath`] if paths are on different mounts, or if path resolution
///   fails (e.g. an empty path, or a `cwd` that is not absolute).
/// - [`Fat32Error::PermissionDenied`] if the source is an existing synthetic entry or the
///   destination is a valid path in the synthetic device namespace.
///
/// # References
///
/// - [POSIX rename()](https://pubs.opengroup.org/onlinepubs/9799919799/functions/rename.html)
pub(crate) fn rename(old_path: AnchoredPath, new_path: AnchoredPath) -> Result<(), Fat32Error> {
    // POSIX: a trailing "."/".." component is invalid for rename. Normalization
    // strips these lexically, so guard on the raw path before resolving.
    if ends_with_dot(old_path.path()) || ends_with_dot(new_path.path()) {
        return Err(Fat32Error::InvalidArgument);
    }

    let old_path: VfsResolvedPath = VfsResolvedPath::new(old_path)?;
    reject_device_mutation(old_path.device())?;
    stat(&old_path)?;

    let new_path: VfsResolvedPath = VfsResolvedPath::new(new_path)?;
    reject_device_destination(new_path.device())?;

    let old_fat_path: &FatPath = old_path.fat()?;
    let new_fat_path: &FatPath = new_path.fat()?;

    state::with_state(|state| {
        // The names of the source and of the destination that the rename may replace, which only
        // the entries that exist before the rename spell.
        let (old_name, replaced_name): (FileName, FileName) =
            (old_path.file_name(state), new_path.file_name(state));
        let (vfs, open_files) = state.mounts_and_open_files();
        let mount = vfs
            .get_mount_by_id(old_fat_path.mount_id)
            .ok_or(Fat32Error::NotFound)?;
        // The destination may resolve to another mount, which must not have been removed either.
        if vfs.get_mount_by_id(new_fat_path.mount_id).is_none() {
            return Err(Fat32Error::NotFound);
        }

        // Cannot rename mount roots.
        if old_fat_path.path.as_str().is_empty() || new_fat_path.path.as_str().is_empty() {
            return Err(Fat32Error::NotFound);
        }

        // Both must be on the same mount.
        if old_fat_path.mount_id != new_fat_path.mount_id {
            return Err(Fat32Error::InvalidPath);
        }

        check_writable(mount)?;
        let fat = mount.fat();
        // The paths by which the open files know the source and the destination, which only the
        // entries that exist before the rename spell.
        let (old_open, replaced_open): (FatResolvedPath, FatResolvedPath) =
            (open_file_path(fat, &old_fat_path.path), open_file_path(fat, &new_fat_path.path));
        open_files.find(old_fat_path.mount_id, &old_open)?;

        // Ensure source exists before applying identity-rename fast path.
        let src_stat = fat.stat(&old_fat_path.path)?;
        let dst_stat = match fat.stat(&new_fat_path.path) {
            Ok(dst_stat) => Some(dst_stat),
            Err(Fat32Error::NotFound) => None,
            Err(e) => return Err(e),
        };

        // POSIX: a trailing slash after the new name requires a directory, which a file is not, nor
        // can it replace one (`NotAFile`, below). A missing directory of the new path fails first.
        if new_path.has_trailing_separator()
            && !src_stat.is_dir
            && !dst_stat.is_some_and(|dst_stat| dst_stat.is_dir)
        {
            if let Some((parent, _)) = new_fat_path.path.as_str().rsplit_once('/') {
                fat.stat(&FatResolvedPath::new(String::from(parent))?)?;
            }
            return Err(Fat32Error::NotADirectory);
        }

        // POSIX: a rename between two names of one existing entry does nothing. FAT compares names
        // regardless of the case of ASCII letters, and also by the short (8.3) names of entries, so
        // the names that spell one entry differently share its canonical name, while the stat of
        // the destination found the source, which the rename would remove as the file it replaces.
        if old_name == replaced_name {
            return Ok(());
        }

        // POSIX rename(2): if destination exists, replace it.
        // The FAT filesystem returns AlreadyExists instead, so we must remove
        // the target first after validating type compatibility.
        // NOTE: unlink + rename is not atomic — if rename fails after
        // unlink, the destination is lost. Fixing this requires the FAT
        // filesystem to replace the destination itself.
        let replaced: bool = match dst_stat {
            Some(dst_stat) => {
                if src_stat.is_dir && !dst_stat.is_dir {
                    return Err(Fat32Error::NotADirectory);
                }
                if !src_stat.is_dir && dst_stat.is_dir {
                    return Err(Fat32Error::NotAFile);
                }
                if dst_stat.is_dir {
                    // POSIX: replacing a dir requires it to be empty.
                    fat.rmdir(&new_fat_path.path)?;
                } else {
                    // An open file keeps its data until it is closed, see `OpenFiles::unlink()`.
                    match open_files.find(new_fat_path.mount_id, &replaced_open)? {
                        Some(id) => open_files.unlink(fat, id)?,
                        None => fat.unlink(&new_fat_path.path)?,
                    }
                }
                true
            },
            None => false,
        };
        // The filesystem writes the new entry before it frees the old one, or takes the slots of the
        // old one where they fit, so a rename that finds no room fails before the source moves.
        let renamed: Result<(), Fat32Error> = fat.rename(&old_fat_path.path, &new_fat_path.path);
        if renamed.is_ok() {
            let new_open: FatResolvedPath = open_file_path(fat, &new_fat_path.path);
            open_files.renamed(fat, old_fat_path.mount_id, &old_open, &new_open);
        }
        let new_name: Option<FileName> = renamed.is_ok().then(|| new_path.file_name(state));
        // The replaced destination is gone, even if the rename then failed.
        if replaced {
            state.identities_mut().remove(&replaced_name);
        }
        if let Some(new_name) = new_name {
            state.identities_mut().rename(&old_name, &new_name);
        }
        renamed
    })
}

/// Resolves and validates a new current working directory.
///
/// # Parameters
///
/// - `path`: The new working directory path (absolute or relative).
///
/// # Errors
///
/// - [`Fat32Error::NotInitialized`] if the filesystem hasn't been initialized.
/// - [`Fat32Error::InvalidPath`] if the path is malformed.
/// - [`Fat32Error::NotFound`] if no mount handles this path.
/// - [`Fat32Error::NotADirectory`] if the path is not a directory.
pub(crate) fn change_directory(path: AnchoredPath) -> Result<String, Fat32Error> {
    let path: VfsResolvedPath = VfsResolvedPath::new(path)?;
    let normalized: String = String::from(path.normalized()?);
    if !normalized.is_empty() && normalized != "/" && !stat(&path)?.is_dir() {
        return Err(Fat32Error::NotADirectory);
    }
    Ok(normalized)
}

/// Normalizes a path to an absolute path using the current working directory.
///
/// # Parameters
///
/// - `path`: The path to normalize.
///
/// # Returns
///
/// The normalized absolute path.
///
/// # Errors
///
/// - [`Fat32Error::NotInitialized`] if the filesystem hasn't been initialized.
/// - [`Fat32Error::InvalidPath`] if the path is malformed.
pub(crate) fn normalize(path: AnchoredPath) -> Result<String, Fat32Error> {
    let joined: String = path.into_absolute()?;
    state::with_state(|_| Ok(normalize_anchored(&joined)))
}

//==================================================================================================
// Internal Functions
//==================================================================================================

/// Gets the metadata of a path of devfs.
fn stat_device(device: DevicePath, path: &VfsResolvedPath) -> Result<Stat, Fat32Error> {
    let stat: Stat = devfs::stat(device)?;
    if path.has_trailing_separator() && !stat.is_dir() {
        return Err(Fat32Error::NotADirectory);
    }
    Ok(stat)
}

/// Rejects mutation of an existing synthetic device-namespace entry.
fn reject_device_mutation(path: Option<DevicePath>) -> Result<(), Fat32Error> {
    match path {
        Some(
            DevicePath::Directory
            | DevicePath::Null
            | DevicePath::Tty
            | DevicePath::Console
            | DevicePath::Ptmx
            | DevicePath::PtsDirectory
            | DevicePath::Pts(_)
            | DevicePath::Alias(_),
        ) => Err(Fat32Error::PermissionDenied),
        Some(DevicePath::Missing) => Err(Fat32Error::NotFound),
        None => Ok(()),
    }
}

/// Rejects a valid rename destination in the synthetic device namespace.
fn reject_device_destination(path: Option<DevicePath>) -> Result<(), Fat32Error> {
    match path {
        Some(
            DevicePath::Directory
            | DevicePath::Null
            | DevicePath::Tty
            | DevicePath::Console
            | DevicePath::Ptmx
            | DevicePath::PtsDirectory
            | DevicePath::Pts(_)
            | DevicePath::Alias(_)
            | DevicePath::Missing,
        ) => Err(Fat32Error::PermissionDenied),
        None => Ok(()),
    }
}

/// Returns `true` if the final component of `path` is `.` or `..`.
///
/// POSIX forbids these as rename operands. Trailing slashes are ignored.
fn ends_with_dot(path: &str) -> bool {
    let trimmed: &str = path.trim_end_matches('/');
    let last: &str = trimmed.rsplit('/').next().unwrap_or(trimmed);
    last == "." || last == ".."
}

/// Returns [`Fat32Error::ReadOnly`] if `mount` is read-only.
///
/// Used to gate mutating operations, in the critical section that looks up the mount of their path
/// and dispatches them.
fn check_writable(mount: &crate::mount::Mount) -> Result<(), Fat32Error> {
    if mount.readonly() {
        return Err(Fat32Error::ReadOnly);
    }
    Ok(())
}

/// Opens a file with specific options.
///
/// # Parameters
///
/// - `path`: The path to the file.
/// - `read`: Open for reading.
/// - `write`: Open for writing.
/// - `create`: Create if doesn't exist.
/// - `create_new`: Fail if already exists (O_EXCL).
/// - `truncate`: Truncate to zero length.
pub(crate) fn open(
    path: &VfsResolvedPath,
    read: bool,
    write: bool,
    create: bool,
    create_new: bool,
    truncate: bool,
) -> Result<File, Fat32Error> {
    // A request that no mount can serve is rejected without taking the lock.
    check_open(path, write, create, create_new, truncate)?;
    path.fat()?;
    state::with_state(|state| open_locked(state, path, read, write, create, create_new, truncate))
}

/// Opens a file with specific options, in the critical section of the caller.
///
/// See [`open()`]. The file is opened and counted as open in this critical section, so that
/// `state::unmount()`, which checks that a mount has no open files in the critical section that
/// removes the mount, cannot remove the mount of a file that is being opened. Dropping the file
/// takes the VFS lock, so the caller must not drop it in the critical section.
///
/// # Parameters
///
/// - `state`: The VFS state, whose lock the caller holds.
/// - `path`, `read`, `write`, `create`, `create_new`, `truncate`: See [`open()`].
pub(crate) fn open_locked(
    state: &mut VfsState,
    path: &VfsResolvedPath,
    read: bool,
    write: bool,
    create: bool,
    create_new: bool,
    truncate: bool,
) -> Result<File, Fat32Error> {
    check_open(path, write, create, create_new, truncate)?;
    let fat_path: &FatPath = path.fat()?;
    let mount = state
        .vfs_mut()
        .get_mount_by_id_mut(fat_path.mount_id)
        .ok_or(Fat32Error::NotFound)?;

    // Root of a mount is a directory, not a file — cannot be opened as a file.
    if fat_path.path.as_str().is_empty() {
        return Err(Fat32Error::NotFound);
    }

    // Reject write/create/truncate on read-only mounts.
    if write || create || create_new || truncate {
        check_writable(mount)?;
    }

    // If any ancestor component is a regular file, return ENOTDIR.
    if mount.has_non_directory_ancestor(&fat_path.path) {
        return Err(Fat32Error::NotADirectory);
    }

    // The FAT file of a file that is open already is shared, see `OpenFiles`, so the FAT file can
    // read, and write if the mount allows it, whatever the handle may do.
    let writable: bool = !mount.readonly();
    // Only the files of a mount that can be unmounted are counted.
    let tracked_mount: Option<String> = (!mount.is_permanent()).then(|| String::from(mount.path()));
    let canonical: FatResolvedPath = open_file_path(mount.fat(), &fat_path.path);
    let open_files: &mut OpenFiles = state.open_files_mut();
    if let Some(id) = open_files.find(fat_path.mount_id, &canonical)? {
        if create_new {
            return Err(Fat32Error::AlreadyExists);
        }
        if truncate {
            let fat_file: &mut FatFile<'static> =
                open_files.get_mut(id).ok_or(Fat32Error::IoError)?;
            fat_file.seek(::fat32::SeekFrom::Start(0))?;
            fat_file.truncate()?;
        }
        open_files.share(id);
        return Ok(File::new(id, fat_path.mount_id, read, write));
    }

    let mount = state
        .vfs_mut()
        .get_mount_by_id_mut(fat_path.mount_id)
        .ok_or(Fat32Error::NotFound)?;
    let fat_file = if create_new {
        mount.fat().create_new(&fat_path.path, true, writable)?
    } else {
        mount
            .fat()
            .open(&fat_path.path, true, writable, create, truncate)?
    };
    // A file that the open created is known by the name of its new entry.
    let canonical: FatResolvedPath = open_file_path(mount.fat(), &fat_path.path);

    // SAFETY: The FatFile borrows from the FAT filesystem stored in the
    // global VFS static. This lifetime extension is safe because:
    // 1. The VFS is stored in a global static and is never dropped.
    // 2. The mount that the file is opened from cannot be removed while
    //    the file is open. A permanent mount is never removed, since
    //    `Vfs::remove_mount()` rejects it. Any other mount is only
    //    removed by `state::unmount()`, which returns `FileLocked` if
    //    the mount has open files. `add_open_file()` counts the file below, before the lock is
    //    released, and `close_file()` stops counting it once its last handle is closed, after it
    //    drops the FatFile under the lock.
    // 3. The caller holds the VFS lock, which ensures exclusive access
    //    during file handle creation.
    //
    // IMPORTANT: Any change to `Vfs::remove_mount()`, to `state::unmount()`
    // or to the open-file counting must preserve this invariant; otherwise
    // this is unsound.
    let fat_file: FatFile<'static> = unsafe { core::mem::transmute(fat_file) };

    let id: OpenFileId =
        state.add_open_file(fat_file, fat_path.mount_id, canonical, writable, tracked_mount);
    Ok(File::new(id, fat_path.mount_id, read, write))
}

/// Returns the path by which the table of the open files knows the file at `path` of a mount: its
/// canonical spelling (see [`Fat::canonical_path()`]), which all the names of its entry share.
fn open_file_path(fat: &Fat, path: &FatResolvedPath) -> FatResolvedPath {
    FatResolvedPath::new(fat.canonical_path(path)).unwrap_or_else(|_| path.clone())
}

/// Checks the parts of an open request that need no mount: whether its options go together, and
/// whether it names an entry of devfs, which is not a file.
fn check_open(
    path: &VfsResolvedPath,
    write: bool,
    create: bool,
    create_new: bool,
    truncate: bool,
) -> Result<(), Fat32Error> {
    if truncate && !write {
        return Err(Fat32Error::InvalidArgument);
    }
    if create_new && (create || truncate) {
        return Err(Fat32Error::InvalidArgument);
    }

    match path.device() {
        Some(
            DevicePath::Directory
            | DevicePath::Null
            | DevicePath::Tty
            | DevicePath::Console
            | DevicePath::Ptmx
            | DevicePath::PtsDirectory
            | DevicePath::Pts(_)
            | DevicePath::Alias(_),
        ) => Err(Fat32Error::NotAFile),
        Some(DevicePath::Missing) if create || create_new => Err(Fat32Error::PermissionDenied),
        Some(DevicePath::Missing) => Err(Fat32Error::NotFound),
        None => Ok(()),
    }
}
