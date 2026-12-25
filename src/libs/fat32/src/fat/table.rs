// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Entries of the allocation tables of FAT volumes.
//!
//! An allocation table has an entry for each cluster of the data region, after two reserved
//! entries. The entry of a cluster tells whether it is free, and otherwise which cluster follows it
//! in the chain of clusters of its file or directory, or that it ends the chain. FAT12 packs two
//! entries of 12 bits in three bytes, FAT16 stores entries of 16 bits, and FAT32 entries of 32 bits
//! whose high four bits are reserved and kept as they are.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    error::Fat32Error,
    fat::{
        boot_sector::{
            BootSector,
            FatType,
            FIRST_CLUSTER,
        },
        image::Image,
    },
};

//==================================================================================================
// Constants
//==================================================================================================

/// Bits of an entry of a FAT32 allocation table that hold its value.
const FAT32_ENTRY_MASK: u32 = 0x0FFF_FFFF;

//==================================================================================================
// Enumerations
//==================================================================================================

/// Entry of an allocation table, which tells what becomes of a cluster.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClusterEntry {
    /// The cluster is free.
    Free,
    /// The cluster belongs to a chain, which goes on with the given cluster.
    Next(u32),
    /// The cluster ends its chain.
    End,
    /// The cluster is bad, and is never allocated.
    Bad,
    /// The entry holds a reserved value, or the number of a cluster outside the data region.
    Invalid,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl ClusterEntry {
    /// Decodes the value of an entry.
    ///
    /// # Parameters
    ///
    /// - `boot`: Layout of the volume.
    /// - `value`: Value of the entry, without the reserved bits of FAT32.
    fn decode(boot: &BootSector, value: u32) -> Self {
        let bad: u32 = bad_mark(boot.fat_type());
        match value {
            0 => Self::Free,
            _ if (FIRST_CLUSTER..=boot.max_cluster()).contains(&value) => Self::Next(value),
            _ if value == bad => Self::Bad,
            _ if value > bad => Self::End,
            _ => Self::Invalid,
        }
    }

    /// Encodes an entry.
    ///
    /// # Parameters
    ///
    /// - `fat_type`: Variant of FAT of the volume.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::InvalidArgument`] if the entry is [`ClusterEntry::Invalid`].
    fn encode(self, fat_type: FatType) -> Result<u32, Fat32Error> {
        match self {
            Self::Free => Ok(0),
            Self::Next(cluster) => Ok(cluster),
            Self::End => Ok(bad_mark(fat_type) | 0xF),
            Self::Bad => Ok(bad_mark(fat_type)),
            Self::Invalid => Err(Fat32Error::InvalidArgument),
        }
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Reads the entry of a cluster from the allocation table in use.
///
/// # Parameters
///
/// - `image`: Image of the volume.
/// - `boot`: Layout of the volume.
/// - `cluster`: Number of the cluster.
///
/// # Returns
///
/// The entry of the cluster.
///
/// # Errors
///
/// - [`Fat32Error::IoError`] if the cluster is not in the data region.
pub(crate) fn read_entry(
    image: &Image,
    boot: &BootSector,
    cluster: u32,
) -> Result<ClusterEntry, Fat32Error> {
    let offset: usize = entry_offset(boot, boot.active_fat_offset(), cluster)?;
    let value: u32 = match boot.fat_type() {
        FatType::Fat12 => {
            let pair: u16 = image.read_u16(offset)?;
            u32::from(if cluster.is_multiple_of(2) {
                pair & 0x0FFF
            } else {
                pair >> 4
            })
        },
        FatType::Fat16 => u32::from(image.read_u16(offset)?),
        FatType::Fat32 => image.read_u32(offset)? & FAT32_ENTRY_MASK,
    };
    Ok(ClusterEntry::decode(boot, value))
}

/// Writes the entry of a cluster to the allocation tables that are written.
///
/// # Parameters
///
/// - `image`: Image of the volume.
/// - `boot`: Layout of the volume.
/// - `cluster`: Number of the cluster.
/// - `entry`: Entry of the cluster.
///
/// # Errors
///
/// - [`Fat32Error::IoError`] if the cluster is not in the data region.
/// - [`Fat32Error::InvalidArgument`] if `entry` is [`ClusterEntry::Invalid`], or the number of a
///   cluster outside the data region.
/// - [`Fat32Error::ReadOnly`] if the image is read-only.
pub(crate) fn write_entry(
    image: &Image,
    boot: &BootSector,
    cluster: u32,
    entry: ClusterEntry,
) -> Result<(), Fat32Error> {
    if let ClusterEntry::Next(next) = entry {
        if !(FIRST_CLUSTER..=boot.max_cluster()).contains(&next) {
            return Err(Fat32Error::InvalidArgument);
        }
    }
    let value: u32 = entry.encode(boot.fat_type())?;
    for fat in boot.written_fat_offsets() {
        let offset: usize = entry_offset(boot, fat, cluster)?;
        match boot.fat_type() {
            FatType::Fat12 => {
                // The entry shares a byte with the entry of the other cluster of its pair.
                let pair: u16 = image.read_u16(offset)?;
                let value: u16 = u16::try_from(value).map_err(|_| Fat32Error::InvalidArgument)?;
                let pair: u16 = if cluster.is_multiple_of(2) {
                    (pair & 0xF000) | value
                } else {
                    (pair & 0x000F) | (value << 4)
                };
                image.write_u16(offset, pair)?;
            },
            FatType::Fat16 => {
                let value: u16 = u16::try_from(value).map_err(|_| Fat32Error::InvalidArgument)?;
                image.write_u16(offset, value)?;
            },
            FatType::Fat32 => {
                let reserved: u32 = image.read_u32(offset)? & !FAT32_ENTRY_MASK;
                image.write_u32(offset, reserved | value)?;
            },
        }
    }
    Ok(())
}

/// Returns the offset in the image of the entry of a cluster in an allocation table.
///
/// # Parameters
///
/// - `boot`: Layout of the volume.
/// - `fat`: Offset of the allocation table in the image.
/// - `cluster`: Number of the cluster.
///
/// # Errors
///
/// - [`Fat32Error::IoError`] if the cluster is not in the data region.
fn entry_offset(boot: &BootSector, fat: usize, cluster: u32) -> Result<usize, Fat32Error> {
    if !(FIRST_CLUSTER..=boot.max_cluster()).contains(&cluster) {
        return Err(Fat32Error::IoError);
    }
    // The boot sector checks that each allocation table holds the entries of all clusters.
    let cluster: usize = cluster as usize;
    Ok(fat
        + match boot.fat_type() {
            FatType::Fat12 => cluster + cluster / 2,
            FatType::Fat16 => cluster * 2,
            FatType::Fat32 => cluster * 4,
        })
}

/// Returns the value that marks a bad cluster, below the values that end a chain.
fn bad_mark(fat_type: FatType) -> u32 {
    match fat_type {
        FatType::Fat12 => 0xFF7,
        FatType::Fat16 => 0xFFF7,
        FatType::Fat32 => 0x0FFF_FFF7,
    }
}
