// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Boot sectors of FAT volumes.
//!
//! The boot sector of a FAT volume holds its BIOS Parameter Block (BPB), which describes the layout
//! of the volume: a reserved region, which starts with the boot sector, the allocation tables
//! (FATs), the root directory region of FAT12 and FAT16, and the data region, which is divided into
//! clusters numbered from [`FIRST_CLUSTER`] on. The variant of FAT, and so the width of the entries
//! of its allocation tables, follows from the number of clusters alone.

//==================================================================================================
// Imports
//==================================================================================================

use crate::error::Fat32Error;

//==================================================================================================
// Constants
//==================================================================================================

/// Size of the part of a boot sector that holds the BIOS Parameter Block and the signature.
pub(crate) const BOOT_SECTOR_SIZE: usize = 512;

/// Number of the first cluster of the data region.
pub(crate) const FIRST_CLUSTER: u32 = 2;

/// Size of a directory entry in bytes.
const DIR_ENTRY_SIZE: u32 = 32;

/// Largest number of clusters of a FAT12 volume.
const MAX_FAT12_CLUSTERS: u32 = 4084;

/// Largest number of clusters of a FAT16 volume.
const MAX_FAT16_CLUSTERS: u32 = 65524;

/// Largest number of clusters of a FAT32 volume, whose cluster numbers stop at `0x0FFF_FFF6`.
const MAX_FAT32_CLUSTERS: u32 = 0x0FFF_FFF5;

/// Largest number of sectors in a cluster.
const MAX_SECTORS_PER_CLUSTER: u32 = 128;

/// Signature at the end of a boot sector.
const SIGNATURE: [u8; 2] = [0x55, 0xAA];

/// Bit of the extended flags of a FAT32 volume that is set when its allocation tables are not
/// mirrored, in which case the low four bits number the one in use.
const NO_MIRRORING: u16 = 0x80;

/// Mask of the extended flags of a FAT32 volume that numbers the allocation table in use.
const ACTIVE_FAT_MASK: u16 = 0x0F;

/// Values of the fields of a FAT32 volume that locate its FS Information Sector and the backup of
/// its boot sector that mean that the volume has no such sector.
const NO_SECTOR: [u32; 2] = [0, 0xFFFF];

/// Offsets of the fields of the boot sector.
mod offset {
    /// Number of bytes in a sector.
    pub(super) const BYTES_PER_SECTOR: usize = 11;
    /// Number of sectors in a cluster.
    pub(super) const SECTORS_PER_CLUSTER: usize = 13;
    /// Number of sectors in the reserved region.
    pub(super) const RESERVED_SECTORS: usize = 14;
    /// Number of allocation tables.
    pub(super) const FAT_COUNT: usize = 16;
    /// Number of entries in the root directory region (FAT12 and FAT16).
    pub(super) const ROOT_ENTRIES: usize = 17;
    /// Number of sectors of the volume, if it fits in 16 bits.
    pub(super) const TOTAL_SECTORS_16: usize = 19;
    /// Number of sectors in an allocation table (FAT12 and FAT16).
    pub(super) const FAT_SECTORS_16: usize = 22;
    /// Number of sectors of the volume, if it does not fit in 16 bits.
    pub(super) const TOTAL_SECTORS_32: usize = 32;
    /// Number of sectors in an allocation table (FAT32).
    pub(super) const FAT_SECTORS_32: usize = 36;
    /// Extended flags (FAT32).
    pub(super) const EXT_FLAGS: usize = 40;
    /// Version of the file system (FAT32).
    pub(super) const VERSION: usize = 42;
    /// First cluster of the root directory (FAT32).
    pub(super) const ROOT_CLUSTER: usize = 44;
    /// Sector of the FS Information Sector (FAT32).
    pub(super) const FS_INFO_SECTOR: usize = 48;
    /// Sector of the backup of the boot sector (FAT32).
    pub(super) const BACKUP_BOOT_SECTOR: usize = 50;
    /// Signature.
    pub(super) const SIGNATURE: usize = 510;
}

//==================================================================================================
// Enumerations
//==================================================================================================

/// Variant of FAT, named after the width of the entries of its allocation tables.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FatType {
    /// Entries of 12 bits.
    Fat12,
    /// Entries of 16 bits.
    Fat16,
    /// Entries of 32 bits, of which the low 28 bits hold a cluster number.
    Fat32,
}

/// Location of the root directory of a volume.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RootDirectory {
    /// The root directory region of FAT12 and FAT16, which has a fixed number of entries.
    Region {
        /// Offset of the region in the image.
        offset: usize,
        /// Number of entries that the region holds.
        entries: u32,
    },
    /// The root directory of FAT32, which is a cluster chain like any other directory.
    Chain {
        /// First cluster of the chain.
        first_cluster: u32,
    },
}

//==================================================================================================
// Structures
//==================================================================================================

/// Layout of a FAT volume, as its boot sector describes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BootSector {
    /// Variant of FAT.
    fat_type: FatType,
    /// Number of bytes in a cluster.
    cluster_size: u32,
    /// Offset of the first allocation table in the image.
    fat_offset: usize,
    /// Size of an allocation table in bytes.
    fat_size: usize,
    /// Number of allocation tables.
    fat_count: u32,
    /// Allocation table in use, if the allocation tables are not mirrored (FAT32).
    active_fat: Option<u32>,
    /// Location of the root directory.
    root: RootDirectory,
    /// Offset of the data region in the image.
    data_offset: usize,
    /// Number of clusters in the data region.
    cluster_count: u32,
    /// Offset of the FS Information Sector in the image, if the volume has one (FAT32).
    fs_info_offset: Option<usize>,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl FatType {
    /// Returns the variant of FAT of a volume that has a given number of clusters.
    fn from_cluster_count(cluster_count: u32) -> Self {
        if cluster_count <= MAX_FAT12_CLUSTERS {
            Self::Fat12
        } else if cluster_count <= MAX_FAT16_CLUSTERS {
            Self::Fat16
        } else {
            Self::Fat32
        }
    }

    /// Returns the number of bits that an entry of an allocation table takes.
    pub(crate) fn entry_bits(self) -> u32 {
        match self {
            Self::Fat12 => 12,
            Self::Fat16 => 16,
            Self::Fat32 => 32,
        }
    }
}

impl BootSector {
    /// Parses and validates the boot sector of a volume.
    ///
    /// # Parameters
    ///
    /// - `sector`: The first [`BOOT_SECTOR_SIZE`] bytes of the volume.
    /// - `image_len`: Size of the image that holds the volume, in bytes.
    ///
    /// # Returns
    ///
    /// The layout of the volume.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::IoError`] if the boot sector does not describe a valid FAT volume, or if the
    ///   volume does not fit in the image.
    pub(crate) fn parse(
        sector: &[u8; BOOT_SECTOR_SIZE],
        image_len: usize,
    ) -> Result<Self, Fat32Error> {
        if sector[offset::SIGNATURE..] != SIGNATURE {
            return Err(Fat32Error::IoError);
        }
        let bytes_per_sector: u32 = u32::from(le16(sector, offset::BYTES_PER_SECTOR));
        let sectors_per_cluster: u32 = u32::from(sector[offset::SECTORS_PER_CLUSTER]);
        let reserved_sectors: u32 = u32::from(le16(sector, offset::RESERVED_SECTORS));
        let fat_count: u32 = u32::from(sector[offset::FAT_COUNT]);
        let root_entries: u32 = u32::from(le16(sector, offset::ROOT_ENTRIES));
        let fat_sectors_16: u16 = le16(sector, offset::FAT_SECTORS_16);
        let total_sectors: u32 = match le16(sector, offset::TOTAL_SECTORS_16) {
            0 => le32(sector, offset::TOTAL_SECTORS_32),
            sectors => u32::from(sectors),
        };
        let fat_sectors: u32 = match fat_sectors_16 {
            0 => le32(sector, offset::FAT_SECTORS_32),
            sectors => u32::from(sectors),
        };
        if !matches!(bytes_per_sector, 512 | 1024 | 2048 | 4096)
            || !sectors_per_cluster.is_power_of_two()
            || sectors_per_cluster > MAX_SECTORS_PER_CLUSTER
            || reserved_sectors == 0
            || fat_count == 0
            || fat_sectors == 0
        {
            return Err(Fat32Error::IoError);
        }

        // Sectors before the data region, and number of clusters in it.
        let root_sectors: u32 = (root_entries * DIR_ENTRY_SIZE).div_ceil(bytes_per_sector);
        let fats_end: u64 =
            u64::from(reserved_sectors) + u64::from(fat_count) * u64::from(fat_sectors);
        let data_sectors: u64 = u64::from(total_sectors)
            .checked_sub(fats_end + u64::from(root_sectors))
            .ok_or(Fat32Error::IoError)?;
        let cluster_count: u32 = u32::try_from(data_sectors / u64::from(sectors_per_cluster))
            .map_err(|_| Fat32Error::IoError)?;
        let fat_type: FatType = FatType::from_cluster_count(cluster_count);

        // The fields that only one family of variants uses must agree with the variant.
        let is_fat32_layout: bool = fat_sectors_16 == 0;
        let consistent: bool = match fat_type {
            FatType::Fat32 => {
                is_fat32_layout
                    && root_entries == 0
                    && le16(sector, offset::VERSION) == 0
                    && cluster_count <= MAX_FAT32_CLUSTERS
            },
            FatType::Fat12 | FatType::Fat16 => !is_fat32_layout && root_entries != 0,
        };
        // Each allocation table must have an entry for each cluster, after two reserved entries.
        let fat_bits: u64 = u64::from(fat_sectors) * u64::from(bytes_per_sector) * 8;
        let needed_bits: u64 = (u64::from(cluster_count) + u64::from(FIRST_CLUSTER))
            * u64::from(fat_type.entry_bits());
        let volume_len: u64 = u64::from(total_sectors) * u64::from(bytes_per_sector);
        if !consistent
            || cluster_count == 0
            || fat_bits < needed_bits
            || volume_len > u64::try_from(image_len).map_err(|_| Fat32Error::IoError)?
        {
            return Err(Fat32Error::IoError);
        }

        // The volume fits in the image, so every offset in it fits in `usize`.
        let to_offset = |sectors: u64| -> Result<usize, Fat32Error> {
            usize::try_from(sectors * u64::from(bytes_per_sector)).map_err(|_| Fat32Error::IoError)
        };
        let root: RootDirectory = match fat_type {
            FatType::Fat32 => {
                let first_cluster: u32 = le32(sector, offset::ROOT_CLUSTER);
                if !(FIRST_CLUSTER..=cluster_count + 1).contains(&first_cluster) {
                    return Err(Fat32Error::IoError);
                }
                RootDirectory::Chain { first_cluster }
            },
            FatType::Fat12 | FatType::Fat16 => RootDirectory::Region {
                offset: to_offset(fats_end)?,
                entries: root_entries,
            },
        };
        let (active_fat, fs_info_offset): (Option<u32>, Option<usize>) = match fat_type {
            FatType::Fat32 => {
                let flags: u16 = le16(sector, offset::EXT_FLAGS);
                let active_fat: Option<u32> =
                    (flags & NO_MIRRORING != 0).then_some(u32::from(flags & ACTIVE_FAT_MASK));
                if active_fat.is_some_and(|fat: u32| fat >= fat_count) {
                    return Err(Fat32Error::IoError);
                }
                // The FS Information Sector and the backup of the boot sector lie in the reserved
                // region, unless their fields tell that the volume has none.
                let reserved = |field: usize| -> Result<Option<u32>, Fat32Error> {
                    let at: u32 = u32::from(le16(sector, field));
                    match at {
                        _ if NO_SECTOR.contains(&at) => Ok(None),
                        _ if at < reserved_sectors => Ok(Some(at)),
                        _ => Err(Fat32Error::IoError),
                    }
                };
                reserved(offset::BACKUP_BOOT_SECTOR)?;
                let fs_info_offset: Option<usize> = reserved(offset::FS_INFO_SECTOR)?
                    .map(|fs_info: u32| to_offset(u64::from(fs_info)))
                    .transpose()?;
                (active_fat, fs_info_offset)
            },
            FatType::Fat12 | FatType::Fat16 => (None, None),
        };

        Ok(Self {
            fat_type,
            cluster_size: bytes_per_sector * sectors_per_cluster,
            fat_offset: to_offset(u64::from(reserved_sectors))?,
            fat_size: to_offset(u64::from(fat_sectors))?,
            fat_count,
            active_fat,
            root,
            data_offset: to_offset(fats_end + u64::from(root_sectors))?,
            cluster_count,
            fs_info_offset,
        })
    }

    /// Returns the variant of FAT of the volume.
    pub(crate) fn fat_type(&self) -> FatType {
        self.fat_type
    }

    /// Returns the number of bytes in a cluster.
    pub(crate) fn cluster_size(&self) -> u32 {
        self.cluster_size
    }

    /// Returns the number of clusters in the data region.
    pub(crate) fn cluster_count(&self) -> u32 {
        self.cluster_count
    }

    /// Returns the number of the last cluster of the data region.
    pub(crate) fn max_cluster(&self) -> u32 {
        self.cluster_count + 1
    }

    /// Returns the location of the root directory.
    pub(crate) fn root(&self) -> RootDirectory {
        self.root
    }

    /// Returns the offset of the FS Information Sector in the image, if the volume has one.
    pub(crate) fn fs_info_offset(&self) -> Option<usize> {
        self.fs_info_offset
    }

    /// Returns the offset in the image of the allocation table that is read.
    ///
    /// This is the first one, unless the allocation tables are not mirrored, in which case it is
    /// the one in use.
    pub(crate) fn active_fat_offset(&self) -> usize {
        self.fat_offset + self.fat_size * self.active_fat.unwrap_or(0) as usize
    }

    /// Returns the offsets in the image of the allocation tables that are written.
    ///
    /// These are all of them, unless they are not mirrored, in which case it is the one in use.
    pub(crate) fn written_fat_offsets(&self) -> impl Iterator<Item = usize> + '_ {
        let (first, count): (u32, u32) = match self.active_fat {
            Some(fat) => (fat, 1),
            None => (0, self.fat_count),
        };
        (first..first + count).map(|fat: u32| self.fat_offset + self.fat_size * fat as usize)
    }

    /// Returns the offset of a cluster in the image.
    ///
    /// # Parameters
    ///
    /// - `cluster`: Number of the cluster.
    ///
    /// # Returns
    ///
    /// The offset of the first byte of the cluster.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::IoError`] if the cluster is not in the data region.
    pub(crate) fn cluster_offset(&self, cluster: u32) -> Result<usize, Fat32Error> {
        if !(FIRST_CLUSTER..=self.max_cluster()).contains(&cluster) {
            return Err(Fat32Error::IoError);
        }
        // The data region lies in the image, so this cannot overflow.
        Ok(self.data_offset + (cluster - FIRST_CLUSTER) as usize * self.cluster_size as usize)
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Reads a little-endian 16-bit field of a boot sector.
fn le16(sector: &[u8; BOOT_SECTOR_SIZE], offset: usize) -> u16 {
    u16::from_le_bytes([sector[offset], sector[offset + 1]])
}

/// Reads a little-endian 32-bit field of a boot sector.
fn le32(sector: &[u8; BOOT_SECTOR_SIZE], offset: usize) -> u32 {
    u32::from_le_bytes([
        sector[offset],
        sector[offset + 1],
        sector[offset + 2],
        sector[offset + 3],
    ])
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(all(test, feature = "std"))]
#[allow(clippy::expect_used)]
mod tests;
