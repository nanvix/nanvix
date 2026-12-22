// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Identities of the named files that are open.
//!
//! The file systems that the VFS serves named files from report no inode numbers that tell their
//! files apart, so the VFS tells the named files that are open apart by name. Each named file that
//! an open file description refers to has an identity, which the descriptions that open the file by
//! the same name share, and which lasts until the last of them is dropped. `rename()` carries the
//! identities of the file that it renames, and of the files under it, over to their new names, while
//! `unlink()`, `rmdir()`, and a `rename()` that replaces its destination detach the identity of the
//! file that they remove from its name, so that a file created later under that name gets another
//! identity. The locks of `flock()` apply to identities.
//!
//! A name tells files apart only as long as each file has one name, so the name of a file of a mount
//! is its canonical path, in upper case, as FAT compares names regardless of the case of ASCII
//! letters, and with the long names of the entries that the path names by their short (8.3) names
//! (see [`VfsResolvedPath::file_name()`](crate::filesystem::VfsResolvedPath::file_name)). The files
//! of the host mounts, which the VFS does not serve, have no identities.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    mount::MountId,
    state,
};
use ::alloc::{
    collections::BTreeMap,
    string::String,
    vec::Vec,
};

//==================================================================================================
// Structures
//==================================================================================================

/// Name space that a named file belongs to.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum Space {
    /// Files of a mount.
    Mount(MountId),
    /// Directories that no mount serves.
    Namespace,
}

/// Name of a named file.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct FileName {
    /// Name space of the file.
    space: Space,
    /// Path of the file in its name space.
    path: String,
}

/// Identity of a named file, which an open file description holds until it is dropped.
///
/// Dropping it takes the lock of the VFS state, so it must not be dropped under that lock, as no
/// file handle is.
#[derive(Debug)]
pub(crate) struct FileIdentity(u64);

/// Record of an identity.
struct Identity {
    /// Number of open file descriptions that hold the identity.
    references: usize,
    /// Name of the file, unless it was detached from it.
    name: Option<FileName>,
}

/// Identities of the named files that are open.
pub(crate) struct FileIdentities {
    /// Identity of each named file that is open, by name.
    names: BTreeMap<FileName, u64>,
    /// Records of the identities, which are never reused.
    identities: BTreeMap<u64, Identity>,
    /// Next identity.
    next: u64,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl FileName {
    /// Returns the name of the file at the canonical path `path` in mount `mount`. It is in upper
    /// case, as FAT file systems compare names regardless of the case of ASCII letters.
    pub(crate) fn mount(mount: MountId, path: &str) -> Self {
        Self {
            space: Space::Mount(mount),
            path: path.to_ascii_uppercase(),
        }
    }

    /// Returns the name of the directory at the normalized path `path`, which no mount serves.
    pub(crate) fn namespace(path: String) -> Self {
        Self {
            space: Space::Namespace,
            path,
        }
    }

    /// Returns the path of this file under `ancestor`, which is empty for `ancestor` itself, if it is
    /// `ancestor` or a file under it.
    fn under(&self, ancestor: &Self) -> Option<&str> {
        if self.space != ancestor.space {
            return None;
        }
        let rest: &str = self.path.strip_prefix(ancestor.path.as_str())?;
        (rest.is_empty() || rest.starts_with('/')).then_some(rest)
    }
}

impl FileIdentity {
    /// Returns the value of the identity, which no other file has had.
    pub(crate) fn value(&self) -> u64 {
        self.0
    }
}

impl Drop for FileIdentity {
    fn drop(&mut self) {
        let identity: u64 = self.0;
        // An open file proves that the VFS state was initialized.
        let _ = state::with_state(|state| {
            state.identities_mut().close(identity);
            Ok(())
        });
    }
}

impl FileIdentities {
    /// Creates a table that has no identities.
    pub(crate) const fn new() -> Self {
        Self {
            names: BTreeMap::new(),
            identities: BTreeMap::new(),
            next: 0,
        }
    }

    /// Returns the identity of the file named `name`, for an open file description that opens it.
    pub(crate) fn open(&mut self, name: FileName) -> FileIdentity {
        FileIdentity(self.reference(name))
    }

    /// Adds a reference to the identity of the file named `name`, which is created if the file has
    /// none, and returns the identity.
    fn reference(&mut self, name: FileName) -> u64 {
        let identity: u64 = match self.names.get(&name) {
            Some(&identity) => identity,
            None => {
                let identity: u64 = self.next;
                self.next += 1;
                self.names.insert(name.clone(), identity);
                let record: Identity = Identity {
                    references: 0,
                    name: Some(name),
                };
                self.identities.insert(identity, record);
                identity
            },
        };
        if let Some(record) = self.identities.get_mut(&identity) {
            record.references += 1;
        }
        identity
    }

    /// Carries the identities of the file named `from`, and of the files under it, over to their
    /// names under `to`, once the file was renamed, and detaches the identity of the destination
    /// that the rename replaced, if any.
    pub(crate) fn rename(&mut self, from: &FileName, to: &FileName) {
        if from == to {
            return;
        }
        self.detach(|name| name.under(to).is_some());
        let moved: Vec<FileName> = self
            .names
            .keys()
            .filter(|name| name.under(from).is_some())
            .cloned()
            .collect();
        for name in moved {
            let (Some(identity), Some(rest)) = (self.names.remove(&name), name.under(from)) else {
                continue;
            };
            let mut path: String = to.path.clone();
            path.push_str(rest);
            let renamed: FileName = FileName {
                space: to.space,
                path,
            };
            if let Some(record) = self.identities.get_mut(&identity) {
                record.name = Some(renamed.clone());
            }
            self.names.insert(renamed, identity);
        }
    }

    /// Detaches the identity of the file named `name` from its name, once the file was removed.
    pub(crate) fn remove(&mut self, name: &FileName) {
        self.detach(|detached| detached == name);
    }

    /// Releases a reference to `identity`, whose record is dropped with its last reference.
    fn close(&mut self, identity: u64) {
        let Some(record) = self.identities.get_mut(&identity) else {
            return;
        };
        record.references = record.references.saturating_sub(1);
        if record.references > 0 {
            return;
        }
        if let Some(name) = self
            .identities
            .remove(&identity)
            .and_then(|record| record.name)
        {
            self.names.remove(&name);
        }
    }

    /// Detaches the identities of the files whose names `detached` selects from their names.
    fn detach(&mut self, detached: impl Fn(&FileName) -> bool) {
        let identities: &mut BTreeMap<u64, Identity> = &mut self.identities;
        self.names.retain(|name, identity| {
            if !detached(name) {
                return true;
            }
            if let Some(record) = identities.get_mut(identity) {
                record.name = None;
            }
            false
        });
    }
}

//==================================================================================================
// Tests
//==================================================================================================

#[cfg(test)]
mod tests;
