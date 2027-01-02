// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! The result of a confined lookup, which operations act on.

#[cfg(windows)]
use super::{
    MAX_SYMLINK_EXPANSIONS,
    walk::Walker,
};
use super::{
    sys,
    walk::{
        Entry,
        Frame,
        HostDir,
        kind,
    },
};
#[cfg(windows)]
use crate::namespace::Namespace;
use crate::namespace::{
    MountId,
    NodeId,
    RuleId,
};
use ::fs_core::path::EntryKind;
#[cfg(windows)]
use ::fs_core::path::{
    FinalComponent,
    walk,
};
#[cfg(target_os = "linux")]
use ::std::fs;
use ::std::{
    ffi::OsStr,
    fs::{
        File,
        FileTimes,
        Metadata,
        Permissions,
    },
    io::{
        self,
        ErrorKind,
    },
    path::PathBuf,
};
#[cfg(windows)]
use ::std::{
    ffi::OsString,
    path::Path,
};

/// An entry that a lookup reached, with the directories that the lookup holds.
///
/// Operations act on the entry relative to the handle of its directory. That directory stays the
/// one that the lookup reached, even if it or one of its ancestors is renamed or replaced with a
/// link in the meantime.
///
/// The final entry is never the root of a mount or a synthetic directory: the lookup then names
/// that directory itself. It may be a directory of a mount that is a node of the mount tree.
pub(crate) struct Lookup<'a> {
    /// Directories that the lookup entered, innermost last.
    pub(super) frames: Vec<Frame<'a>>,
    /// The final entry, or `None` when the path names the innermost directory itself.
    pub(super) entry: Option<Entry>,
    /// The namespace that the lookup walked, or `None` for a lookup of one sandbox.
    #[cfg(windows)]
    pub(super) namespace: Option<&'a Namespace>,
}

impl Lookup<'_> {
    /// Returns the innermost directory.
    fn top(&self) -> &Frame<'_> {
        // A lookup always holds the directory that its walk started from.
        &self.frames[self.frames.len() - 1]
    }

    /// Returns whether the path that the lookup reached is denied, which no operation may access.
    pub(super) fn denied(&self) -> bool {
        match &self.entry {
            Some(entry) => entry.denied,
            None => self.top().denied,
        }
    }

    /// Returns the nodes of the tree of denied paths that the path leads to, denied or ancestors.
    pub(crate) fn rules(&self) -> &[RuleId] {
        match &self.entry {
            Some(entry) => &entry.rules,
            None => &self.top().rules,
        }
    }

    /// Returns the host directory that holds the final entry, or that the path names, or `None` if
    /// it is a synthetic directory.
    fn host(&self) -> Option<&HostDir<'_>> {
        self.top().host.as_ref()
    }

    /// Returns the directory that holds the final entry, which must exist: a synthetic directory
    /// holds no entry other than the nodes below it, which the lookup entered.
    pub(super) fn existing_dir(&self) -> io::Result<&File> {
        self.host()
            .map(HostDir::handle)
            .ok_or_else(|| ErrorKind::NotFound.into())
    }

    /// Returns the directory in which to create the final entry, which the guest cannot do in a
    /// synthetic directory.
    pub(super) fn creating_dir(&self) -> io::Result<&File> {
        self.host()
            .map(HostDir::handle)
            .ok_or_else(|| ErrorKind::ReadOnlyFilesystem.into())
    }

    /// Returns the mount that serves the final entry, or `None` for a synthetic directory or a
    /// lookup of a sandbox.
    pub(crate) fn mount(&self) -> Option<MountId> {
        self.host().and_then(|host| host.mount)
    }

    /// Returns whether the guest cannot change the entries of the directory that holds the final
    /// entry, or that the path names: a directory of a read-only mount, or a synthetic one.
    pub(crate) fn read_only(&self) -> bool {
        self.host().is_none_or(|host| host.read_only)
    }

    /// Returns the node of the mount tree that the path leads to, if any: the root of a mount, the
    /// mount point included, or a directory of the namespace, whose name the guest cannot change.
    pub(crate) fn node(&self) -> Option<NodeId> {
        match &self.entry {
            Some(entry) => entry.node,
            None => self.top().node,
        }
    }

    /// Returns the node of the synthetic directory that the path names, if it names one.
    pub(crate) fn synthetic(&self) -> Option<NodeId> {
        match (&self.entry, &self.top().host) {
            (None, None) => self.top().node,
            _ => None,
        }
    }

    /// Returns the name of the final entry, or `None` when the path names the directory itself.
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

    /// Returns the host path of the final entry, from the current path of the pinned root of its
    /// sandbox.
    pub(crate) fn path(&self) -> io::Result<PathBuf> {
        let host: &HostDir<'_> = self.host().ok_or(ErrorKind::NotFound)?;
        // The directories of a sandbox are the innermost ones of the lookup, down to its root.
        let root: usize = self
            .frames
            .iter()
            .rposition(|frame| frame.host.as_ref().is_some_and(HostDir::is_root))
            .ok_or(ErrorKind::NotFound)?;
        let mut path: PathBuf = sys::current_path(&host.sandbox.dir)?;
        path.extend(self.frames[root + 1..].iter().map(|frame| &frame.name));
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
        let dir: Option<&File> = self.frames[self.frames.len() - 1]
            .host
            .as_ref()
            .map(HostDir::handle);
        let Some(entry) = self.entry.as_mut() else {
            return Ok(Some(EntryKind::Directory));
        };
        if entry.file.is_none() && !entry.missing {
            let file: File = match sys::open_entry(dir.ok_or(ErrorKind::NotFound)?, &entry.name) {
                Ok(file) => file,
                Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(error),
            };
            entry.kind = Some(kind(&file.metadata()?));
            entry.file = Some(file);
        }
        Ok(entry.kind)
    }

    /// Returns a handle to the final entry itself, or `None` if the entry does not exist. A
    /// synthetic directory has no handle: it fails with a read-only file system error.
    pub(crate) fn handle(&mut self) -> io::Result<Option<&File>> {
        if self.inspect()?.is_none() {
            return Ok(None);
        }
        Ok(match &self.entry {
            Some(entry) => entry.file.as_ref(),
            None => Some(self.host().ok_or(ErrorKind::ReadOnlyFilesystem)?.handle()),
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

    /// Returns the name of the final entry, or fails with `error` when the path names the
    /// innermost directory itself, which operations on entries neither create, remove, nor rename.
    fn entry_name(&self, error: ErrorKind) -> io::Result<&OsStr> {
        self.name().ok_or_else(|| error.into())
    }

    /// Creates the final entry as a directory with `mode`, before the umask (Linux only).
    pub(crate) fn create_dir(&mut self, mode: u32) -> io::Result<()> {
        let name: &OsStr = self.entry_name(ErrorKind::AlreadyExists)?;
        sys::create_dir(self.creating_dir()?, name, mode)?;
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
        let name: &OsStr = self.entry_name(ErrorKind::PermissionDenied)?;
        sys::unlink(self.existing_dir()?, name)
    }

    /// Removes the final entry itself, which must be an empty directory.
    pub(crate) fn remove_dir(&self) -> io::Result<()> {
        let name: &OsStr = self.entry_name(ErrorKind::PermissionDenied)?;
        sys::remove_dir(self.existing_dir()?, name)
    }

    /// Renames the final entry itself to the final entry of `to`, which it replaces if it exists.
    pub(crate) fn rename(&self, to: &mut Lookup<'_>) -> io::Result<()> {
        self.move_to(to, false)
    }

    /// As [`Lookup::rename()`], for a path that requires a directory: the host moves the final
    /// entry only if it is a directory as it moves it, and fails with `ENOTDIR` otherwise, so that
    /// a file that a host process put in place of the directory since its lookup stays in place.
    pub(crate) fn rename_directory(&self, to: &mut Lookup<'_>) -> io::Result<()> {
        self.move_to(to, true)
    }

    /// Renames the final entry itself to the final entry of `to`, provided that the final entry is a
    /// directory if `directory` is set.
    fn move_to(&self, to: &mut Lookup<'_>, directory: bool) -> io::Result<()> {
        let from: &OsStr = self.entry_name(ErrorKind::PermissionDenied)?;
        let from_dir: &File = self.existing_dir()?;
        // Do not keep the entry that the rename replaces open.
        if let Some(entry) = to.entry.as_mut() {
            entry.file = None;
        }
        let name: &OsStr = to.entry_name(ErrorKind::PermissionDenied)?;
        sys::rename(from_dir, from, directory, to.creating_dir()?, name)
    }

    /// Creates the final entry of `to` as a hard link to the final entry itself.
    pub(crate) fn link(&self, to: &Lookup<'_>) -> io::Result<()> {
        let from: &OsStr = self.entry_name(ErrorKind::PermissionDenied)?;
        let from_dir: &File = self.existing_dir()?;
        let name: &OsStr = to.entry_name(ErrorKind::AlreadyExists)?;
        sys::link(from_dir, from, to.creating_dir()?, name)
    }

    /// Creates the final entry as a symbolic link to `target`, which is stored verbatim.
    pub(crate) fn symlink(&self, target: &OsStr) -> io::Result<()> {
        let name: &OsStr = self.entry_name(ErrorKind::AlreadyExists)?;
        let dir: &File = self.creating_dir()?;
        #[cfg(target_os = "linux")]
        return sys::symlink(target, dir, name);
        #[cfg(windows)]
        {
            // Windows links are typed: a link is a directory link if it leads to a directory
            // within the root, from the directory of the link.
            let full: Option<OsString> = sys::full_target(target)?;
            let directory: bool =
                self.target_kind(target, full.as_deref()) == Some(EntryKind::Directory);
            sys::symlink(target, full.as_deref(), directory, dir, name)
        }
    }

    /// Returns the kind of the entry within the root that a link to `target` in the innermost
    /// directory leads to as Windows follows it, or `None` if it leads to no entry there: to
    /// `full`, the full path that the link stores for an absolute target, and through relative or
    /// rooted targets, of this link and of those on the way, whose `..` components Windows applies
    /// lexically.
    #[cfg(windows)]
    fn target_kind(&self, target: &OsStr, full: Option<&OsStr>) -> Option<EntryKind> {
        let mut walker: Walker<'_> = Walker::at(self, Path::new(full.unwrap_or(target))).ok()?;
        walk(&mut walker, FinalComponent::FollowExisting, MAX_SYMLINK_EXPANSIONS).ok()?;
        walker.finish().ok()?.kind()
    }

    /// Sets the permissions of the final entry, which must not be a link on Linux.
    pub(crate) fn set_permissions(&mut self, permissions: Permissions) -> io::Result<()> {
        let entry: &File = self.handle()?.ok_or(ErrorKind::NotFound)?;
        // `chmod()` follows the `/proc` link of the descriptor to the object that it refers to.
        #[cfg(target_os = "linux")]
        return fs::set_permissions(sys::proc_path(entry), permissions);
        #[cfg(windows)]
        sys::open_attributes(entry)?.set_permissions(permissions)
    }

    /// Sets the times of the final entry itself, without following it.
    pub(crate) fn set_times(&mut self, times: FileTimes) -> io::Result<()> {
        let entry: &File = self.handle()?.ok_or(ErrorKind::NotFound)?;
        // `utimensat()` follows the `/proc` link of the descriptor to the object that it refers
        // to, even a link, whose target it does not follow then.
        #[cfg(target_os = "linux")]
        return fs::set_times(sys::proc_path(entry), times);
        #[cfg(windows)]
        sys::open_attributes(entry)?.set_times(times)
    }

    /// Changes the owner and group of the final entry itself, without following it.
    #[cfg(target_os = "linux")]
    pub(crate) fn chown(&mut self, owner: Option<u32>, group: Option<u32>) -> io::Result<()> {
        sys::chown(self.handle()?.ok_or(ErrorKind::NotFound)?, owner, group)
    }
}
