// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Creation, removal and renaming of the files and directories of FAT volumes.
//!
//! A file or directory that is created gets a short name that no other entry of its directory has,
//! and long entries only if its name is not that short name. A file that is removed while it is open
//! loses its entry, but keeps its node and its clusters until its last handle closes it. A rename
//! moves the entry, and the node of the file follows it, so the file keeps its number, and its open
//! handles keep reaching it.
//!
//! Each of these changes, once it is complete, stamps the directories whose entries it changed as
//! modified now: both of them if a rename moves an entry to another directory, and none if it gives
//! an entry the name that it has.

//==================================================================================================
// Imports
//==================================================================================================

use super::Tree;
use crate::{
    error::Fat32Error,
    fat::{
        dir_entry::{
            attributes,
            checksum,
            long_entries,
            Entry,
            ShortEntry,
            ENTRY_SIZE,
            FREE,
        },
        directory::{
            Directory,
            NamedEntry,
        },
        name::is_entry_name,
        node::{
            Node,
            NodeIndex,
            NodeTable,
            ROOT,
        },
        short_name::{
            self,
            Basis,
            NAME_LEN,
        },
        timestamp::Timestamp,
    },
};
use ::alloc::{
    collections::BTreeSet,
    vec::Vec,
};
use ::core::cell::RefMut;

//==================================================================================================
// Constants
//==================================================================================================

/// Short name of the `.` entry of a directory.
const DOT: [u8; NAME_LEN] = *b".          ";

/// Short name of the `..` entry of a directory.
const DOT_DOT: [u8; NAME_LEN] = *b"..         ";

//==================================================================================================
// Implementations
//==================================================================================================

impl Tree {
    /// Creates a file or a directory.
    ///
    /// # Description
    ///
    /// The new entry is stamped as created, modified and accessed now. A directory gets a zeroed
    /// cluster, which holds its `.` and `..` entries.
    ///
    /// # Parameters
    ///
    /// - `parent`: Node of the directory of the new entry.
    /// - `name`: Name of the new entry.
    /// - `directory`: Whether the new entry is a directory.
    ///
    /// # Returns
    ///
    /// The node of the new file or directory.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::ReadOnly`] if the volume is read-only.
    /// - [`Fat32Error::InvalidPath`] if no entry can have the name (see [`is_entry_name()`]).
    /// - [`Fat32Error::NotADirectory`] if `parent` is a file.
    /// - [`Fat32Error::AlreadyExists`] if an entry of the directory has the name.
    /// - [`Fat32Error::NoSpace`] if the directory or the volume is full.
    /// - [`Fat32Error::IoError`] if the directory cannot be read or written.
    pub(crate) fn create(
        &self,
        parent: NodeIndex,
        name: &str,
        directory: bool,
    ) -> Result<NodeIndex, Fat32Error> {
        self.check_writable()?;
        check_name(name)?;
        let parent_directory: Directory = self.directory(parent)?;
        let (existing, taken): (Option<NamedEntry>, BTreeSet<[u8; NAME_LEN]>) =
            self.scan(parent_directory, name, None)?;
        if existing.is_some() {
            return Err(Fat32Error::AlreadyExists);
        }
        let now: i64 = (self.clock)();
        let created: Timestamp = Timestamp::from_unix(now);
        let mut entry: ShortEntry = ShortEntry {
            name: pick_short_name(name, &taken)?,
            attributes: if directory {
                attributes::DIRECTORY
            } else {
                attributes::ARCHIVE
            },
            created,
            accessed: created.date,
            modified: Timestamp {
                hundredths: 0,
                ..created
            },
            ..ShortEntry::default()
        };
        let count: u32 = slot_count(&entry_slots(name, &entry))?;
        // A directory gets its cluster before its parent can grow, so that a parent never grows for
        // a directory that then finds no cluster left.
        let cluster: Option<u32> = directory.then(|| self.volume.allocate(None)).transpose()?;
        let made: Result<u32, Fat32Error> = parent_directory
            .allocate_slots(&self.volume, count)
            .and_then(|first_slot: u32| {
                if let Some(cluster) = cluster {
                    entry.set_first_cluster(self.volume.boot().fat_type(), cluster);
                    self.make_directory(&entry, self.parent_cluster(parent, parent_directory))?;
                }
                Ok(first_slot)
            });
        let first_slot: u32 = match (made, cluster) {
            (Ok(first_slot), _) => first_slot,
            (Err(error), Some(cluster)) => {
                self.volume.free_chain(cluster)?;
                return Err(error);
            },
            (Err(error), None) => return Err(error),
        };
        let offset: usize = self.place(parent_directory, first_slot, &entry_slots(name, &entry))?;
        let mut nodes: RefMut<'_, NodeTable> = self.nodes()?;
        let node: NodeIndex = nodes.find_or_insert(offset, &entry);
        nodes.get_mut(node)?.slots = count;
        drop(nodes);
        self.stamp_directory(parent, now);
        Ok(node)
    }

    /// Removes a file.
    ///
    /// # Description
    ///
    /// The entry of the file goes at once. A file that is open keeps its node and its clusters
    /// until its last handle closes it (see [`Tree::close()`]); otherwise, they go at once too.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::ReadOnly`] if the volume is read-only.
    /// - [`Fat32Error::NotADirectory`] if `parent` is a file.
    /// - [`Fat32Error::NotFound`] if no entry of the directory has the name.
    /// - [`Fat32Error::NotAFile`] if the entry is a directory.
    /// - [`Fat32Error::IoError`] if the directory cannot be read or written.
    pub(crate) fn unlink(&self, parent: NodeIndex, name: &str) -> Result<(), Fat32Error> {
        self.check_writable()?;
        let parent_directory: Directory = self.directory(parent)?;
        let found: NamedEntry = self.find_entry(parent_directory, name)?;
        if found.entry.is_dir() {
            return Err(Fat32Error::NotAFile);
        }
        let fat_type = self.volume.boot().fat_type();
        let node: Option<NodeIndex> = self.nodes()?.find(found.offset);
        let (open, entry): (bool, ShortEntry) = match node {
            Some(node) => {
                let nodes: RefMut<'_, NodeTable> = self.nodes()?;
                let node: &Node = nodes.get(node)?;
                (node.opens > 0, node.entry)
            },
            None => (false, found.entry),
        };
        let first: u32 = entry.first_cluster(fat_type);
        // Check the chain of clusters that go at once first, so that a broken chain changes nothing.
        if !open && first != 0 {
            self.check_chain(first)?;
        }
        parent_directory.free_slots(&self.volume, found.first_slot, found.slot_count)?;
        if let Some(node) = node {
            let mut nodes: RefMut<'_, NodeTable> = self.nodes()?;
            if open {
                nodes.relocate(node, None)?;
            } else {
                nodes.remove(node)?;
            }
        }
        if !open && first != 0 {
            self.volume.free_chain(first)?;
        }
        self.stamp_directory(parent, (self.clock)());
        Ok(())
    }

    /// Removes an empty directory, and frees its clusters.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::ReadOnly`] if the volume is read-only.
    /// - [`Fat32Error::NotADirectory`] if `parent` or the entry is a file.
    /// - [`Fat32Error::NotFound`] if no entry of the directory has the name.
    /// - [`Fat32Error::NotEmpty`] if the directory has entries but `.` and `..`.
    /// - [`Fat32Error::IoError`] if a directory cannot be read or written.
    pub(crate) fn rmdir(&self, parent: NodeIndex, name: &str) -> Result<(), Fat32Error> {
        self.check_writable()?;
        let parent_directory: Directory = self.directory(parent)?;
        let found: NamedEntry = self.find_entry(parent_directory, name)?;
        if !found.entry.is_dir() {
            return Err(Fat32Error::NotADirectory);
        }
        let first: u32 = found.entry.first_cluster(self.volume.boot().fat_type());
        if first == 0 {
            return Err(Fat32Error::IoError);
        }
        self.check_chain(first)?;
        let directory: Directory = Directory::Chain {
            first_cluster: first,
        };
        if !directory.is_empty(&self.volume)? {
            return Err(Fat32Error::NotEmpty);
        }
        parent_directory.free_slots(&self.volume, found.first_slot, found.slot_count)?;
        {
            let mut nodes: RefMut<'_, NodeTable> = self.nodes()?;
            if let Some(index) = nodes.find(found.offset) {
                nodes.remove(index)?;
            }
        }
        self.volume.free_chain(first)?;
        self.stamp_directory(parent, (self.clock)());
        Ok(())
    }

    /// Renames a file or directory, which may move to another directory.
    ///
    /// # Description
    ///
    /// The entry moves to the new name, with a new short name, and keeps its times; its node
    /// follows it. A directory that moves to another directory points its `..` entry at it. An
    /// entry can be renamed to another spelling of its own name, but not to the name of another
    /// entry.
    ///
    /// # Parameters
    ///
    /// - `old_parent`: Node of the directory of the entry.
    /// - `old_name`: Name of the entry.
    /// - `new_parent`: Node of the directory to move the entry to.
    /// - `new_name`: New name of the entry.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::ReadOnly`] if the volume is read-only.
    /// - [`Fat32Error::InvalidPath`] if no entry can have the new name.
    /// - [`Fat32Error::NotADirectory`] if a parent is a file.
    /// - [`Fat32Error::NotFound`] if no entry of the old directory has the old name.
    /// - [`Fat32Error::AlreadyExists`] if another entry of the new directory has the new name.
    /// - [`Fat32Error::InvalidArgument`] if a directory would move into itself or below.
    /// - [`Fat32Error::NoSpace`] if the new directory or the volume is full.
    /// - [`Fat32Error::IoError`] if a directory cannot be read or written.
    pub(crate) fn rename(
        &self,
        old_parent: NodeIndex,
        old_name: &str,
        new_parent: NodeIndex,
        new_name: &str,
    ) -> Result<(), Fat32Error> {
        self.check_writable()?;
        check_name(new_name)?;
        let source: Directory = self.directory(old_parent)?;
        let found: NamedEntry = self.find_entry(source, old_name)?;
        let target: Directory = self.directory(new_parent)?;
        let (existing, taken): (Option<NamedEntry>, BTreeSet<[u8; NAME_LEN]>) =
            self.scan(target, new_name, Some(found.offset))?;
        match existing {
            Some(existing) if existing.offset != found.offset => {
                return Err(Fat32Error::AlreadyExists);
            },
            // The entry already has the name, spelled the same: nothing to do.
            Some(_) if found.name == new_name => return Ok(()),
            _ => {},
        }
        let fat_type = self.volume.boot().fat_type();
        let first: u32 = found.entry.first_cluster(fat_type);
        if found.entry.is_dir() && self.is_within(target, first)? {
            return Err(Fat32Error::InvalidArgument);
        }
        // A directory that moves to another directory gets its `..` entry pointed at it: read the
        // entry before anything changes.
        let dot_dot: Option<(usize, ShortEntry)> = if found.entry.is_dir() && source != target {
            let at: usize = self.volume.boot().cluster_offset(first)? + ENTRY_SIZE;
            Some((at, self.read_short_entry(at, DOT_DOT)?))
        } else {
            None
        };

        let node: Option<NodeIndex> = self.nodes()?.find(found.offset);
        let mut entry: ShortEntry = match node {
            Some(node) => self.entry(node)?,
            None => found.entry,
        };
        entry.name = pick_short_name(new_name, &taken)?;
        entry.case = 0;
        let slots: Vec<[u8; ENTRY_SIZE]> = entry_slots(new_name, &entry);
        let count: u32 = slot_count(&slots)?;
        let offset: usize = if source == target && count <= found.slot_count {
            // An entry that stays in its directory takes the end of its own run of slots, where it
            // fits, so that a full directory can rename it, and its short entry stays where it is.
            let unused: u32 = found.slot_count - count;
            self.place(source, found.first_slot + unused, &slots)?;
            source.free_slots(&self.volume, found.first_slot, unused)?;
            found.offset
        } else {
            // Write the new entry, then free the old one, so that a rename that fails changes
            // nothing.
            let first_slot: u32 = target.allocate_slots(&self.volume, count)?;
            let offset: usize = self.place(target, first_slot, &slots)?;
            source.free_slots(&self.volume, found.first_slot, found.slot_count)?;
            offset
        };
        if let Some(node) = node {
            let mut nodes: RefMut<'_, NodeTable> = self.nodes()?;
            nodes.relocate(node, Some(offset))?;
            let moved: &mut Node = nodes.get_mut(node)?;
            moved.entry = entry;
            moved.slots = count;
        }
        if let Some((at, mut dot_dot)) = dot_dot {
            dot_dot.set_first_cluster(fat_type, self.parent_cluster(new_parent, target));
            self.volume.image().write(at, &dot_dot.encode())?;
        }
        let now: i64 = (self.clock)();
        self.stamp_directory(old_parent, now);
        self.stamp_directory(new_parent, now);
        Ok(())
    }

    /// Finds the entry of a directory that has a name, but the `.` and `..` entries.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::NotFound`] if no such entry has the name.
    /// - [`Fat32Error::IoError`] if the directory cannot be read.
    fn find_entry(&self, directory: Directory, name: &str) -> Result<NamedEntry, Fat32Error> {
        directory
            .find(&self.volume, name)?
            .filter(|entry: &NamedEntry| !entry.is_dot())
            .ok_or(Fat32Error::NotFound)
    }

    /// Walks a directory once, to find the entry that a name names, but the `.` and `..` entries,
    /// and the short names that its entries take, but the entry at `exclude`, if any.
    ///
    /// An entry takes its short name, and its long name if that is a short name too, as lookups find
    /// the entry by either. The whole chain of the directory is walked too, as a new entry may take
    /// slots past its end mark: a chain that loops would give them in clusters that hold entries.
    fn scan(
        &self,
        directory: Directory,
        name: &str,
        exclude: Option<usize>,
    ) -> Result<(Option<NamedEntry>, BTreeSet<[u8; NAME_LEN]>), Fat32Error> {
        if let Directory::Chain { first_cluster } = directory {
            self.check_chain(first_cluster)?;
        }
        let mut existing: Option<NamedEntry> = None;
        let mut taken: BTreeSet<[u8; NAME_LEN]> = BTreeSet::new();
        for entry in directory.entries(&self.volume) {
            let entry: NamedEntry = entry?;
            if Some(entry.offset) != exclude {
                taken.insert(entry.entry.name);
                let basis: Basis = Basis::new(&entry.name);
                if basis.is_exact() {
                    taken.insert(basis.name());
                }
            }
            if existing.is_none() && !entry.is_dot() && entry.is_named(name) {
                existing = Some(entry);
            }
        }
        Ok((existing, taken))
    }

    /// Walks a chain to its end, to check that it is not broken.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::IoError`] if the chain is broken or loops.
    fn check_chain(&self, first: u32) -> Result<(), Fat32Error> {
        self.volume
            .chain(first)
            .try_for_each(|cluster: Result<u32, Fat32Error>| cluster.map(|_: u32| ()))
    }

    /// Writes the slots of an entry, from a run of free slots of a directory or the end of its own
    /// run. A short entry without long entries frees the long entry right before it first, if any,
    /// whose long name it would take if other implementations left it without its short entry.
    ///
    /// # Returns
    ///
    /// The offset of the short entry, which is the last slot.
    fn place(
        &self,
        directory: Directory,
        first_slot: u32,
        slots: &[[u8; ENTRY_SIZE]],
    ) -> Result<usize, Fat32Error> {
        if let (1, Some(before)) = (slots.len(), first_slot.checked_sub(1)) {
            let at: usize = directory
                .slots(&self.volume)
                .nth(before as usize)
                .ok_or(Fat32Error::IoError)??;
            if matches!(Entry::decode(&self.volume.image().read_array(at)?), Entry::Long(_)) {
                self.volume.image().write(at, &[FREE])?;
            }
        }
        directory.write_slots(&self.volume, first_slot, slots)?;
        let last: usize = first_slot as usize + slots.len() - 1;
        directory
            .slots(&self.volume)
            .nth(last)
            .ok_or(Fat32Error::IoError)?
    }

    /// Zeroes the first cluster of a new directory, and writes its `.` and `..` entries.
    fn make_directory(&self, entry: &ShortEntry, parent_cluster: u32) -> Result<(), Fat32Error> {
        let fat_type = self.volume.boot().fat_type();
        let cluster: u32 = entry.first_cluster(fat_type);
        let offset: usize = self.volume.boot().cluster_offset(cluster)?;
        let size: usize = self.volume.boot().cluster_size() as usize;
        self.volume.image().fill(offset, size, 0)?;
        let dot: ShortEntry = ShortEntry {
            name: DOT,
            ..*entry
        };
        let mut dot_dot: ShortEntry = ShortEntry {
            name: DOT_DOT,
            ..*entry
        };
        dot_dot.set_first_cluster(fat_type, parent_cluster);
        self.volume.image().write(offset, &dot.encode())?;
        self.volume
            .image()
            .write(offset + ENTRY_SIZE, &dot_dot.encode())
    }

    /// Reads the short entry at an offset, which must have a given short name.
    fn read_short_entry(
        &self,
        offset: usize,
        name: [u8; NAME_LEN],
    ) -> Result<ShortEntry, Fat32Error> {
        match Entry::decode(&self.volume.image().read_array(offset)?) {
            Entry::Short(entry) if entry.name == name => Ok(entry),
            _ => Err(Fat32Error::IoError),
        }
    }

    /// Returns the cluster that the `..` entries of the directories of a directory hold: 0 for the
    /// root directory, and its first cluster otherwise.
    fn parent_cluster(&self, parent: NodeIndex, directory: Directory) -> u32 {
        match directory {
            Directory::Chain { first_cluster } if parent != ROOT => first_cluster,
            _ => 0,
        }
    }

    /// Returns whether a directory is, or is below, the directory that starts at a cluster, which
    /// it tells by following the `..` entries up to the root directory.
    fn is_within(&self, directory: Directory, ancestor: u32) -> Result<bool, Fat32Error> {
        let root: Directory = Directory::root(&self.volume);
        let fat_type = self.volume.boot().fat_type();
        let mut current: Directory = directory;
        for _ in 0..self.volume.boot().cluster_count() {
            let Directory::Chain { first_cluster } = current else {
                return Ok(false);
            };
            if current == root {
                return Ok(false);
            }
            if first_cluster == ancestor {
                return Ok(true);
            }
            let at: usize = self.volume.boot().cluster_offset(first_cluster)? + ENTRY_SIZE;
            current = match self.read_short_entry(at, DOT_DOT)?.first_cluster(fat_type) {
                0 => root,
                parent => Directory::Chain {
                    first_cluster: parent,
                },
            };
        }
        Err(Fat32Error::IoError)
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Fails with [`Fat32Error::InvalidPath`] if no entry can have a name.
fn check_name(name: &str) -> Result<(), Fat32Error> {
    if matches!(name, "." | "..") || !is_entry_name(name) {
        return Err(Fat32Error::InvalidPath);
    }
    Ok(())
}

/// Picks the short name of a long name, which no entry of the directory takes.
///
/// # Errors
///
/// - [`Fat32Error::NoSpace`] if every numeric tail is taken.
fn pick_short_name(
    name: &str,
    taken: &BTreeSet<[u8; NAME_LEN]>,
) -> Result<[u8; NAME_LEN], Fat32Error> {
    let basis: Basis = Basis::new(name);
    if basis.is_exact() && !taken.contains(&basis.name()) {
        return Ok(basis.name());
    }
    (1..)
        .map_while(|number: u32| basis.with_tail(number))
        .find(|short: &[u8; NAME_LEN]| !taken.contains(short))
        .ok_or(Fat32Error::NoSpace)
}

/// Returns the slots of an entry: the long entries of its name, if its short name is not its name,
/// and its short entry.
fn entry_slots(name: &str, entry: &ShortEntry) -> Vec<[u8; ENTRY_SIZE]> {
    let mut slots: Vec<[u8; ENTRY_SIZE]> = Vec::new();
    if short_name::decode(&entry.name, entry.case) != name {
        let units: Vec<u16> = name.encode_utf16().collect();
        slots.extend(long_entries(&units, checksum(&entry.name)).map(|long| long.encode()));
    }
    slots.push(entry.encode());
    slots
}

/// Returns the number of slots of an entry, which has at most 21.
fn slot_count(slots: &[[u8; ENTRY_SIZE]]) -> Result<u32, Fat32Error> {
    u32::try_from(slots.len()).map_err(|_| Fat32Error::InvalidPath)
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(all(test, feature = "std"))]
#[allow(clippy::expect_used)]
mod tests;
