// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Files and directories of FAT volumes.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    error::Fat32Error,
    fat::{
        dir_entry::{
            attributes,
            ShortEntry,
        },
        directory::{
            Directory,
            NamedEntry,
        },
        node::{
            Node,
            NodeIndex,
            NodeTable,
            ROOT,
        },
        short_name,
        table::ClusterEntry,
        timestamp::date_to_unix,
        volume::Volume,
    },
};
use ::alloc::{
    string::String,
    vec::Vec,
};
use ::core::cell::{
    RefCell,
    RefMut,
};

//==================================================================================================
// Structures
//==================================================================================================

/// The files and directories of a FAT volume.
///
/// # Description
///
/// A tree looks files and directories up by path, and gives a node to each that it finds (see
/// [`crate::fat::node`]), whose number identifies it. Open handles of files keep the nodes of their
/// files, and read them through their nodes, which follow their entries wherever these move.
///
/// The methods of a tree take shared references, as handles of files share their tree. The tree
/// keeps its nodes in a [`RefCell`], which its methods borrow for short spans that call nothing that
/// borrows it again; a borrow that fails anyway fails with [`Fat32Error::IoError`].
///
/// A tree reads the time to stamp the entries that it writes from a clock, which returns the
/// current time in seconds since the Unix epoch.
#[derive(Debug)]
pub(crate) struct Tree {
    /// Volume of the tree.
    volume: Volume,
    /// Nodes of the files and directories that were looked up.
    nodes: RefCell<NodeTable>,
    /// Clock that stamps the entries that the tree writes.
    clock: fn() -> i64,
}

/// Metadata of a file or directory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct NodeStat {
    /// Number of the node, which identifies the file while it exists.
    pub(crate) number: u64,
    /// Whether the node is a directory.
    pub(crate) is_dir: bool,
    /// Size in bytes, which is 0 for a directory.
    pub(crate) size: u64,
    /// Day of the last access, in seconds since the Unix epoch.
    pub(crate) accessed: i64,
    /// Time of the last modification, in seconds since the Unix epoch.
    pub(crate) modified: i64,
    /// Time of creation, in seconds since the Unix epoch.
    pub(crate) created: i64,
}

/// A file or directory of a directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Listing {
    /// Name of the entry: its long name, or its short name if it has none.
    pub(crate) name: String,
    /// Metadata of the entry.
    pub(crate) stat: NodeStat,
}

/// Where a reader of a file was last in the chain of the file, so that it reads on from there
/// without walking the chain from its start.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Cursor {
    /// First cluster of the chain, or 0 if the cursor is not set.
    first: u32,
    /// Generation of the node of the file when the cursor was set (see [`Node::generation`]).
    generation: u32,
    /// Index of a cluster in the chain.
    index: u32,
    /// The cluster.
    cluster: u32,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl Tree {
    /// Creates the tree of a volume, whose entries a clock stamps.
    pub(crate) fn new(volume: Volume, clock: fn() -> i64) -> Self {
        let root: ShortEntry = ShortEntry {
            attributes: attributes::DIRECTORY,
            ..ShortEntry::default()
        };
        Self {
            volume,
            nodes: RefCell::new(NodeTable::new(root)),
            clock,
        }
    }

    /// Returns the volume of the tree.
    pub(crate) fn volume(&self) -> &Volume {
        &self.volume
    }

    /// Looks a path up.
    ///
    /// # Parameters
    ///
    /// - `path`: Path relative to the root directory, whose components are separated by slashes and
    ///   are names of entries, which are compared as [`Directory::find()`] compares them.
    ///
    /// # Returns
    ///
    /// The node of the file or directory.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::NotFound`] if a component names no entry.
    /// - [`Fat32Error::NotADirectory`] if a component other than the last names a file.
    /// - [`Fat32Error::InvalidPath`] if a component is `.` or `..`.
    /// - [`Fat32Error::IoError`] if a directory cannot be read.
    pub(crate) fn lookup(&self, path: &str) -> Result<NodeIndex, Fat32Error> {
        let mut node: NodeIndex = ROOT;
        for name in path.split('/').filter(|name: &&str| !name.is_empty()) {
            if matches!(name, "." | "..") {
                return Err(Fat32Error::InvalidPath);
            }
            let found: NamedEntry = self
                .directory(node)?
                .find(&self.volume, name)?
                .ok_or(Fat32Error::NotFound)?;
            let mut nodes: RefMut<'_, NodeTable> = self.nodes()?;
            node = nodes.find_or_insert(found.offset, &found.entry);
            nodes.get_mut(node)?.slots = found.slot_count;
        }
        Ok(node)
    }

    /// Returns the metadata of a node.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::IoError`] if the node does not exist.
    pub(crate) fn stat(&self, node: NodeIndex) -> Result<NodeStat, Fat32Error> {
        Ok(stat_of(self.nodes()?.get(node)?))
    }

    /// Returns the number of slots that the entry of a node takes in its directory: its long entries
    /// and its short entry, none for the root directory.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::IoError`] if the node does not exist.
    pub(crate) fn slots(&self, node: NodeIndex) -> Result<u32, Fat32Error> {
        Ok(self.nodes()?.get(node)?.slots)
    }

    /// Lists the files and directories of a directory, but `.` and `..`, which get nodes.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::NotADirectory`] if the node is a file.
    /// - [`Fat32Error::IoError`] if the directory cannot be read.
    pub(crate) fn read_dir(&self, node: NodeIndex) -> Result<Vec<Listing>, Fat32Error> {
        let mut listings: Vec<Listing> = Vec::new();
        for entry in self.directory(node)?.entries(&self.volume) {
            let entry: NamedEntry = entry?;
            if entry.is_dot() {
                continue;
            }
            let mut nodes: RefMut<'_, NodeTable> = self.nodes()?;
            let index: NodeIndex = nodes.find_or_insert(entry.offset, &entry.entry);
            nodes.get_mut(index)?.slots = entry.slot_count;
            listings.push(Listing {
                stat: stat_of(nodes.get(index)?),
                name: entry.name,
            });
        }
        Ok(listings)
    }

    /// Returns the canonical spelling of a path, in which each component that names an entry is the
    /// name of the entry: its long name, or its short name if it has none, or if no path spells its
    /// long name (see [`NamedEntry::exact`]).
    ///
    /// The paths that name an entry by its short name, or in another case of ASCII letters, thus
    /// have one spelling. The component that names no entry, if any, and those that follow it keep
    /// their spelling.
    pub(crate) fn canonical_path(&self, path: &str) -> String {
        let mut parts: Vec<String> = Vec::new();
        let mut directory: Option<Directory> = Some(Directory::root(&self.volume));
        let mut components = path.split('/').filter(|name: &&str| !name.is_empty());
        for component in components.by_ref() {
            let found: Option<NamedEntry> = directory
                .take()
                .and_then(|directory: Directory| directory.find(&self.volume, component).ok())
                .flatten();
            let Some(found) = found else {
                parts.push(String::from(component));
                break;
            };
            // Like `lookup()`, resolve nothing in a directory without a cluster, which is broken.
            if found.entry.is_dir() && found.entry.first_cluster(self.volume.boot().fat_type()) != 0
            {
                directory = Some(Directory::of(&self.volume, &found.entry));
            }
            parts.push(if found.exact {
                found.name
            } else {
                short_name::decode(&found.entry.name, found.entry.case)
            });
        }
        parts.extend(components.map(String::from));
        parts.join("/")
    }

    /// Reads data of a file.
    ///
    /// # Parameters
    ///
    /// - `node`: Node of the file.
    /// - `offset`: Offset in the file of the first byte to read.
    /// - `buf`: Buffer that receives the data.
    /// - `cursor`: Cursor of the reader, which the read moves to where it ends.
    ///
    /// # Returns
    ///
    /// The number of bytes read, which is 0 at the end of the file.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::NotAFile`] if the node is a directory.
    /// - [`Fat32Error::IoError`] if the node does not exist, or if the chain of the file is shorter
    ///   than its size.
    pub(crate) fn read_at(
        &self,
        node: NodeIndex,
        offset: u64,
        buf: &mut [u8],
        cursor: &mut Cursor,
    ) -> Result<usize, Fat32Error> {
        let (entry, generation): (ShortEntry, u32) = self.file(node)?;
        let size: u64 = u64::from(entry.size);
        if offset >= size {
            return Ok(0);
        }
        // The rest of the file has fewer than 4 GiB, so it fits in `usize` if it is shorter than
        // the buffer.
        let len: usize =
            usize::try_from(size - offset).map_or(buf.len(), |rest| rest.min(buf.len()));
        let first: u32 = entry.first_cluster(self.volume.boot().fat_type());
        self.pieces(
            first,
            generation,
            offset,
            len,
            cursor,
            |at: usize, done: usize, count: usize| {
                self.volume.image().read(at, &mut buf[done..done + count])
            },
        )?;
        Ok(len)
    }

    /// Returns where the data of a file is in the image, if it is contiguous.
    ///
    /// # Returns
    ///
    /// The address and the size of the data, or `None` if the file is empty, or is a directory, or
    /// if its clusters do not follow each other.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::IoError`] if the node does not exist, or if the chain of the file is shorter
    ///   than its size.
    pub(crate) fn raw_region(
        &self,
        node: NodeIndex,
    ) -> Result<Option<(*const u8, usize)>, Fat32Error> {
        let entry: ShortEntry = self.entry(node)?;
        if entry.is_dir() || entry.size == 0 {
            return Ok(None);
        }
        let size: usize = entry.size as usize;
        let first: u32 = entry.first_cluster(self.volume.boot().fat_type());
        let count: usize = size.div_ceil(self.volume.boot().cluster_size() as usize);
        let mut clusters: usize = 0;
        for cluster in self.volume.chain(first).take(count) {
            if cluster? != first + clusters as u32 {
                return Ok(None);
            }
            clusters += 1;
        }
        if clusters < count {
            return Err(Fat32Error::IoError);
        }
        let offset: usize = self.volume.boot().cluster_offset(first)?;
        Ok(Some((self.volume.image().as_ptr(offset, size)?, size)))
    }

    /// Counts a handle that opens a file.
    ///
    /// Only files have handles: removing a directory does not wait for any.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::IoError`] if the node does not exist.
    /// - [`Fat32Error::NotAFile`] if the node is a directory.
    /// - [`Fat32Error::TooManyOpenFiles`] if the node has as many handles as it can count.
    pub(crate) fn open(&self, node: NodeIndex) -> Result<(), Fat32Error> {
        let mut nodes: RefMut<'_, NodeTable> = self.nodes()?;
        let node: &mut Node = nodes.get_mut(node)?;
        if node.entry.is_dir() {
            return Err(Fat32Error::NotAFile);
        }
        node.opens = node
            .opens
            .checked_add(1)
            .ok_or(Fat32Error::TooManyOpenFiles)?;
        Ok(())
    }

    /// Stops counting a handle that opened a node.
    ///
    /// The last handle of a file that was removed while it was open frees the file: its node and its
    /// clusters.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::IoError`] if the node does not exist, or has no handle, or if the chain of a
    ///   removed file is broken.
    pub(crate) fn close(&self, index: NodeIndex) -> Result<(), Fat32Error> {
        let removed: Option<u32> = {
            let mut nodes: RefMut<'_, NodeTable> = self.nodes()?;
            let node: &mut Node = nodes.get_mut(index)?;
            node.opens = node.opens.checked_sub(1).ok_or(Fat32Error::IoError)?;
            if node.opens > 0 || node.location.is_some() || index == ROOT {
                None
            } else {
                let first: u32 = node.entry.first_cluster(self.volume.boot().fat_type());
                nodes.remove(index)?;
                Some(first)
            }
        };
        match removed {
            Some(first) if first != 0 => self.volume.free_chain(first),
            _ => Ok(()),
        }
    }

    /// Returns true if closing a handle of a node frees the node: if the handle is the last one of a
    /// file that was removed while it was open.
    pub(crate) fn frees_on_close(&self, index: NodeIndex) -> bool {
        let Ok(nodes) = self.nodes() else {
            return false;
        };
        nodes
            .get(index)
            .is_ok_and(|node: &Node| node.opens == 1 && node.location.is_none() && index != ROOT)
    }

    /// Borrows the nodes.
    fn nodes(&self) -> Result<RefMut<'_, NodeTable>, Fat32Error> {
        self.nodes.try_borrow_mut().map_err(|_| Fat32Error::IoError)
    }

    /// Returns a copy of the short entry of a node.
    fn entry(&self, node: NodeIndex) -> Result<ShortEntry, Fat32Error> {
        Ok(self.nodes()?.get(node)?.entry)
    }

    /// Returns a copy of the short entry of a file, and the generation of its node.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::NotAFile`] if the node is a directory.
    /// - [`Fat32Error::IoError`] if the node does not exist.
    fn file(&self, node: NodeIndex) -> Result<(ShortEntry, u32), Fat32Error> {
        let nodes: RefMut<'_, NodeTable> = self.nodes()?;
        let node: &Node = nodes.get(node)?;
        if node.entry.is_dir() {
            return Err(Fat32Error::NotAFile);
        }
        Ok((node.entry, node.generation))
    }

    /// Calls a function on each piece of a range of a file that lies in one cluster, in order.
    ///
    /// # Parameters
    ///
    /// - `first`: First cluster of the file.
    /// - `generation`: Generation of the node of the file.
    /// - `offset`: Offset of the range in the file.
    /// - `len`: Length of the range, whose clusters the chain of the file must have.
    /// - `cursor`: Cursor of the caller, which ends at the last piece.
    /// - `f`: Function called with the offset of the piece in the image, the offset of the piece in
    ///   the range, and its length.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::IoError`] if the chain is shorter than the range.
    /// - Any error that `f` returns, which stops the walk.
    fn pieces(
        &self,
        first: u32,
        generation: u32,
        offset: u64,
        len: usize,
        cursor: &mut Cursor,
        mut f: impl FnMut(usize, usize, usize) -> Result<(), Fat32Error>,
    ) -> Result<(), Fat32Error> {
        let cluster_size: u64 = u64::from(self.volume.boot().cluster_size());
        let mut done: usize = 0;
        while done < len {
            let position: u64 = offset + done as u64;
            let index: u32 =
                u32::try_from(position / cluster_size).map_err(|_| Fat32Error::IoError)?;
            let within: usize = (position % cluster_size) as usize;
            let cluster: u32 = self.cluster_at(first, generation, index, cursor)?;
            let count: usize = (cluster_size as usize - within).min(len - done);
            f(self.volume.boot().cluster_offset(cluster)? + within, done, count)?;
            done += count;
        }
        Ok(())
    }

    /// Returns the directory of a node.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::NotADirectory`] if the node is a file.
    /// - [`Fat32Error::IoError`] if the node does not exist, or is a directory without a cluster.
    fn directory(&self, node: NodeIndex) -> Result<Directory, Fat32Error> {
        if node == ROOT {
            return Ok(Directory::root(&self.volume));
        }
        let entry: ShortEntry = self.entry(node)?;
        if !entry.is_dir() {
            return Err(Fat32Error::NotADirectory);
        }
        match entry.first_cluster(self.volume.boot().fat_type()) {
            0 => Err(Fat32Error::IoError),
            first_cluster => Ok(Directory::Chain { first_cluster }),
        }
    }

    /// Returns the cluster at an index of a chain, which it walks from a cursor when it can, and
    /// moves the cursor there.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::IoError`] if the chain is shorter, or if the cluster is not in a chain, or if
    ///   the index is not below the number of clusters of the volume, which no chain reaches.
    fn cluster_at(
        &self,
        first: u32,
        generation: u32,
        index: u32,
        cursor: &mut Cursor,
    ) -> Result<u32, Fat32Error> {
        if index >= self.volume.boot().cluster_count() {
            return Err(Fat32Error::IoError);
        }
        let valid: bool = cursor.first == first && cursor.generation == generation && first != 0;
        if valid && cursor.index == index {
            return Ok(cursor.cluster);
        }
        let (mut at, mut cluster): (u32, u32) = if valid && cursor.index < index {
            (cursor.index, cursor.cluster)
        } else {
            (0, first)
        };
        while at < index {
            cluster = self
                .volume
                .next_cluster(cluster)?
                .ok_or(Fat32Error::IoError)?;
            at += 1;
        }
        // The walk checked the clusters before this one: check that this one is in a chain too.
        if !matches!(self.volume.entry(cluster)?, ClusterEntry::Next(_) | ClusterEntry::End) {
            return Err(Fat32Error::IoError);
        }
        *cursor = Cursor {
            first,
            generation,
            index,
            cluster,
        };
        Ok(cluster)
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Returns the metadata of a node.
fn stat_of(node: &Node) -> NodeStat {
    let is_dir: bool = node.entry.is_dir();
    NodeStat {
        number: node.number,
        is_dir,
        size: if is_dir {
            0
        } else {
            u64::from(node.entry.size)
        },
        accessed: date_to_unix(node.entry.accessed),
        modified: node.entry.modified.to_unix(),
        created: node.entry.created.to_unix(),
    }
}

//==================================================================================================
// Modules
//==================================================================================================

mod namespace;
mod write;

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(all(test, feature = "std"))]
#[allow(clippy::expect_used)]
mod tests;
