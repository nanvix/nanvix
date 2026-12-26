// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Entries of directories.
//!
//! A directory is an array of entries of [`ENTRY_SIZE`] bytes. Each of its files and directories has
//! a short entry, which holds its short (8.3) name, its attributes, its timestamps, its first cluster
//! and its size. Long entries may precede the short entry, which hold the long name of the file in
//! UTF-16, [`LONG_ENTRY_UNITS`] units each, the last part first, along with the checksum of the short
//! name, which ties them to the short entry. An entry whose first byte is [`FREE`] is free, and an
//! entry whose first byte is [`END`] is free and so are all the entries that follow it.

//==================================================================================================
// Imports
//==================================================================================================

use crate::fat::{
    boot_sector::FatType,
    timestamp::Timestamp,
};

//==================================================================================================
// Constants
//==================================================================================================

/// Size of an entry in bytes.
pub(crate) const ENTRY_SIZE: usize = 32;

/// First byte of a free entry.
pub(crate) const FREE: u8 = 0xE5;

/// First byte of a free entry that only free entries follow.
pub(crate) const END: u8 = 0x00;

/// Number of UTF-16 units of a long name that a long entry holds.
pub(crate) const LONG_ENTRY_UNITS: usize = 13;

/// Bit of the order of the long entry that holds the last part of a long name.
const LAST_LONG_ENTRY: u8 = 0x40;

/// Attributes of a long entry, which no short entry has.
const LONG_NAME: u8 = 0x0F;

/// Bits of the attributes that tell long entries apart.
const LONG_NAME_MASK: u8 = 0x3F;

/// Attributes of entries.
pub(crate) mod attributes {
    /// The entry names the volume instead of a file.
    pub(crate) const VOLUME_ID: u8 = 0x08;
    /// The entry is a directory.
    pub(crate) const DIRECTORY: u8 = 0x10;
    /// The file changed since it was last archived.
    pub(crate) const ARCHIVE: u8 = 0x20;
}

/// Offsets of the UTF-16 units of a long name in a long entry, five, six and two in a row.
const LONG_ENTRY_UNIT_OFFSETS: [usize; LONG_ENTRY_UNITS] =
    [1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30];

//==================================================================================================
// Structures
//==================================================================================================

/// The short entry of a file or directory.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ShortEntry {
    /// Short name: eight bytes of base name and three of extension, padded with spaces.
    pub(crate) name: [u8; 11],
    /// Attributes (see [`attributes`]).
    pub(crate) attributes: u8,
    /// Flags that tell that the base name or the extension is lower case, which Windows NT sets.
    pub(crate) case: u8,
    /// Creation time.
    pub(crate) created: Timestamp,
    /// Date of the last access.
    pub(crate) accessed: u16,
    /// High word of the first cluster (FAT32), which is reserved on FAT12 and FAT16.
    pub(crate) cluster_high: u16,
    /// Low word of the first cluster, which is 0 if the entry has none.
    pub(crate) cluster_low: u16,
    /// Time of the last modification, which has no hundredths.
    pub(crate) modified: Timestamp,
    /// Size of the file in bytes, or 0 for a directory.
    pub(crate) size: u32,
}

/// A long entry, which holds a part of a long name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LongEntry {
    /// Order of the part in the long name, from 1 on, with [`LAST_LONG_ENTRY`] set on the last one.
    pub(crate) order: u8,
    /// UTF-16 units of the part, which a 0 ends and 0xFFFF pad if the part is shorter.
    pub(crate) units: [u16; LONG_ENTRY_UNITS],
    /// Checksum of the short name of the entry (see [`checksum()`]).
    pub(crate) checksum: u8,
}

//==================================================================================================
// Enumerations
//==================================================================================================

/// An entry of a directory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Entry {
    /// A free entry that only free entries follow.
    End,
    /// A free entry.
    Free,
    /// A long entry.
    Long(LongEntry),
    /// A short entry.
    Short(ShortEntry),
}

//==================================================================================================
// Implementations
//==================================================================================================

impl Entry {
    /// Decodes an entry.
    pub(crate) fn decode(bytes: &[u8; ENTRY_SIZE]) -> Self {
        match bytes[0] {
            END => Self::End,
            FREE => Self::Free,
            _ if bytes[11] & LONG_NAME_MASK == LONG_NAME => Self::Long(LongEntry::decode(bytes)),
            _ => Self::Short(ShortEntry::decode(bytes)),
        }
    }
}

impl ShortEntry {
    /// Decodes a short entry.
    fn decode(bytes: &[u8; ENTRY_SIZE]) -> Self {
        let u16_at = |offset: usize| u16::from_le_bytes([bytes[offset], bytes[offset + 1]]);
        let mut name: [u8; 11] = [0; 11];
        name.copy_from_slice(&bytes[..11]);
        Self {
            name,
            attributes: bytes[11],
            case: bytes[12],
            created: Timestamp {
                date: u16_at(16),
                time: u16_at(14),
                hundredths: bytes[13],
            },
            accessed: u16_at(18),
            cluster_high: u16_at(20),
            cluster_low: u16_at(26),
            modified: Timestamp {
                date: u16_at(24),
                time: u16_at(22),
                hundredths: 0,
            },
            size: u32::from_le_bytes([bytes[28], bytes[29], bytes[30], bytes[31]]),
        }
    }

    /// Encodes the short entry.
    pub(crate) fn encode(&self) -> [u8; ENTRY_SIZE] {
        let mut bytes: [u8; ENTRY_SIZE] = [0; ENTRY_SIZE];
        let fields: [(usize, u16); 7] = [
            (14, self.created.time),
            (16, self.created.date),
            (18, self.accessed),
            (20, self.cluster_high),
            (22, self.modified.time),
            (24, self.modified.date),
            (26, self.cluster_low),
        ];
        bytes[..11].copy_from_slice(&self.name);
        bytes[11] = self.attributes;
        bytes[12] = self.case;
        bytes[13] = self.created.hundredths;
        for (offset, value) in fields {
            bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
        }
        bytes[28..].copy_from_slice(&self.size.to_le_bytes());
        bytes
    }

    /// Returns the first cluster of the entry, or 0 if it has none. The high word of the number of
    /// the cluster is reserved on FAT12 and FAT16, where it is ignored.
    pub(crate) fn first_cluster(&self, fat_type: FatType) -> u32 {
        match fat_type {
            FatType::Fat32 => (u32::from(self.cluster_high) << 16) | u32::from(self.cluster_low),
            FatType::Fat12 | FatType::Fat16 => u32::from(self.cluster_low),
        }
    }

    /// Sets the first cluster of the entry, or 0 if it has none, and keeps the reserved high word of
    /// FAT12 and FAT16, whose clusters fit in the low word.
    pub(crate) fn set_first_cluster(&mut self, fat_type: FatType, cluster: u32) {
        let [low_0, low_1, high_0, high_1]: [u8; 4] = cluster.to_le_bytes();
        self.cluster_low = u16::from_le_bytes([low_0, low_1]);
        if fat_type == FatType::Fat32 {
            self.cluster_high = u16::from_le_bytes([high_0, high_1]);
        }
    }

    /// Returns whether the entry is a directory.
    pub(crate) fn is_dir(&self) -> bool {
        self.attributes & attributes::DIRECTORY != 0
    }

    /// Returns whether the entry names the volume instead of a file.
    pub(crate) fn is_volume_label(&self) -> bool {
        self.attributes & attributes::VOLUME_ID != 0
    }
}

impl LongEntry {
    /// Decodes a long entry.
    fn decode(bytes: &[u8; ENTRY_SIZE]) -> Self {
        Self {
            order: bytes[0],
            units: LONG_ENTRY_UNIT_OFFSETS
                .map(|offset: usize| u16::from_le_bytes([bytes[offset], bytes[offset + 1]])),
            checksum: bytes[13],
        }
    }

    /// Encodes the long entry.
    pub(crate) fn encode(&self) -> [u8; ENTRY_SIZE] {
        let mut bytes: [u8; ENTRY_SIZE] = [0; ENTRY_SIZE];
        bytes[0] = self.order;
        bytes[11] = LONG_NAME;
        bytes[13] = self.checksum;
        for (offset, unit) in LONG_ENTRY_UNIT_OFFSETS.iter().zip(self.units) {
            bytes[*offset..*offset + 2].copy_from_slice(&unit.to_le_bytes());
        }
        bytes
    }

    /// Returns the position of the part of the long name that the entry holds, from 1 on.
    pub(crate) fn position(&self) -> u8 {
        self.order & !LAST_LONG_ENTRY
    }

    /// Returns whether the entry holds the last part of its long name.
    pub(crate) fn is_last(&self) -> bool {
        self.order & LAST_LONG_ENTRY != 0
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Returns the checksum of a short name, which the long entries of the short entry hold.
pub(crate) fn checksum(name: &[u8; 11]) -> u8 {
    name.iter()
        .fold(0, |sum: u8, &byte: &u8| sum.rotate_right(1).wrapping_add(byte))
}

/// Returns the long entries that hold a long name, in UTF-16 units, at most 255 of them, in the order
/// of the directory: last part first. They hold the `checksum` of the short name of the entry.
pub(crate) fn long_entries(units: &[u16], checksum: u8) -> impl Iterator<Item = LongEntry> + '_ {
    let count: usize = units.len().div_ceil(LONG_ENTRY_UNITS);
    units
        .chunks(LONG_ENTRY_UNITS)
        .enumerate()
        .rev()
        .map(move |(index, part): (usize, &[u16])| {
            let mut entry_units: [u16; LONG_ENTRY_UNITS] = [0xFFFF; LONG_ENTRY_UNITS];
            entry_units[..part.len()].copy_from_slice(part);
            if let Some(end) = entry_units.get_mut(part.len()) {
                *end = 0;
            }
            // A long name has at most 255 units, so at most 20 parts.
            let position: u8 = u8::try_from(index + 1).unwrap_or(u8::MAX);
            LongEntry {
                order: if index + 1 == count {
                    position | LAST_LONG_ENTRY
                } else {
                    position
                },
                units: entry_units,
                checksum,
            }
        })
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(all(test, feature = "std"))]
#[allow(clippy::expect_used)]
mod tests;
