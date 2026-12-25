// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Formatting of FAT volumes.
//!
//! The formatter lays a volume out as rust-fatfs, which formatted the images of Nanvix so far, does
//! by default, so that images keep their variants, clusters and free space: FAT12 below 4200 KiB,
//! FAT16 below 512 MiB, and FAT32 above; clusters of up to 32 KiB, by the size of the volume; two
//! allocation tables, large enough for the entries of all clusters; 512 root entries on FAT12 and
//! FAT16; 8 reserved sectors on FAT32, with the FS Information Sector at sector 1 and a copy of the
//! boot sector at sector 6.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    error::Fat32Error,
    fat::{
        boot_sector::{
            FatType,
            BOOT_SECTOR_SIZE,
            FIRST_CLUSTER,
        },
        dir_entry::ENTRY_SIZE,
        image::Image,
    },
};

//==================================================================================================
// Constants
//==================================================================================================

/// One kibibyte.
const KIB: u64 = 1024;

/// One mebibyte.
const MIB: u64 = 1024 * KIB;

/// One gibibyte.
const GIB: u64 = 1024 * MIB;

/// Size from which a volume is FAT16 by default.
const FAT16_FROM: u64 = 4200 * KIB;

/// Size from which a volume is FAT32 by default.
const FAT32_FROM: u64 = 512 * MIB;

/// Number of clusters that a FAT12 volume has at most by default, counting its sectors that hold no
/// data too: it gets the smallest clusters that leave it no more.
const FAT12_CLUSTER_TARGET: u64 = 2048;

/// Largest size of the clusters that a volume gets by default.
const MAX_DEFAULT_CLUSTER_SIZE: u32 = 32768;

/// Size of the clusters of FAT16 by default, by largest size of a volume.
const FAT16_CLUSTERS: [(u64, u32); 6] = [
    (16 * MIB, 1024),
    (128 * MIB, 2048),
    (256 * MIB, 4096),
    (512 * MIB, 8192),
    (GIB, 16384),
    (u64::MAX, MAX_DEFAULT_CLUSTER_SIZE),
];

/// Size of the clusters of FAT32 by default, by largest size of a volume.
const FAT32_CLUSTERS: [(u64, u32); 5] = [
    (260 * MIB, 512),
    (8 * GIB, 4096),
    (16 * GIB, 8192),
    (32 * GIB, 16384),
    (u64::MAX, MAX_DEFAULT_CLUSTER_SIZE),
];

/// Largest number of sectors in a cluster.
const MAX_SECTORS_PER_CLUSTER: u32 = 128;

/// Number of allocation tables.
const FAT_COUNT: u32 = 2;

/// Number of entries of the root directory region of FAT12 and FAT16.
const ROOT_ENTRIES: u32 = 512;

/// Number of reserved sectors of FAT12 and FAT16, which hold the boot sector.
const RESERVED_SECTORS: u32 = 1;

/// Number of reserved sectors of FAT32.
const FAT32_RESERVED_SECTORS: u32 = 8;

/// Sector of the FS Information Sector of FAT32.
const FS_INFO_SECTOR: u16 = 1;

/// Sector of the copy of the boot sector of FAT32.
const BACKUP_BOOT_SECTOR: u16 = 6;

/// Media descriptor of a fixed disk.
const MEDIA: u8 = 0xF8;

/// Identifier of the volume, which is fixed so that images are reproducible.
const VOLUME_ID: u32 = 0x1234_5678;

/// Label of the volume.
const LABEL: &[u8; 11] = b"NO NAME    ";

/// Name of the system that formatted the volume, which most implementations expect.
const OEM_NAME: &[u8; 8] = b"MSWIN4.1";

/// Sectors per track and heads, which a volume in memory does not use.
const GEOMETRY: [u16; 2] = [32, 64];

/// Signature of the extended boot sector.
const EXTENDED_BOOT_SIGNATURE: u8 = 0x29;

/// Physical drive number of a fixed disk.
const FIXED_DRIVE: u8 = 0x80;

//==================================================================================================
// Structures
//==================================================================================================

/// Options of the formatter, which choose as rust-fatfs does by default when they are `None`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct FormatOptions {
    /// Variant of FAT.
    pub(crate) fat_type: Option<FatType>,
    /// Number of bytes in a sector, 512 by default.
    pub(crate) bytes_per_sector: Option<u32>,
    /// Number of bytes in a cluster.
    pub(crate) bytes_per_cluster: Option<u32>,
}

/// Layout of a volume to format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Layout {
    /// Variant of FAT.
    fat_type: FatType,
    /// Number of bytes in a sector.
    bytes_per_sector: u32,
    /// Number of sectors in a cluster.
    sectors_per_cluster: u32,
    /// Number of reserved sectors.
    reserved_sectors: u32,
    /// Number of entries of the root directory region.
    root_entries: u32,
    /// Number of sectors of the volume.
    total_sectors: u32,
    /// Number of sectors in an allocation table.
    fat_sectors: u32,
    /// Number of clusters of the data region.
    cluster_count: u32,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl Layout {
    /// Lays a volume out.
    ///
    /// A variant of FAT that the options do not choose is chosen by the size of the volume, unless
    /// the clusters that the options choose are too many or too few for it: then the variant whose
    /// range holds them is.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::InvalidArgument`] if the options are not valid, or if the volume cannot hold
    ///   the variant of FAT that they ask for.
    fn new(len: usize, options: &FormatOptions) -> Result<Self, Fat32Error> {
        let bytes_per_sector: u32 = options.bytes_per_sector.unwrap_or(512);
        if !matches!(bytes_per_sector, 512 | 1024 | 2048 | 4096) {
            return Err(Fat32Error::InvalidArgument);
        }
        let total_sectors: u32 = u32::try_from(len as u64 / u64::from(bytes_per_sector))
            .map_err(|_| Fat32Error::InvalidArgument)?;
        let size: u64 = u64::from(total_sectors) * u64::from(bytes_per_sector);
        let fat_type: FatType = options.fat_type.unwrap_or(if size < FAT16_FROM {
            FatType::Fat12
        } else if size < FAT32_FROM {
            FatType::Fat16
        } else {
            FatType::Fat32
        });
        let cluster_size: u32 = match options.bytes_per_cluster {
            Some(cluster_size) => cluster_size,
            None => default_cluster_size(fat_type, size, total_sectors, bytes_per_sector),
        };
        let sectors_per_cluster: u32 = cluster_size / bytes_per_sector;
        if !cluster_size.is_multiple_of(bytes_per_sector)
            || !sectors_per_cluster.is_power_of_two()
            || sectors_per_cluster > MAX_SECTORS_PER_CLUSTER
        {
            return Err(Fat32Error::InvalidArgument);
        }
        let layout = |fat_type: FatType| {
            Self::fit(fat_type, bytes_per_sector, sectors_per_cluster, total_sectors)
        };
        match options.fat_type {
            Some(fat_type) => layout(fat_type),
            None => layout(fat_type)
                .or_else(|_| layout(FatType::Fat12))
                .or_else(|_| layout(FatType::Fat16))
                .or_else(|_| layout(FatType::Fat32)),
        }
    }

    /// Lays a volume of a variant of FAT out, with clusters of a size.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::InvalidArgument`] if the variant cannot have as many clusters as the volume
    ///   holds.
    fn fit(
        fat_type: FatType,
        bytes_per_sector: u32,
        sectors_per_cluster: u32,
        total_sectors: u32,
    ) -> Result<Self, Fat32Error> {
        let (reserved_sectors, root_entries): (u32, u32) = match fat_type {
            FatType::Fat32 => (FAT32_RESERVED_SECTORS, 0),
            FatType::Fat12 | FatType::Fat16 => (RESERVED_SECTORS, ROOT_ENTRIES),
        };
        let root_sectors: u32 = (root_entries * ENTRY_SIZE as u32).div_ceil(bytes_per_sector);
        let fixed: u32 = reserved_sectors + root_sectors;
        let rest: u64 = u64::from(
            total_sectors
                .checked_sub(fixed)
                .ok_or(Fat32Error::InvalidArgument)?,
        );

        // Tables of `F` sectors of `B` bytes hold the entries of `N` clusters, and the first two
        // entries, if `F * B * 8 >= bits * (N + 2)`; and the clusters number at most
        // `(rest - 2 * F) / spc`, so tables of `F` sectors are large enough if
        // `F * (B * 8 * spc / bits + 2) >= rest + 2 * spc`. Rounding `B * 8 * spc / bits` down to
        // whole entries makes the tables of some FAT12 volumes a sector larger than they need be,
        // as rust-fatfs makes them.
        let spc: u64 = u64::from(sectors_per_cluster);
        let entries: u64 = u64::from(bytes_per_sector) * 8 * spc / u64::from(fat_type.entry_bits());
        let fat_sectors: u32 =
            u32::try_from((rest + 2 * spc).div_ceil(entries + u64::from(FAT_COUNT)))
                .map_err(|_| Fat32Error::InvalidArgument)?;
        let data: u32 = total_sectors
            .checked_sub(fixed + FAT_COUNT * fat_sectors)
            .ok_or(Fat32Error::InvalidArgument)?;
        let cluster_count: u32 = data / sectors_per_cluster;
        let fits: bool = match fat_type {
            FatType::Fat12 => (1..=4084).contains(&cluster_count),
            FatType::Fat16 => (4085..=65524).contains(&cluster_count),
            FatType::Fat32 => (65525..=0x0FFF_FFF5).contains(&cluster_count),
        };
        if !fits {
            return Err(Fat32Error::InvalidArgument);
        }
        Ok(Self {
            fat_type,
            bytes_per_sector,
            sectors_per_cluster,
            reserved_sectors,
            root_entries,
            total_sectors,
            fat_sectors,
            cluster_count,
        })
    }

    /// Returns the offset of a sector in the image.
    fn offset(&self, sector: u32) -> usize {
        // The volume fits in the image, so every offset in it fits in `usize`.
        (u64::from(sector) * u64::from(self.bytes_per_sector)) as usize
    }

    /// Returns the boot sector of the volume.
    fn boot_sector(&self) -> [u8; BOOT_SECTOR_SIZE] {
        let mut sector: [u8; BOOT_SECTOR_SIZE] = [0; BOOT_SECTOR_SIZE];
        let mut put = |offset: usize, bytes: &[u8]| {
            sector[offset..offset + bytes.len()].copy_from_slice(bytes);
        };
        let fat32: bool = self.fat_type == FatType::Fat32;
        put(0, &[0xEB, if fat32 { 0x58 } else { 0x3C }, 0x90]);
        put(3, OEM_NAME);
        put(11, &le16(self.bytes_per_sector));
        put(13, &[self.sectors_per_cluster as u8]);
        put(14, &le16(self.reserved_sectors));
        put(16, &[FAT_COUNT as u8]);
        put(17, &le16(self.root_entries));
        // A volume of fewer than 65536 sectors other than FAT32 counts them in 16 bits.
        match u16::try_from(self.total_sectors) {
            Ok(sectors) if !fat32 => put(19, &sectors.to_le_bytes()),
            _ => put(32, &self.total_sectors.to_le_bytes()),
        }
        put(21, &[MEDIA]);
        put(24, &GEOMETRY[0].to_le_bytes());
        put(26, &GEOMETRY[1].to_le_bytes());
        let (extended, fs_type): (usize, &[u8; 8]) = match self.fat_type {
            FatType::Fat12 => (36, b"FAT12   "),
            FatType::Fat16 => (36, b"FAT16   "),
            FatType::Fat32 => (64, b"FAT32   "),
        };
        if fat32 {
            put(36, &self.fat_sectors.to_le_bytes());
            put(44, &FIRST_CLUSTER.to_le_bytes());
            put(48, &FS_INFO_SECTOR.to_le_bytes());
            put(50, &BACKUP_BOOT_SECTOR.to_le_bytes());
        } else {
            put(22, &le16(self.fat_sectors));
        }
        // rust-fatfs gives FAT12 volumes the drive number of a floppy disk.
        put(
            extended,
            &[if self.fat_type == FatType::Fat12 {
                0
            } else {
                FIXED_DRIVE
            }],
        );
        put(extended + 2, &[EXTENDED_BOOT_SIGNATURE]);
        put(extended + 3, &VOLUME_ID.to_le_bytes());
        put(extended + 7, LABEL);
        put(extended + 18, fs_type);
        put(510, &[0x55, 0xAA]);
        sector
    }

    /// Marks the entries of an allocation table that follow the entry of the last cluster, those
    /// that fit in the table whole, as ends of chains, as rust-fatfs does, so that nothing takes
    /// them for free clusters.
    fn end_tail(&self, image: &Image, fat: usize) -> Result<(), Fat32Error> {
        let fat_bits: u64 = u64::from(self.fat_sectors) * u64::from(self.bytes_per_sector) * 8;
        let capacity: u64 = fat_bits / u64::from(self.fat_type.entry_bits());
        for entry in (u64::from(self.cluster_count) + u64::from(FIRST_CLUSTER))..capacity {
            // The entries lie in the table, which lies in the image, so their offsets fit in `usize`.
            let entry: usize = entry as usize;
            match self.fat_type {
                FatType::Fat12 => {
                    let at: usize = fat + entry + entry / 2;
                    let pair: u16 = image.read_u16(at)?;
                    let mask: u16 = if entry.is_multiple_of(2) {
                        0x0FFF
                    } else {
                        0xFFF0
                    };
                    image.write_u16(at, pair | mask)?;
                },
                FatType::Fat16 => image.write_u16(fat + entry * 2, 0xFFFF)?,
                FatType::Fat32 => image.write_u32(fat + entry * 4, 0x0FFF_FFFF)?,
            }
        }
        Ok(())
    }

    /// Writes the volume to an image.
    fn write(&self, image: &Image) -> Result<(), Fat32Error> {
        let first_fat: u32 = self.reserved_sectors;
        let data: u32 = first_fat + FAT_COUNT * self.fat_sectors;
        let root_sectors: u32 =
            (self.root_entries * ENTRY_SIZE as u32).div_ceil(self.bytes_per_sector);
        let sector_size: usize = self.bytes_per_sector as usize;
        let cluster_size: usize = sector_size * self.sectors_per_cluster as usize;

        // Zero the reserved region, the allocation tables, the root directory region, and the first
        // cluster, which the root directory of FAT32 takes.
        image.fill(0, self.offset(data + root_sectors) + cluster_size, 0)?;
        let boot: [u8; BOOT_SECTOR_SIZE] = self.boot_sector();
        image.write(0, &boot)?;

        // The first two entries of each table hold the media descriptor and an end of chain, and the
        // root directory of FAT32 takes the first cluster.
        let start: &[u8] = match self.fat_type {
            FatType::Fat12 => &[MEDIA, 0xFF, 0xFF],
            FatType::Fat16 => &[MEDIA, 0xFF, 0xFF, 0xFF],
            FatType::Fat32 => &[
                MEDIA, 0xFF, 0xFF, 0x0F, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x0F,
            ],
        };
        for fat in 0..FAT_COUNT {
            let offset: usize = self.offset(first_fat + fat * self.fat_sectors);
            image.write(offset, start)?;
            self.end_tail(image, offset)?;
        }

        if self.fat_type == FatType::Fat32 {
            let fs_info: usize = self.offset(u32::from(FS_INFO_SECTOR));
            let fields: [(usize, u32); 5] = [
                (0, 0x4161_5252),
                (484, 0x6141_7272),
                (488, self.cluster_count - 1),
                (492, FIRST_CLUSTER + 1),
                (508, 0xAA55_0000),
            ];
            for (offset, value) in fields {
                image.write_u32(fs_info + offset, value)?;
            }
            image.write(self.offset(u32::from(BACKUP_BOOT_SECTOR)), &boot)?;
        }
        Ok(())
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Formats the volume that an image holds, which takes the whole image.
///
/// # Parameters
///
/// - `image`: The image.
/// - `options`: Options of the formatter.
///
/// # Errors
///
/// - [`Fat32Error::InvalidArgument`] if the options are not valid, or if the image cannot hold the
///   volume that they ask for.
/// - [`Fat32Error::ReadOnly`] if the image is read-only.
pub(crate) fn format(image: &Image, options: &FormatOptions) -> Result<(), Fat32Error> {
    Layout::new(image.len(), options)?.write(image)
}

/// Formats a FAT volume that takes a whole image, laid out as rust-fatfs laid the volumes of Nanvix
/// out by default: FAT12 below 4200 KiB, FAT16 below 512 MiB, and FAT32 above.
///
/// # Parameters
///
/// - `image`: The image, whose contents the volume replaces.
///
/// # Errors
///
/// - [`Fat32Error::InvalidArgument`] if the image is too small to hold a FAT volume.
pub fn format_volume(image: &mut [u8]) -> Result<(), Fat32Error> {
    // SAFETY: The slice is valid for reads and writes for the duration of the call, which accesses
    // it only through the image.
    let image: Image = unsafe { Image::new(image.as_mut_ptr(), image.len(), true)? };
    format(&image, &FormatOptions::default())
}

/// Returns the size of the clusters that rust-fatfs gives a volume by default.
fn default_cluster_size(
    fat_type: FatType,
    size: u64,
    total_sectors: u32,
    bytes_per_sector: u32,
) -> u32 {
    let table: &[(u64, u32)] = match fat_type {
        // The smallest clusters that leave at most 2048 of them, up to the largest default size.
        FatType::Fat12 => {
            let sectors: u64 = u64::from(total_sectors).div_ceil(FAT12_CLUSTER_TARGET);
            let sectors: u32 =
                u32::try_from(sectors.max(1).next_power_of_two()).unwrap_or(u32::MAX);
            return sectors
                .saturating_mul(bytes_per_sector)
                .min(MAX_DEFAULT_CLUSTER_SIZE)
                .max(bytes_per_sector);
        },
        FatType::Fat16 => &FAT16_CLUSTERS,
        FatType::Fat32 => &FAT32_CLUSTERS,
    };
    let cluster_size: u32 = table
        .iter()
        .find(|&&(largest, _): &&(u64, u32)| size <= largest)
        .map_or(MAX_DEFAULT_CLUSTER_SIZE, |&(_, cluster_size): &(u64, u32)| cluster_size);
    cluster_size.max(bytes_per_sector)
}

/// Returns a 16-bit field of a boot sector, of a value that fits in it.
fn le16(value: u32) -> [u8; 2] {
    u16::try_from(value).unwrap_or(u16::MAX).to_le_bytes()
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(all(test, feature = "std"))]
#[allow(clippy::expect_used)]
mod tests;
