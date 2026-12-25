// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Nodes of FAT file systems.
//!
//! A node stands for a file or directory that was looked up. It keeps the short entry of the file in
//! memory, and where the entry is in the image, which tells the file apart from every other file: FAT
//! has no hard links, so each file has one short entry, which only a rename moves. The node keeps its
//! number when its entry moves, so the number identifies the file, as an inode number does, for as
//! long as the file exists. Numbers are never given twice by a table.
//!
//! A file that is removed while it is open keeps its node, which is then detached from any entry,
//! until it is closed.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    error::Fat32Error,
    fat::dir_entry::ShortEntry,
};
use ::alloc::{
    collections::BTreeMap,
    vec,
    vec::Vec,
};

//==================================================================================================
// Constants
//==================================================================================================

/// Node of the root directory, which has no entry.
pub(crate) const ROOT: NodeIndex = NodeIndex(0);

/// Number of the root directory.
pub(crate) const ROOT_NUMBER: u64 = 1;

//==================================================================================================
// Structures
//==================================================================================================

/// Index of a node in its table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct NodeIndex(u32);

/// A file or directory that was looked up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Node {
    /// Number of the node, which no other node of its table ever had.
    pub(crate) number: u64,
    /// Short entry of the file, which the node keeps up to date.
    pub(crate) entry: ShortEntry,
    /// Offset of the short entry in the image, or `None` if the file has no entry: the root
    /// directory, and a file that was removed while it is open.
    pub(crate) location: Option<usize>,
    /// Number of slots that the entry of the file takes in its directory, its long entries and its
    /// short entry, which the walks of the directory tell, none for the root directory.
    pub(crate) slots: u32,
    /// Number of open handles of the file.
    pub(crate) opens: u32,
    /// Number of times that the chain of the file was cut, which moves the readers of the file
    /// back to the start of the chain.
    pub(crate) generation: u32,
}

/// The nodes of a file system.
#[derive(Debug)]
pub(crate) struct NodeTable {
    /// Nodes by index, of which `None` are free.
    nodes: Vec<Option<Node>>,
    /// Free indexes.
    free: Vec<u32>,
    /// Indexes of the nodes by the offset of their short entry.
    by_location: BTreeMap<usize, NodeIndex>,
    /// Number of the next node.
    next_number: u64,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl NodeTable {
    /// Creates a table that holds the node of the root directory, of the given entry.
    pub(crate) fn new(root: ShortEntry) -> Self {
        Self {
            nodes: vec![Some(Node {
                number: ROOT_NUMBER,
                entry: root,
                location: None,
                slots: 0,
                opens: 0,
                generation: 0,
            })],
            free: Vec::new(),
            by_location: BTreeMap::new(),
            next_number: ROOT_NUMBER + 1,
        }
    }

    /// Returns a node.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::IoError`] if the node does not exist.
    pub(crate) fn get(&self, index: NodeIndex) -> Result<&Node, Fat32Error> {
        self.nodes
            .get(index.0 as usize)
            .and_then(Option::as_ref)
            .ok_or(Fat32Error::IoError)
    }

    /// Returns a node, which can be changed.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::IoError`] if the node does not exist.
    pub(crate) fn get_mut(&mut self, index: NodeIndex) -> Result<&mut Node, Fat32Error> {
        self.nodes
            .get_mut(index.0 as usize)
            .and_then(Option::as_mut)
            .ok_or(Fat32Error::IoError)
    }

    /// Returns the node of the file whose short entry is at an offset, if the file has one.
    pub(crate) fn find(&self, location: usize) -> Option<NodeIndex> {
        self.by_location.get(&location).copied()
    }

    /// Returns the node of the file whose short entry is at an offset, which it creates if the file
    /// has none yet.
    ///
    /// # Parameters
    ///
    /// - `location`: Offset of the short entry in the image.
    /// - `entry`: The short entry, which a new node keeps.
    ///
    /// # Returns
    ///
    /// The index of the node.
    pub(crate) fn find_or_insert(&mut self, location: usize, entry: &ShortEntry) -> NodeIndex {
        if let Some(&index) = self.by_location.get(&location) {
            return index;
        }
        let node: Node = Node {
            number: self.next_number,
            entry: *entry,
            location: Some(location),
            slots: 0,
            opens: 0,
            generation: 0,
        };
        self.next_number += 1;
        let index: NodeIndex = match self.free.pop() {
            Some(free) => {
                self.nodes[free as usize] = Some(node);
                NodeIndex(free)
            },
            None => {
                // A table holds fewer nodes than an image holds short entries, which `u32` counts.
                self.nodes.push(Some(node));
                NodeIndex(u32::try_from(self.nodes.len() - 1).unwrap_or(u32::MAX))
            },
        };
        self.by_location.insert(location, index);
        index
    }

    /// Moves a node to another short entry, or detaches it from its entry.
    ///
    /// # Parameters
    ///
    /// - `index`: Index of the node.
    /// - `location`: Offset of the new short entry of the node, or `None` to detach it.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::IoError`] if the node does not exist, or if another node is at `location`.
    pub(crate) fn relocate(
        &mut self,
        index: NodeIndex,
        location: Option<usize>,
    ) -> Result<(), Fat32Error> {
        let taken = |location: usize| {
            self.by_location
                .get(&location)
                .is_some_and(|&at| at != index)
        };
        if location.is_some_and(taken) {
            return Err(Fat32Error::IoError);
        }
        let node: &mut Node = self.get_mut(index)?;
        let old: Option<usize> = ::core::mem::replace(&mut node.location, location);
        if let Some(old) = old {
            self.by_location.remove(&old);
        }
        if let Some(location) = location {
            self.by_location.insert(location, index);
        }
        Ok(())
    }

    /// Removes a node, other than the root.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::IoError`] if the node does not exist, or is the root.
    pub(crate) fn remove(&mut self, index: NodeIndex) -> Result<(), Fat32Error> {
        if index == ROOT {
            return Err(Fat32Error::IoError);
        }
        let node: Node = self
            .nodes
            .get_mut(index.0 as usize)
            .and_then(Option::take)
            .ok_or(Fat32Error::IoError)?;
        if let Some(location) = node.location {
            self.by_location.remove(&location);
        }
        self.free.push(index.0);
        Ok(())
    }
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(all(test, feature = "std"))]
#[allow(clippy::expect_used)]
mod tests;
