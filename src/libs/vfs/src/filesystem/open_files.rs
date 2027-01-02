// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Table of the files of the mounts that are open.
//!
//! The VFS opens a file of a mount once, however many open file descriptions refer to it: the
//! [`File`](super::File) of each description names the [`OpenFile`] that this table keeps for the
//! file, and keeps its own position and access mode.
//!
//! The table knows an open file by the canonical spelling of its path in its mount (see
//! [`Fat::canonical_path()`]), which all the names of its entry share, as FAT has no hard links,
//! and compares paths regardless of the case of ASCII letters, as FAT does. It follows renames
//! of open files, and of the directories that hold them. A file that is unlinked while it is open
//! keeps its data under a hidden name in the root of its mount, which is removed once the file is
//! closed. So no handle ever writes its directory entry back to where its entry no longer is.

//==================================================================================================
// Imports
//==================================================================================================

use crate::mount::MountId;
use ::alloc::{
    collections::BTreeMap,
    format,
    string::String,
};
use ::core::mem::ManuallyDrop;
use ::fat32::{
    Fat,
    Fat32Error,
    FatFile,
    FatResolvedPath,
};

//==================================================================================================
// Constants
//==================================================================================================

/// Prefix of the hidden names of the files that were unlinked while they were open.
const UNLINKED_PREFIX: &str = ".nanvix-unlinked-";

//==================================================================================================
// Structures
//==================================================================================================

/// Identifier of an open file in the [`OpenFiles`] table.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct OpenFileId(u64);

/// A file of a mount that is open, which the open file descriptions of the file share.
struct OpenFile {
    /// The FAT file, open for reading, and for writing if its mount can be written.
    inner: ManuallyDrop<FatFile<'static>>,
    /// The mount of the file.
    mount_id: MountId,
    /// The path of the file in its mount.
    path: FatResolvedPath,
    /// Whether the FAT file can be written.
    writable: bool,
    /// Whether the file was unlinked, so that it lives under a hidden name until it is closed.
    unlinked: bool,
    /// Whether the FAT file could not follow its directory entry, so that it must not be used.
    stale: bool,
    /// The path of the mount that counts the file as open, if the mount can be unmounted.
    tracked_mount: Option<String>,
    /// Number of handles of the file.
    handles: usize,
}

/// A file whose last handle was closed, see [`OpenFiles::release()`].
pub(crate) struct ClosedFile {
    /// The mount of the file.
    pub(crate) mount_id: MountId,
    /// The hidden path of the file, if it was unlinked while it was open, which must be removed.
    pub(crate) unlinked_path: Option<FatResolvedPath>,
    /// The path of the mount that counted the file as open, if the mount can be unmounted.
    pub(crate) tracked_mount: Option<String>,
}

/// Table of the files of the mounts that are open, which the VFS lock guards.
pub(crate) struct OpenFiles {
    /// The open files.
    files: BTreeMap<OpenFileId, OpenFile>,
    /// Identifier of the next file to open.
    next_id: u64,
}

// SAFETY: An open file is only accessed in the table of the open files, which the VFS lock guards,
// as it guards the FAT filesystem that its FAT file borrows from, so no two threads access the FAT
// file at once, and it is dropped under that lock too.
unsafe impl Send for OpenFile {}

//==================================================================================================
// Implementations
//==================================================================================================

impl OpenFiles {
    /// Creates an empty table.
    pub(crate) const fn new() -> Self {
        Self {
            files: BTreeMap::new(),
            next_id: 0,
        }
    }

    /// Finds the open file of a path of a mount.
    ///
    /// # Parameters
    ///
    /// - `mount_id`: The mount of the path.
    /// - `path`: The canonical path in the mount.
    ///
    /// # Returns
    ///
    /// The identifier of the open file, or `None` if the file is not open.
    ///
    /// # Errors
    ///
    /// Returns [`Fat32Error::PermissionDenied`] if the path names the hidden entry of a file that
    /// was unlinked while it was open, which only the table may use.
    pub(crate) fn find(
        &self,
        mount_id: MountId,
        path: &FatResolvedPath,
    ) -> Result<Option<OpenFileId>, Fat32Error> {
        let found = self
            .files
            .iter()
            .find(|(_, file)| file.mount_id == mount_id && same_path(&file.path, path.as_str()));
        match found {
            Some((_, file)) if file.unlinked => Err(Fat32Error::PermissionDenied),
            found => Ok(found.map(|(id, _)| *id)),
        }
    }

    /// Adds a file that was just opened, with one handle.
    ///
    /// # Parameters
    ///
    /// - `inner`: The FAT file, open for reading, and for writing if its mount can be written.
    /// - `mount_id`: The mount of the file.
    /// - `path`: The canonical path of the file in its mount.
    /// - `writable`: Whether the FAT file can be written.
    /// - `tracked_mount`: The path of the mount that counts the file as open, if any.
    ///
    /// # Returns
    ///
    /// The identifier of the open file.
    pub(crate) fn insert(
        &mut self,
        inner: FatFile<'static>,
        mount_id: MountId,
        path: FatResolvedPath,
        writable: bool,
        tracked_mount: Option<String>,
    ) -> OpenFileId {
        let id: OpenFileId = OpenFileId(self.next_id);
        self.next_id = self.next_id.wrapping_add(1);
        let file: OpenFile = OpenFile {
            inner: ManuallyDrop::new(inner),
            mount_id,
            path,
            writable,
            unlinked: false,
            stale: false,
            tracked_mount,
            handles: 1,
        };
        self.files.insert(id, file);
        id
    }

    /// Adds a handle to an open file.
    pub(crate) fn share(&mut self, id: OpenFileId) {
        if let Some(file) = self.files.get_mut(&id) {
            file.handles = file.handles.saturating_add(1);
        }
    }

    /// Returns the FAT file of an open file, or `None` if it must not be used.
    pub(crate) fn get_mut(&mut self, id: OpenFileId) -> Option<&mut FatFile<'static>> {
        self.files
            .get_mut(&id)
            .filter(|file| !file.stale)
            .map(|file| &mut *file.inner)
    }

    /// Removes a handle of an open file, and closes the file once its last handle is removed.
    ///
    /// # Returns
    ///
    /// The file that was closed, or `None` if it still has handles.
    pub(crate) fn release(&mut self, id: OpenFileId) -> Option<ClosedFile> {
        let file: &mut OpenFile = self.files.get_mut(&id)?;
        file.handles = file.handles.saturating_sub(1);
        if file.handles > 0 {
            return None;
        }
        let mut file: OpenFile = self.files.remove(&id)?;
        // SAFETY: The FAT file is dropped once, under the VFS lock, which the caller holds.
        unsafe { ManuallyDrop::drop(&mut file.inner) };
        Some(ClosedFile {
            mount_id: file.mount_id,
            unlinked_path: file.unlinked.then_some(file.path),
            tracked_mount: file.tracked_mount,
        })
    }

    /// Follows the rename of a file or a directory of a mount, which `fat` performed.
    ///
    /// The open file that `old` named is opened again at `new`, where its directory entry moved.
    /// The open files below a directory that `old` named take their paths below `new`, but stay
    /// open, as their directory entries do not move.
    ///
    /// # Parameters
    ///
    /// - `fat`: The filesystem of the mount.
    /// - `mount_id`: The mount.
    /// - `old`: The canonical path that the file or the directory had.
    /// - `new`: The canonical path that the file or the directory has.
    pub(crate) fn renamed(
        &mut self,
        fat: &Fat,
        mount_id: MountId,
        old: &FatResolvedPath,
        new: &FatResolvedPath,
    ) {
        for file in self
            .files
            .values_mut()
            .filter(|file| file.mount_id == mount_id)
        {
            if same_path(&file.path, old.as_str()) {
                file.reopen(fat, new.clone());
            } else if let Some(rest) = below(&file.path, old.as_str()) {
                let path: Result<FatResolvedPath, Fat32Error> =
                    FatResolvedPath::new(format!("{}/{rest}", new.as_str()));
                match path {
                    Ok(path) => file.path = path,
                    Err(_) => file.stale = true,
                }
            }
        }
    }

    /// Opens an open file again where it is, so that its FAT file starts again from its directory
    /// entry, which another FAT file changed.
    pub(crate) fn refresh(&mut self, fat: &Fat, id: OpenFileId) {
        if let Some(file) = self.files.get_mut(&id) {
            file.reopen(fat, file.path.clone());
        }
    }

    /// Unlinks an open file of a mount, which keeps its data until it is closed.
    ///
    /// The file moves to a hidden name in the root of its mount, which is removed once the last
    /// handle of the file is closed, see [`OpenFiles::release()`], as POSIX keeps the data of a
    /// file that is unlinked for the descriptors that still refer to it. Nobody sees the hidden
    /// entry, so only the directory that the file leaves looks modified.
    ///
    /// # Parameters
    ///
    /// - `fat`: The filesystem of the mount of the file.
    /// - `id`: The open file.
    ///
    /// # Errors
    ///
    /// Returns the error of the rename of the file to its hidden name, in which case the file is
    /// left in place.
    pub(crate) fn unlink(&mut self, fat: &Fat, id: OpenFileId) -> Result<(), Fat32Error> {
        let file: &mut OpenFile = self.files.get_mut(&id).ok_or(Fat32Error::NotFound)?;
        let root: FatResolvedPath = FatResolvedPath::new(String::new())?;
        let root_modified: i64 = fat.stat(&root)?.mtime;
        // The hidden entry is reserved first, under a name that no entry has, which skips the names
        // that entries have: no room fails it before any move.
        let mut suffix: u64 = id.0;
        let hidden: FatResolvedPath = loop {
            let name: String = format!("{UNLINKED_PREFIX}{suffix:x}");
            let path: FatResolvedPath = FatResolvedPath::new(name)?;
            match fat.create_new(&path, false, false) {
                Ok(_reserved) => break path,
                Err(_) if fat.stat(&path).is_ok() => suffix = suffix.wrapping_add(1),
                Err(error) => return Err(error),
            }
        };
        fat.unlink(&hidden)?;
        let moved: Result<(), Fat32Error> = fat.rename(&file.path, &hidden);
        if moved.is_err() || file.path.as_str().contains('/') {
            // The file did not leave the root, which therefore must not look modified.
            let _ = fat.set_times(&root, None, Some(root_modified));
        }
        if let Err(error) = moved {
            file.stale = fat.stat(&file.path).is_err();
            return Err(error);
        }
        file.reopen(fat, hidden);
        file.unlinked = true;
        Ok(())
    }

    /// Removes the hidden entry of a file that was unlinked while it was open, see
    /// [`OpenFiles::unlink()`], once the file is closed. The root does not look modified then
    /// either.
    ///
    /// # Parameters
    ///
    /// - `fat`: The filesystem of the mount of the file.
    /// - `hidden`: The hidden path of the file.
    ///
    /// # Errors
    ///
    /// Returns the error of the removal, in which case the hidden entry stays.
    pub(crate) fn remove_hidden(fat: &Fat, hidden: &FatResolvedPath) -> Result<(), Fat32Error> {
        let root: FatResolvedPath = FatResolvedPath::new(String::new())?;
        let root_modified: i64 = fat.stat(&root)?.mtime;
        fat.unlink(hidden)?;
        let _ = fat.set_times(&root, None, Some(root_modified));
        Ok(())
    }
}

impl OpenFile {
    /// Opens the file again at the path where its directory entry moved, so that the FAT file
    /// follows the entry there. If the file cannot be opened there, it is not used anymore.
    ///
    /// # Parameters
    ///
    /// - `fat`: The filesystem of the mount of the file.
    /// - `path`: The path of the file in its mount.
    fn reopen(&mut self, fat: &Fat, path: FatResolvedPath) {
        let inner: FatFile<'_> = match fat.open(&path, true, self.writable, false, false) {
            Ok(inner) => inner,
            Err(_) => {
                self.stale = true;
                return;
            },
        };
        // SAFETY: The FAT file borrows from the filesystem of a mount that counts the file as open
        // or that is permanent, as the file that it replaces does, see `open_locked()`.
        let inner: FatFile<'static> =
            unsafe { ::core::mem::transmute::<FatFile<'_>, FatFile<'static>>(inner) };
        // SAFETY: The previous FAT file, whose directory entry is not dirty, as its writes write it
        // back, is dropped once, under the VFS lock, which the caller holds, and replaced at once.
        unsafe { ManuallyDrop::drop(&mut self.inner) };
        self.inner = ManuallyDrop::new(inner);
        self.path = path;
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Tells whether a path of a mount and `other` name the same entry, as FAT compares names.
fn same_path(path: &FatResolvedPath, other: &str) -> bool {
    same_name(path.as_str(), other)
}

/// Tells whether two names are equal regardless of the case of ASCII letters, as FAT tells.
fn same_name(name: &str, other: &str) -> bool {
    name.eq_ignore_ascii_case(other)
}

/// Returns the part of a path of a mount below a directory, if the path lies below it.
///
/// # Parameters
///
/// - `path`: The path.
/// - `directory`: The path of the directory.
fn below<'a>(path: &'a FatResolvedPath, directory: &str) -> Option<&'a str> {
    let mut rest: &'a str = path.as_str();
    for component in directory.split('/') {
        let (head, tail): (&'a str, &'a str) = rest.split_once('/')?;
        if !same_name(head, component) {
            return None;
        }
        rest = tail;
    }
    Some(rest)
}
