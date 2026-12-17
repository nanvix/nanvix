// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! The result of a confined lookup, which operations act on.

use super::{
    Sandbox,
    sys,
    walk::{
        Entry,
        kind,
    },
};
use ::fs_core::path::EntryKind;
#[cfg(target_os = "linux")]
use ::std::fs::{
    self,
    Permissions,
};
use ::std::{
    ffi::OsStr,
    fs::{
        File,
        Metadata,
    },
    io::{
        self,
        ErrorKind,
    },
    path::PathBuf,
};

/// An entry that a lookup reached, with the directories that the lookup holds.
///
/// Operations act on the entry relative to the handle of its directory. That directory stays the
/// one that the lookup reached, even if it or one of its ancestors is renamed or replaced with a
/// link in the meantime.
pub(crate) struct Lookup<'a> {
    /// The sandbox that the lookup started from.
    pub(super) sandbox: &'a Sandbox,
    /// Directories entered below the root, innermost last.
    pub(super) dirs: Vec<File>,
    /// The path of the innermost directory, relative to the root.
    pub(super) path: PathBuf,
    /// The final entry, or `None` when the path names the innermost directory itself.
    pub(super) entry: Option<Entry>,
}

impl Lookup<'_> {
    /// Returns the directory that holds the final entry, or that the path names.
    pub(crate) fn dir(&self) -> &File {
        self.dirs.last().unwrap_or(&self.sandbox.dir)
    }

    /// Returns the name of the final entry, or `None` when the path names [`Self::dir`] itself.
    pub(crate) fn name(&self) -> Option<&OsStr> {
        self.entry.as_ref().map(|entry| entry.name.as_os_str())
    }

    /// Returns the kind of the final entry as the lookup found it, or `None` if the lookup found
    /// no entry or did not inspect it.
    pub(crate) fn kind(&self) -> Option<EntryKind> {
        self.entry
            .as_ref()
            .map_or(Some(EntryKind::Directory), |entry| entry.kind)
    }

    /// Returns the host path of the final entry, from the current path of the pinned root.
    pub(crate) fn path(&self) -> io::Result<PathBuf> {
        let mut path: PathBuf = sys::current_path(&self.sandbox.dir)?;
        path.extend(&self.path);
        if let Some(entry) = &self.entry {
            path.push(&entry.name);
        }
        Ok(path)
    }

    /// Inspects the final entry itself, without following it, unless the lookup already did.
    ///
    /// # Returns
    ///
    /// The kind of the entry, or `None` if it does not exist, or if the lookup found it missing.
    pub(crate) fn inspect(&mut self) -> io::Result<Option<EntryKind>> {
        let dir: &File = self.dirs.last().unwrap_or(&self.sandbox.dir);
        let Some(entry) = self.entry.as_mut() else {
            return Ok(Some(EntryKind::Directory));
        };
        if entry.file.is_none() && !entry.missing {
            let file: File = match sys::open_entry(dir, &entry.name) {
                Ok(file) => file,
                Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(error),
            };
            entry.kind = Some(kind(&file.metadata()?));
            entry.file = Some(file);
        }
        Ok(entry.kind)
    }

    /// Returns a handle to the final entry itself, or `None` if the entry does not exist.
    pub(crate) fn handle(&mut self) -> io::Result<Option<&File>> {
        if self.inspect()?.is_none() {
            return Ok(None);
        }
        Ok(match &self.entry {
            Some(entry) => entry.file.as_ref(),
            None => Some(self.dir()),
        })
    }

    /// Returns the metadata of the final entry itself, without following it.
    pub(crate) fn metadata(&mut self) -> io::Result<Metadata> {
        self.handle()?.ok_or(ErrorKind::NotFound)?.metadata()
    }

    /// Reads the target of the final entry, which must be a symbolic link.
    pub(crate) fn read_link(&mut self) -> io::Result<PathBuf> {
        match self.inspect()? {
            Some(EntryKind::Symlink) => {
                let link: &File = self.handle()?.ok_or(ErrorKind::NotFound)?;
                sys::link_text(link)
            },
            Some(_) => Err(ErrorKind::InvalidInput.into()),
            None => Err(ErrorKind::NotFound.into()),
        }
    }

    /// Returns the name of the final entry, or fails with `error` when the path names
    /// [`Self::dir`] itself, which operations on entries neither create, remove, nor rename.
    fn entry_name(&self, error: ErrorKind) -> io::Result<&OsStr> {
        self.name().ok_or_else(|| error.into())
    }

    /// Creates the final entry as a directory with `mode`, before the umask (Linux only).
    pub(crate) fn create_dir(&mut self, mode: u32) -> io::Result<()> {
        sys::create_dir(self.dir(), self.entry_name(ErrorKind::AlreadyExists)?, mode)?;
        // The entry is the new directory now, even if the lookup found it missing, or found an
        // entry that a host process has moved away since: inspect it again.
        if let Some(entry) = self.entry.as_mut() {
            entry.file = None;
            entry.kind = None;
            entry.missing = false;
        }
        Ok(())
    }

    /// Removes the final entry itself, which must not be a directory.
    pub(crate) fn unlink(&self) -> io::Result<()> {
        sys::unlink(self.dir(), self.entry_name(ErrorKind::PermissionDenied)?)
    }

    /// Removes the final entry itself, which must be an empty directory.
    pub(crate) fn remove_dir(&self) -> io::Result<()> {
        sys::remove_dir(self.dir(), self.entry_name(ErrorKind::PermissionDenied)?)
    }

    /// Renames the final entry itself to the final entry of `to`, which it replaces if it exists.
    pub(crate) fn rename(&self, to: &mut Lookup<'_>) -> io::Result<()> {
        let from: &OsStr = self.entry_name(ErrorKind::PermissionDenied)?;
        // Do not keep the entry that the rename replaces open.
        if let Some(entry) = to.entry.as_mut() {
            entry.file = None;
        }
        sys::rename(self.dir(), from, to.dir(), to.entry_name(ErrorKind::PermissionDenied)?)
    }

    /// Creates the final entry of `to` as a hard link to the final entry itself.
    pub(crate) fn link(&self, to: &Lookup<'_>) -> io::Result<()> {
        let from: &OsStr = self.entry_name(ErrorKind::PermissionDenied)?;
        sys::link(self.dir(), from, to.dir(), to.entry_name(ErrorKind::AlreadyExists)?)
    }

    /// Sets the permissions of the final entry, which must not be a link.
    #[cfg(target_os = "linux")]
    pub(crate) fn set_permissions(&mut self, permissions: Permissions) -> io::Result<()> {
        let entry: &File = self.handle()?.ok_or(ErrorKind::NotFound)?;
        // `chmod()` follows the `/proc` link of the descriptor to the object that it refers to.
        fs::set_permissions(sys::proc_path(entry), permissions)
    }
}
