// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Configuration
//==================================================================================================

//! Read-only access to the ext4 file systems of container image layers.
//!
//! The `windows-lcow` snapshotter of containerd stores each layer of a Linux image as an ext4 file
//! system (`layer.vhd`), which `tar2ext4` (hcsshim) converts from the tar archive of the layer.
//! This reader covers what the shim needs from such a file system: directories, the contents of
//! regular files, and the type, device number, and extended attributes of an inode, with which
//! overlayfs marks whiteouts and opaque directories. It maps blocks with extents only, does not
//! replay a journal, and rejects a file system that needs a feature that it lacks.

//==================================================================================================
// Imports
//==================================================================================================

use std::{
    collections::HashSet,
    fs::File,
    io::{
        Read,
        Seek,
        SeekFrom,
        Write,
    },
};

use anyhow::{
    anyhow,
    ensure,
    Context,
};

//==================================================================================================
// Constants
//==================================================================================================

/// Number of the inode of the root directory.
pub(crate) const ROOT_INODE: u32 = 2;

/// Offset of the superblock in the file system.
const SUPERBLOCK_OFFSET: u64 = 1024;
/// Size of the superblock.
const SUPERBLOCK_SIZE: usize = 1024;
/// Magic number of the superblock.
const SUPERBLOCK_MAGIC: u16 = 0xEF53;
/// Largest base-2 logarithm of the block size, in KiB (32 KiB blocks).
const MAX_LOG_BLOCK_SIZE: u32 = 5;
/// Incompatible features that the reader supports: `filetype`, `extents`, `mmp`, `flex_bg`,
/// `csum_seed`, and `large_dir`. The others change the layout of what it reads (such as `64bit`,
/// which tar2ext4 never sets), or need a journal replayed first (`recover`).
const SUPPORTED_INCOMPAT: u32 = 0x0002 | 0x0040 | 0x0100 | 0x0200 | 0x2000 | 0x4000;
/// Size of a block group descriptor.
const DESCRIPTOR_SIZE: usize = 32;

/// Size of the fixed part of an inode, which every inode holds.
const INODE_BASE_SIZE: usize = 128;
/// Offset of the block map of an inode.
const BLOCK_MAP_OFFSET: usize = 40;
/// Size of the block map of an inode.
const BLOCK_MAP_SIZE: usize = 60;
/// Inode flag: an extent tree maps the blocks of the file.
const EXTENTS_FL: u32 = 0x0008_0000;

/// Magic number of the header of an extent tree node.
const EXTENT_MAGIC: u16 = 0xF30A;
/// Maximum depth of an extent tree.
const MAX_EXTENT_DEPTH: u16 = 5;
/// Size of the header of an extent tree node, and of each of its entries.
const EXTENT_ENTRY_SIZE: usize = 12;
/// Largest length of an initialized extent: an uninitialized one stores its length plus it.
const MAX_INITIALIZED_EXTENT: u16 = 32768;

/// Magic number of extended attribute areas, in an inode or a block.
const XATTR_MAGIC: u32 = 0xEA02_0000;
/// Size of the header of an extended attribute block.
const XATTR_BLOCK_HEADER_SIZE: usize = 32;
/// Size of the fixed part of an extended attribute entry.
const XATTR_ENTRY_SIZE: usize = 16;
/// Index of the `trusted.` prefix of the name of an extended attribute.
const XATTR_INDEX_TRUSTED: u8 = 4;
/// Name of the extended attribute that makes a directory opaque to overlayfs, without its
/// `trusted.` prefix, and its value then.
const OPAQUE_XATTR: (&[u8], &[u8]) = (b"overlay.opaque", b"y");

/// Size of the fixed part of a directory entry.
const DIR_ENTRY_SIZE: usize = 8;
/// Largest directory that the reader loads in memory.
const MAX_DIRECTORY_SIZE: u64 = 64 * 1024 * 1024;
/// Size of the chunks in which the reader copies files.
const COPY_CHUNK_SIZE: usize = 1024 * 1024;

//==================================================================================================
// Types
//==================================================================================================

/// Type of a file, from the mode of its inode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FileType {
    Regular,
    Directory,
    CharDevice,
    /// Symbolic link, or another special file.
    Other,
}

/// Inode of a file, with the fields that the reader uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Inode {
    /// Type and permissions of the file.
    mode: u16,
    /// Size of the file, in bytes.
    size: u64,
    /// Flags of the inode.
    flags: u32,
    /// Block map of the file, or the device number of a device file.
    block: [u8; BLOCK_MAP_SIZE],
    /// Block of the extended attributes that do not fit in the inode, if not 0.
    xattr_block: u64,
    /// Space of the inode after its fixed part and its extra fields, for extended attributes.
    xattrs: Vec<u8>,
}

/// Entry of a directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DirEntry {
    /// Name of the entry.
    pub(crate) name: Vec<u8>,
    /// Number of the inode that the entry names.
    pub(crate) inode: u32,
}

/// Bytes of a file that the file system stores: `length` bytes from the offset `offset` of the
/// file, at the offset `position` of the file system.
#[derive(Debug, Clone, Copy)]
struct DataRange {
    offset: u64,
    position: u64,
    length: u64,
}

/// Read-only ext4 file system, which `source` holds from its first byte.
pub(crate) struct Ext4<R> {
    source: R,
    /// Size of a block, in bytes.
    block_size: u64,
    /// Size of the file system, in bytes, beyond which nothing is read.
    size: u64,
    /// Number of inodes.
    inodes_count: u32,
    /// Number of inodes per block group.
    inodes_per_group: u32,
    /// Size of an inode, in bytes.
    inode_size: u64,
    /// Offset of the block group descriptor table.
    descriptors: u64,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl Inode {
    /// Returns the type of the file.
    pub(crate) fn file_type(&self) -> FileType {
        match self.mode & 0xF000 {
            0x8000 => FileType::Regular,
            0x4000 => FileType::Directory,
            0x2000 => FileType::CharDevice,
            _ => FileType::Other,
        }
    }

    /// Returns whether the inode is an overlayfs whiteout: a character device whose device number
    /// is 0/0, which deletes the entry of the same name from the lower layers.
    pub(crate) fn is_whiteout(&self) -> bool {
        // A device file stores its number in the first word of its block map (old encoding) or in
        // the second one (new encoding): both are zero for 0/0.
        self.file_type() == FileType::CharDevice && self.block[..8].iter().all(|b| *b == 0)
    }
}

impl<R: Read + Seek> Ext4<R> {
    /// Opens the ext4 file system that `source` holds from its first byte.
    ///
    /// # Errors
    ///
    /// Fails if `source` cannot be read, if it holds no ext4 file system, or if the file system
    /// needs a feature that the reader lacks.
    pub(crate) fn new(mut source: R) -> anyhow::Result<Self> {
        let mut superblock: [u8; SUPERBLOCK_SIZE] = [0; SUPERBLOCK_SIZE];
        source.seek(SeekFrom::Start(SUPERBLOCK_OFFSET))?;
        source
            .read_exact(&mut superblock)
            .context("failed to read the superblock")?;
        ensure!(le16(&superblock, 56) == SUPERBLOCK_MAGIC, "not an ext4 file system");

        let incompat: u32 = le32(&superblock, 96);
        let unsupported: u32 = incompat & !SUPPORTED_INCOMPAT;
        ensure!(unsupported == 0, "unsupported ext4 features (incompatible: {unsupported:#x})");

        let log_block_size: u32 = le32(&superblock, 24);
        ensure!(log_block_size <= MAX_LOG_BLOCK_SIZE, "invalid ext4 block size");
        let block_size: u64 = 1024 << log_block_size;

        // Revision 0 has inodes of 128 bytes, and no field for their size.
        let inode_size: u64 = if le32(&superblock, 76) == 0 {
            128
        } else {
            u64::from(le16(&superblock, 88))
        };
        ensure!(
            inode_size.is_power_of_two() && (128..=block_size).contains(&inode_size),
            "invalid ext4 inode size: {inode_size}"
        );
        let inodes_per_group: u32 = le32(&superblock, 40);
        ensure!(inodes_per_group != 0, "invalid number of ext4 inodes per group");

        Ok(Self {
            source,
            block_size,
            size: u64::from(le32(&superblock, 4)) * block_size,
            inodes_count: le32(&superblock, 0),
            inodes_per_group,
            inode_size,
            // The block group descriptor table follows the block of the superblock.
            descriptors: (u64::from(le32(&superblock, 20)) + 1) * block_size,
        })
    }

    /// Reads the inode `number`.
    ///
    /// # Errors
    ///
    /// Fails if the file system has no such inode, or if it cannot be read.
    pub(crate) fn inode(&mut self, number: u32) -> anyhow::Result<Inode> {
        ensure!(number != 0 && number <= self.inodes_count, "invalid ext4 inode number: {number}");
        let index: u32 = number - 1;
        let group: u64 = u64::from(index / self.inodes_per_group);

        let mut descriptor: [u8; DESCRIPTOR_SIZE] = [0; DESCRIPTOR_SIZE];
        self.read_at(self.descriptors + group * DESCRIPTOR_SIZE as u64, &mut descriptor)?;
        let table: u64 = u64::from(le32(&descriptor, 8));

        let position: u64 =
            table * self.block_size + u64::from(index % self.inodes_per_group) * self.inode_size;
        let mut raw: Vec<u8> = vec![0; usize::try_from(self.inode_size)?];
        self.read_at(position, &mut raw)?;

        let mut block: [u8; BLOCK_MAP_SIZE] = [0; BLOCK_MAP_SIZE];
        block.copy_from_slice(&raw[BLOCK_MAP_OFFSET..BLOCK_MAP_OFFSET + BLOCK_MAP_SIZE]);
        // Inodes larger than the fixed part hold the size of their extra fields after it.
        let xattrs: &[u8] = if raw.len() > INODE_BASE_SIZE {
            let start: usize = INODE_BASE_SIZE + usize::from(le16(&raw, INODE_BASE_SIZE));
            ensure!(start <= raw.len(), "corrupt ext4 inode {number}: extra size");
            &raw[start..]
        } else {
            &[]
        };

        Ok(Inode {
            mode: le16(&raw, 0),
            size: u64::from(le32(&raw, 4)) | (u64::from(le32(&raw, 108)) << 32),
            flags: le32(&raw, 32),
            block,
            xattr_block: u64::from(le32(&raw, 104)),
            xattrs: xattrs.to_vec(),
        })
    }

    /// Reads the entries of the directory of `inode`, without `.` and `..`.
    ///
    /// # Errors
    ///
    /// Fails if `inode` is not a directory, or if the directory cannot be read.
    pub(crate) fn read_dir(&mut self, inode: &Inode) -> anyhow::Result<Vec<DirEntry>> {
        ensure!(inode.file_type() == FileType::Directory, "not a directory");
        ensure!(inode.size <= MAX_DIRECTORY_SIZE, "directory too large: {} bytes", inode.size);
        let mut data: Vec<u8> = vec![0; usize::try_from(inode.size)?];
        for range in self.data_ranges(inode)? {
            let start: usize = usize::try_from(range.offset)?;
            let end: usize = start + usize::try_from(range.length)?;
            self.read_at(range.position, &mut data[start..end])?;
        }

        let mut entries: Vec<DirEntry> = Vec::new();
        // Entries never span blocks, and the last one of a block extends to its end.
        for block in data.chunks(usize::try_from(self.block_size)?) {
            let mut offset: usize = 0;
            while offset + DIR_ENTRY_SIZE <= block.len() {
                let record_length: usize = usize::from(le16(block, offset + 4));
                // Names have at most 255 bytes: the high byte of their length, if any, is 0.
                let name_length: usize = usize::from(block[offset + 6]);
                ensure!(
                    record_length >= DIR_ENTRY_SIZE + name_length
                        && offset + record_length <= block.len(),
                    "corrupt ext4 directory entry"
                );
                let name: &[u8] = &block[offset + DIR_ENTRY_SIZE..][..name_length];
                let inode: u32 = le32(block, offset);
                if inode != 0 && name != b"." && name != b".." {
                    entries.push(DirEntry {
                        name: name.to_vec(),
                        inode,
                    });
                }
                offset += record_length;
            }
        }
        Ok(entries)
    }

    /// Returns whether overlayfs takes the directory of `inode` as opaque, which hides the entries
    /// of the directories of the same path in the lower layers: its extended attribute
    /// `trusted.overlay.opaque` is `y`.
    ///
    /// # Errors
    ///
    /// Fails if the extended attributes of the inode cannot be read.
    pub(crate) fn is_opaque(&mut self, inode: &Inode) -> anyhow::Result<bool> {
        // The values of the attributes of an inode are at offsets from their first entry, which
        // follows the magic number, and the ones of a block at offsets from its start.
        if inode.xattrs.len() >= 4
            && le32(&inode.xattrs, 0) == XATTR_MAGIC
            && has_opaque_xattr(&inode.xattrs[4..], 0)?
        {
            return Ok(true);
        }
        if inode.xattr_block == 0 {
            return Ok(false);
        }
        let block: Vec<u8> = self.read_block(inode.xattr_block)?;
        ensure!(le32(&block, 0) == XATTR_MAGIC, "corrupt ext4 extended attribute block");
        has_opaque_xattr(&block, XATTR_BLOCK_HEADER_SIZE)
    }

    /// Copies the contents of the regular file of `inode` to `output`, which it truncates first, so
    /// that the holes of the file read as zeros there.
    ///
    /// # Errors
    ///
    /// Fails if `inode` is not a regular file, if the file cannot be read, or if `output` cannot be
    /// written.
    pub(crate) fn copy_file(&mut self, inode: &Inode, output: &mut File) -> anyhow::Result<()> {
        ensure!(inode.file_type() == FileType::Regular, "not a regular file");
        output.set_len(0)?;
        let mut buffer: Vec<u8> = vec![0; COPY_CHUNK_SIZE];
        for range in self.data_ranges(inode)? {
            output.seek(SeekFrom::Start(range.offset))?;
            let mut copied: u64 = 0;
            while copied < range.length {
                let length: usize = usize::try_from(range.length - copied)
                    .unwrap_or(COPY_CHUNK_SIZE)
                    .min(COPY_CHUNK_SIZE);
                self.read_at(range.position + copied, &mut buffer[..length])?;
                output.write_all(&buffer[..length])?;
                copied += u64::try_from(length)?;
            }
        }
        output.set_len(inode.size)?;
        Ok(())
    }

    /// Returns where the file system stores the bytes of the file of `inode`. The bytes that no
    /// range covers read as zeros.
    fn data_ranges(&mut self, inode: &Inode) -> anyhow::Result<Vec<DataRange>> {
        let mut ranges: Vec<DataRange> = Vec::new();
        if inode.flags & EXTENTS_FL != 0 {
            let (mut nodes, mut end): (HashSet<u64>, u64) = (HashSet::new(), 0);
            self.walk_extents(&inode.block, None, inode.size, &mut nodes, &mut end, &mut ranges)?;
        } else {
            // Only inodes without contents, such as devices and whiteouts, may lack an extent tree.
            ensure!(inode.size == 0, "unsupported ext4 block map");
        }
        Ok(ranges)
    }

    /// Collects into `ranges` the bytes of a file of `size` bytes that the initialized extents of
    /// the extent tree node `node` map, whose depth must be `depth`, if given (one less than the
    /// depth of its parent). So that the walk of a corrupt tree ends soon, and maps what a lookup
    /// would, no two index entries may name the same node (`nodes` holds the blocks walked so far),
    /// and entries must be sorted (`end` is the first block that the next one may map): extents
    /// non-empty and disjoint, and the ones of a child between its index key and the next one.
    fn walk_extents(
        &mut self,
        node: &[u8],
        depth: Option<u16>,
        size: u64,
        nodes: &mut HashSet<u64>,
        end: &mut u64,
        ranges: &mut Vec<DataRange>,
    ) -> anyhow::Result<()> {
        ensure!(le16(node, 0) == EXTENT_MAGIC, "corrupt ext4 extent tree");
        let node_depth: u16 = le16(node, 6);
        ensure!(
            depth.map_or(node_depth <= MAX_EXTENT_DEPTH, |depth: u16| node_depth == depth),
            "corrupt ext4 extent tree depth: {node_depth}"
        );
        let count: usize = usize::from(le16(node, 2));
        let entries: &[u8] = node
            .get(EXTENT_ENTRY_SIZE..EXTENT_ENTRY_SIZE * (count + 1))
            .ok_or_else(|| anyhow!("corrupt ext4 extent tree node"))?;

        for entry in entries.as_chunks::<EXTENT_ENTRY_SIZE>().0 {
            let first: u64 = u64::from(le32(entry, 0));
            ensure!(first >= *end, "corrupt ext4 extent tree: unsorted or overlapping entries");
            if node_depth > 0 {
                *end = first;
                let child: u64 = u64::from(le32(entry, 4)) | (u64::from(le16(entry, 8)) << 32);
                ensure!(nodes.insert(child), "corrupt ext4 extent tree: node {child} named twice");
                let block: Vec<u8> = self.read_block(child)?;
                self.walk_extents(&block, Some(node_depth - 1), size, nodes, end, ranges)?;
                continue;
            }
            let length: u16 = le16(entry, 4);
            let initialized: bool = length <= MAX_INITIALIZED_EXTENT;
            let blocks: u16 = length - MAX_INITIALIZED_EXTENT * u16::from(!initialized);
            ensure!(blocks != 0, "corrupt ext4 extent tree: empty extent");
            *end = first + u64::from(blocks);
            let offset: u64 = first * self.block_size;
            if !initialized || offset >= size {
                continue;
            }
            let start: u64 = u64::from(le32(entry, 8)) | (u64::from(le16(entry, 6)) << 32);
            ranges.push(DataRange {
                offset,
                position: start
                    .checked_mul(self.block_size)
                    .ok_or_else(|| anyhow!("corrupt ext4 extent"))?,
                length: (u64::from(blocks) * self.block_size).min(size - offset),
            });
        }
        Ok(())
    }

    /// Reads the block `number`.
    fn read_block(&mut self, number: u64) -> anyhow::Result<Vec<u8>> {
        let position: u64 = number
            .checked_mul(self.block_size)
            .ok_or_else(|| anyhow!("corrupt ext4 block number: {number}"))?;
        let mut block: Vec<u8> = vec![0; usize::try_from(self.block_size)?];
        self.read_at(position, &mut block)?;
        Ok(block)
    }

    /// Reads `buffer.len()` bytes at `position` of the file system.
    ///
    /// # Errors
    ///
    /// Fails if the bytes lie beyond the end of the file system, which a corrupt file system may
    /// name, or if they cannot be read.
    fn read_at(&mut self, position: u64, buffer: &mut [u8]) -> anyhow::Result<()> {
        let end: Option<u64> = position.checked_add(u64::try_from(buffer.len())?);
        ensure!(
            end.is_some_and(|end: u64| end <= self.size),
            "corrupt ext4 file system: read beyond its end at {position}"
        );
        self.source.seek(SeekFrom::Start(position))?;
        self.source.read_exact(buffer)?;
        Ok(())
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Returns whether the extended attribute entries of `area`, from `offset`, hold the one that makes
/// a directory opaque to overlayfs. The values of the entries are at offsets from the start of
/// `area`.
///
/// # Errors
///
/// Fails if an entry lies beyond the end of `area`.
fn has_opaque_xattr(area: &[u8], mut offset: usize) -> anyhow::Result<bool> {
    // Four zero bytes end the entries.
    while offset + 4 <= area.len() && le32(area, offset) != 0 {
        let entry: &[u8] = area
            .get(offset..offset + XATTR_ENTRY_SIZE)
            .ok_or_else(|| anyhow!("corrupt ext4 extended attribute"))?;
        let name_length: usize = usize::from(entry[0]);
        let name: &[u8] = area
            .get(offset + XATTR_ENTRY_SIZE..offset + XATTR_ENTRY_SIZE + name_length)
            .ok_or_else(|| anyhow!("corrupt ext4 extended attribute"))?;
        // A value in an inode of its own (feature `ea_inode`) is never the one of the marker.
        if entry[1] == XATTR_INDEX_TRUSTED && name == OPAQUE_XATTR.0 && le32(entry, 4) == 0 {
            let start: usize = usize::from(le16(entry, 2));
            let length: usize = usize::try_from(le32(entry, 8))?;
            let value: &[u8] = area
                .get(start..start.saturating_add(length))
                .ok_or_else(|| anyhow!("corrupt ext4 extended attribute value"))?;
            return Ok(value == OPAQUE_XATTR.1);
        }
        // Entries are aligned on 4 bytes.
        offset += (XATTR_ENTRY_SIZE + name_length).next_multiple_of(4);
    }
    Ok(false)
}

/// Returns the little-endian 16-bit value at `offset` of `bytes`, or 0 beyond their end.
fn le16(bytes: &[u8], offset: usize) -> u16 {
    bytes
        .get(offset..offset + 2)
        .map_or(0, |value: &[u8]| u16::from_le_bytes([value[0], value[1]]))
}

/// Returns the little-endian 32-bit value at `offset` of `bytes`, or 0 beyond their end.
fn le32(bytes: &[u8], offset: usize) -> u32 {
    bytes
        .get(offset..offset + 4)
        .map_or(0, |value: &[u8]| u32::from_le_bytes([value[0], value[1], value[2], value[3]]))
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(test)]
pub(crate) mod tests;
