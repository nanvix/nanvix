// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Writes to the files and directories of FAT volumes.
//!
//! A write goes through the node of its file, which keeps the short entry of the file and writes it
//! back to where the entry is in the image, so that the size, the first cluster and the timestamps of
//! the file stay right wherever a rename moved its entry. A file that was removed while it is open
//! has no entry, and its node alone keeps them.

//==================================================================================================
// Imports
//==================================================================================================

use super::{
    Cursor,
    Tree,
};
use crate::{
    error::Fat32Error,
    fat::{
        dir_entry::{
            attributes,
            ShortEntry,
        },
        node::{
            Node,
            NodeIndex,
            NodeTable,
        },
        timestamp::Timestamp,
        MAX_FILE_SIZE,
    },
};
use ::core::cell::RefMut;

//==================================================================================================
// Implementations
//==================================================================================================

impl Tree {
    /// Writes data to a file.
    ///
    /// # Description
    ///
    /// The file grows as the write needs, and the bytes between its end and the start of the write,
    /// if any, read as zeros. The write stamps the file as modified now. If the volume fills up, the
    /// write stops at the end of the last cluster that the file could get.
    ///
    /// # Parameters
    ///
    /// - `node`: Node of the file.
    /// - `offset`: Offset in the file of the first byte to write.
    /// - `data`: Data to write.
    /// - `cursor`: Cursor of the writer, which the write moves to where it ends.
    ///
    /// # Returns
    ///
    /// The number of bytes written, which is less than the size of `data` if the volume fills up or
    /// if the file reaches its largest size, [`MAX_FILE_SIZE`].
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::ReadOnly`] if the volume is read-only.
    /// - [`Fat32Error::NotAFile`] if the node is a directory.
    /// - [`Fat32Error::FileTooLarge`] if `offset` is not below [`MAX_FILE_SIZE`].
    /// - [`Fat32Error::NoSpace`] if the volume is full before any byte could be written.
    /// - [`Fat32Error::IoError`] if the node does not exist, or if the chain of the file is broken.
    pub(crate) fn write_at(
        &self,
        node: NodeIndex,
        offset: u64,
        data: &[u8],
        cursor: &mut Cursor,
    ) -> Result<usize, Fat32Error> {
        self.check_writable()?;
        let (mut entry, generation): (ShortEntry, u32) = self.file(node)?;
        if data.is_empty() {
            return Ok(0);
        }
        if offset >= MAX_FILE_SIZE {
            return Err(Fat32Error::FileTooLarge);
        }
        let size: u64 = u64::from(entry.size);
        let wanted: u64 = offset.saturating_add(data.len() as u64).min(MAX_FILE_SIZE);
        // Only a write that extends the file walks to the end of its chain, to grow it.
        let end: u64 = if wanted <= size {
            wanted
        } else {
            wanted.min(self.grow(&mut entry, generation, wanted, cursor)?)
        };
        if end <= offset {
            // Give the clusters that the file got for nothing back.
            self.cut(node, &mut entry, size)?;
            self.store(node, entry)?;
            return Err(Fat32Error::NoSpace);
        }
        let first: u32 = entry.first_cluster(self.volume.boot().fat_type());
        self.zero(first, generation, size, offset, cursor)?;
        // The write ends below `MAX_FILE_SIZE`, so its length fits in `usize`.
        let len: usize = (end - offset) as usize;
        self.pieces(
            first,
            generation,
            offset,
            len,
            cursor,
            |at: usize, done: usize, count: usize| {
                self.volume.image().write(at, &data[done..done + count])
            },
        )?;
        entry.size = u32::try_from(size.max(end)).map_err(|_| Fat32Error::FileTooLarge)?;
        self.stamp(&mut entry);
        self.store(node, entry)?;
        Ok(len)
    }

    /// Sets the size of a file.
    ///
    /// # Description
    ///
    /// A file that shrinks frees the clusters that it no longer needs, and a file that grows gets
    /// clusters, and its new bytes read as zeros. A file whose size changes is stamped as modified
    /// now.
    ///
    /// # Parameters
    ///
    /// - `node`: Node of the file.
    /// - `len`: New size of the file.
    /// - `cursor`: Cursor of the caller.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::ReadOnly`] if the volume is read-only.
    /// - [`Fat32Error::NotAFile`] if the node is a directory.
    /// - [`Fat32Error::FileTooLarge`] if `len` is larger than [`MAX_FILE_SIZE`].
    /// - [`Fat32Error::NoSpace`] if the volume has not enough free clusters, in which case the file
    ///   keeps its size.
    /// - [`Fat32Error::IoError`] if the node does not exist, or if the chain of the file is broken.
    pub(crate) fn set_len(
        &self,
        node: NodeIndex,
        len: u64,
        cursor: &mut Cursor,
    ) -> Result<(), Fat32Error> {
        self.check_writable()?;
        let (mut entry, generation): (ShortEntry, u32) = self.file(node)?;
        let size: u64 = u64::from(entry.size);
        let new_size: u32 = u32::try_from(len).map_err(|_| Fat32Error::FileTooLarge)?;
        if len < size {
            self.cut(node, &mut entry, len)?;
        } else if len > size {
            if self.grow(&mut entry, generation, len, cursor)? < len {
                self.cut(node, &mut entry, size)?;
                self.store(node, entry)?;
                return Err(Fat32Error::NoSpace);
            }
            let first: u32 = entry.first_cluster(self.volume.boot().fat_type());
            self.zero(first, generation, size, len, cursor)?;
        } else {
            return Ok(());
        }
        entry.size = new_size;
        self.stamp(&mut entry);
        self.store(node, entry)
    }

    /// Sets the time of the last access and the time of the last modification of a file or
    /// directory.
    ///
    /// # Description
    ///
    /// The times are clamped to the range of FAT timestamps, and stored at their resolutions: the
    /// day for the access, and 2 s for the modification. The root directory, which has no entry,
    /// keeps them in memory only.
    ///
    /// # Parameters
    ///
    /// - `node`: Node of the file or directory.
    /// - `accessed`: Time of the last access, in seconds since the Unix epoch, or `None` to keep it.
    /// - `modified`: Time of the last modification, in seconds since the Unix epoch, or `None` to
    ///   keep it.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::ReadOnly`] if the volume is read-only.
    /// - [`Fat32Error::IoError`] if the node does not exist.
    pub(crate) fn set_times(
        &self,
        node: NodeIndex,
        accessed: Option<i64>,
        modified: Option<i64>,
    ) -> Result<(), Fat32Error> {
        self.check_writable()?;
        let mut entry: ShortEntry = self.entry(node)?;
        if let Some(secs) = accessed {
            entry.accessed = Timestamp::from_unix(secs).date;
        }
        if let Some(secs) = modified {
            entry.modified = modification_time(secs);
        }
        self.store(node, entry)
    }

    /// Updates the short entry of a node, and writes it where it is in the image, if it has a place.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::IoError`] if the node does not exist.
    /// - [`Fat32Error::ReadOnly`] if the volume is read-only.
    pub(super) fn store(&self, node: NodeIndex, entry: ShortEntry) -> Result<(), Fat32Error> {
        let mut nodes: RefMut<'_, NodeTable> = self.nodes()?;
        let node: &mut Node = nodes.get_mut(node)?;
        if let Some(location) = node.location {
            self.volume.image().write(location, &entry.encode())?;
        }
        node.entry = entry;
        Ok(())
    }

    /// Stamps a directory whose entries changed as modified.
    ///
    /// # Description
    ///
    /// The operations that change entries call this last, once the change is complete, so that one
    /// that fails stamps nothing. From then on the change stands, so this does not report that the
    /// time could not be written to the entry of the directory, which would make the operation look
    /// failed: the node of the directory still keeps the time, as that of the root directory, which
    /// has no entry, always does.
    ///
    /// # Parameters
    ///
    /// - `directory`: Node of the directory.
    /// - `now`: Time of the change, in seconds since the Unix epoch.
    pub(super) fn stamp_directory(&self, directory: NodeIndex, now: i64) {
        let Ok(mut nodes) = self.nodes() else {
            return;
        };
        let Ok(node) = nodes.get_mut(directory) else {
            return;
        };
        node.entry.modified = modification_time(now);
        if let Some(location) = node.location {
            let _ = self.volume.image().write(location, &node.entry.encode());
        }
    }

    /// Fails with [`Fat32Error::ReadOnly`] if the volume is read-only.
    pub(super) fn check_writable(&self) -> Result<(), Fat32Error> {
        if self.volume.image().is_writable() {
            Ok(())
        } else {
            Err(Fat32Error::ReadOnly)
        }
    }

    /// Stamps a short entry as modified now.
    fn stamp(&self, entry: &mut ShortEntry) {
        entry.modified = modification_time((self.clock)());
        entry.attributes |= attributes::ARCHIVE;
    }

    /// Grows the chain of a file until it covers a number of bytes, or the volume is full.
    ///
    /// # Parameters
    ///
    /// - `entry`: Short entry of the file, whose first cluster the chain may get.
    /// - `generation`: Generation of the node of the file.
    /// - `end`: Number of bytes that the chain should cover.
    /// - `cursor`: Cursor of the caller, which ends at the last cluster that the size of the file
    ///   needs, so that a write that follows walks on from there.
    ///
    /// # Returns
    ///
    /// The number of bytes that the chain covers.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::IoError`] if the chain is broken, or if the file has data but no cluster.
    fn grow(
        &self,
        entry: &mut ShortEntry,
        generation: u32,
        end: u64,
        cursor: &mut Cursor,
    ) -> Result<u64, Fat32Error> {
        let fat_type = self.volume.boot().fat_type();
        let cluster_size: u64 = u64::from(self.volume.boot().cluster_size());
        let mut first: u32 = entry.first_cluster(fat_type);
        if first == 0 {
            // A file that has data but no cluster is broken: do not give it a cluster of stale data.
            if entry.size != 0 {
                return Err(Fat32Error::IoError);
            }
            match self.volume.allocate(None) {
                Ok(cluster) => first = cluster,
                Err(Fat32Error::NoSpace) => return Ok(0),
                Err(error) => return Err(error),
            }
            entry.set_first_cluster(fat_type, first);
        }
        // The chain may have more clusters than the size of the file needs: find its last one.
        let mut index: u32 = u32::try_from(u64::from(entry.size).saturating_sub(1) / cluster_size)
            .map_err(|_| Fat32Error::IoError)?;
        let mut last: u32 = self.cluster_at(first, generation, index, cursor)?;
        while let Some(next) = self.volume.next_cluster(last)? {
            if index >= self.volume.boot().cluster_count() {
                return Err(Fat32Error::IoError);
            }
            last = next;
            index += 1;
        }
        let mut covered: u64 = (u64::from(index) + 1) * cluster_size;
        while covered < end {
            match self.volume.allocate(Some(last)) {
                Ok(cluster) => last = cluster,
                Err(Fat32Error::NoSpace) => break,
                Err(error) => return Err(error),
            }
            covered += cluster_size;
        }
        Ok(covered)
    }

    /// Cuts the chain of a file after the clusters that a size needs, and frees the rest, which
    /// moves the readers of the file back to the start of its chain.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::IoError`] if the node does not exist, or if the chain of the file is broken,
    ///   which includes a file that has data but no cluster, unless it is cut to nothing.
    fn cut(&self, node: NodeIndex, entry: &mut ShortEntry, len: u64) -> Result<(), Fat32Error> {
        let fat_type = self.volume.boot().fat_type();
        let first: u32 = entry.first_cluster(fat_type);
        if first == 0 {
            // A file that has data but no cluster is broken: it cannot keep any of its data.
            return if len == 0 {
                Ok(())
            } else {
                Err(Fat32Error::IoError)
            };
        }
        let keep: u64 = len.div_ceil(u64::from(self.volume.boot().cluster_size()));
        if keep == 0 {
            self.volume.free_chain(first)?;
            entry.set_first_cluster(fat_type, 0);
        } else {
            let index: u32 = u32::try_from(keep - 1).map_err(|_| Fat32Error::IoError)?;
            let last: u32 = self.cluster_at(first, 0, index, &mut Cursor::default())?;
            self.volume.cut_chain(last)?;
        }
        let mut nodes: RefMut<'_, NodeTable> = self.nodes()?;
        let node: &mut Node = nodes.get_mut(node)?;
        node.generation = node.generation.wrapping_add(1);
        Ok(())
    }

    /// Zeroes a range of a file, from `start` to `end`, whose clusters the chain of the file has.
    fn zero(
        &self,
        first: u32,
        generation: u32,
        start: u64,
        end: u64,
        cursor: &mut Cursor,
    ) -> Result<(), Fat32Error> {
        if end <= start {
            return Ok(());
        }
        // The range ends below `MAX_FILE_SIZE`, so its length fits in `usize`.
        let len: usize = (end - start) as usize;
        self.pieces(first, generation, start, len, cursor, |at: usize, _, count: usize| {
            self.volume.image().fill(at, count, 0)
        })
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Returns the modification time of an entry for a point in time, in seconds since the Unix epoch,
/// which has no hundredths.
fn modification_time(secs: i64) -> Timestamp {
    Timestamp {
        hundredths: 0,
        ..Timestamp::from_unix(secs)
    }
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(all(test, feature = "std"))]
#[allow(clippy::expect_used)]
mod tests;
