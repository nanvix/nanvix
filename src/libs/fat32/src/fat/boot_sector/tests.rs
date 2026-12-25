// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use crate::fat::test_images::{
    format,
    mount,
    OracleFs,
};
use ::fatfs::FormatVolumeOptions;
use ::std::vec::Vec;

/// One kibibyte.
const KIB: usize = 1024;

/// One mebibyte.
const MIB: usize = 1024 * KIB;

/// Media descriptor that rust-fatfs writes, which also starts each allocation table.
const MEDIA: u8 = 0xF8;

/// Signature at the start of an FS Information Sector.
const FS_INFO_SIGNATURE: [u8; 4] = [0x52, 0x52, 0x61, 0x41];

/// Parses the boot sector of an image.
fn parse(image: &[u8]) -> Result<BootSector, Fat32Error> {
    let sector: [u8; BOOT_SECTOR_SIZE] = image[..BOOT_SECTOR_SIZE]
        .try_into()
        .expect("image should hold a boot sector");
    BootSector::parse(&sector, image.len())
}

/// Returns the variant of FAT that rust-fatfs reads, as a native one.
fn oracle_type(fs: &OracleFs<'_>) -> FatType {
    match fs.fat_type() {
        ::fatfs::FatType::Fat12 => FatType::Fat12,
        ::fatfs::FatType::Fat16 => FatType::Fat16,
        ::fatfs::FatType::Fat32 => FatType::Fat32,
    }
}

/// Returns the first cluster of the first file of the root directory, from its short entry.
fn first_file_cluster(image: &[u8], boot: &BootSector) -> u32 {
    let mut offset: usize = match boot.root() {
        RootDirectory::Region { offset, .. } => offset,
        RootDirectory::Chain { first_cluster } => {
            boot.cluster_offset(first_cluster).expect("root cluster")
        },
    };
    // Long name entries, whose attributes are 0x0F, precede the short entry.
    while image[offset + 11] == 0x0F {
        offset += 32;
    }
    let high: u16 = u16::from_le_bytes([image[offset + 20], image[offset + 21]]);
    let low: u16 = u16::from_le_bytes([image[offset + 26], image[offset + 27]]);
    (u32::from(high) << 16) | u32::from(low)
}

/// Tests that the volumes that rust-fatfs formats have the layouts that rust-fatfs reads.
#[test]
fn parses_the_layouts_that_rust_fatfs_formats() {
    let cases: [(usize, FormatVolumeOptions); 5] = [
        (128 * KIB, FormatVolumeOptions::new()),
        (2 * MIB, FormatVolumeOptions::new().bytes_per_sector(4096)),
        (
            4 * MIB,
            FormatVolumeOptions::new()
                .fat_type(::fatfs::FatType::Fat16)
                .bytes_per_cluster(512),
        ),
        (8 * MIB, FormatVolumeOptions::new()),
        (
            40 * MIB,
            FormatVolumeOptions::new()
                .fat_type(::fatfs::FatType::Fat32)
                .bytes_per_cluster(512),
        ),
    ];
    for (len, options) in cases {
        let mut image: Vec<u8> = format(len, options);
        let boot: BootSector = parse(&image).expect("boot sector should parse");
        let data_offset: u64 = {
            let fs: OracleFs<'_> = mount(&mut image);
            assert_eq!(boot.fat_type(), oracle_type(&fs), "variant of {len} bytes");
            assert_eq!(boot.cluster_size(), fs.cluster_size(), "cluster of {len} bytes");
            let stats: ::fatfs::FileSystemStats = fs.stats().expect("stats");
            assert_eq!(boot.cluster_count(), stats.total_clusters(), "clusters of {len} bytes");
            let mut file = fs.root_dir().create_file("A.TXT").expect("create");
            ::fatfs::Write::write_all(&mut file, b"x").expect("write");
            let extent: ::fatfs::Extent = file.extents().next().expect("extent").expect("extent");
            extent.offset
        };

        let cluster: u32 = first_file_cluster(&image, &boot);
        let offset: usize = boot.cluster_offset(cluster).expect("data offset");
        assert_eq!(offset as u64, data_offset, "data of {len} bytes");
        assert_eq!(image[offset], b'x', "data of {len} bytes");
        let fats: Vec<usize> = boot.written_fat_offsets().collect();
        assert_eq!(fats.len(), 2, "allocation tables of {len} bytes");
        assert_eq!(boot.active_fat_offset(), fats[0], "allocation table of {len} bytes");
        assert!(fats.iter().all(|&fat: &usize| image[fat] == MEDIA), "tables of {len} bytes");
        let fs_info: Option<[u8; 4]> = boot
            .fs_info_offset()
            .map(|at: usize| image[at..at + 4].try_into().expect("bytes"));
        let expected: Option<[u8; 4]> =
            (boot.fat_type() == FatType::Fat32).then_some(FS_INFO_SIGNATURE);
        assert_eq!(fs_info, expected, "FS Information Sector of {len} bytes");
    }
}

/// Tests that a FAT32 volume whose allocation tables are not mirrored reads and writes the one in
/// use only.
#[test]
fn honors_the_active_allocation_table() {
    let options: FormatVolumeOptions = FormatVolumeOptions::new()
        .fat_type(::fatfs::FatType::Fat32)
        .bytes_per_cluster(512);
    let mut image: Vec<u8> = format(40 * MIB, options);
    let fats: Vec<usize> = parse(&image)
        .expect("mirrored")
        .written_fat_offsets()
        .collect();
    image[40] = 0x81;
    let boot: BootSector = parse(&image).expect("not mirrored");
    assert_eq!(boot.active_fat_offset(), fats[1], "read table");
    assert_eq!(boot.written_fat_offsets().collect::<Vec<usize>>(), [fats[1]], "written tables");
}

/// Tests that boot sectors that do not describe a valid volume are rejected.
#[test]
fn rejects_invalid_boot_sectors() {
    let fat12: Vec<u8> = format(128 * KIB, FormatVolumeOptions::new());
    let fat16: Vec<u8> = format(
        4 * MIB,
        FormatVolumeOptions::new()
            .fat_type(::fatfs::FatType::Fat16)
            .bytes_per_cluster(512),
    );
    let fat32: Vec<u8> = format(
        40 * MIB,
        FormatVolumeOptions::new()
            .fat_type(::fatfs::FatType::Fat32)
            .bytes_per_cluster(512),
    );
    let cases: [(&str, &[u8], usize, &[u8]); 13] = [
        ("signature", &fat12, 510, &[0x55, 0x00]),
        ("sector size", &fat12, 11, &[0x00, 0x03]),
        ("cluster size", &fat12, 13, &[3]),
        ("reserved region", &fat12, 14, &[0, 0]),
        ("allocation tables", &fat12, 16, &[0]),
        ("root directory region", &fat12, 17, &[0, 0]),
        ("volume size", &fat12, 19, &[16, 0]),
        ("allocation table size", &fat16, 22, &[1, 0]),
        ("version", &fat32, 42, &[1, 0]),
        ("root cluster", &fat32, 44, &[1, 0, 0, 0]),
        ("active table", &fat32, 40, &[0x82, 0]),
        ("FAT32 root directory region", &fat32, 17, &[0, 2]),
        ("FAT32 table size", &fat32, 22, &[1, 0]),
    ];
    for (field, image, offset, bytes) in cases {
        let mut image: Vec<u8> = image.to_vec();
        image[offset..offset + bytes.len()].copy_from_slice(bytes);
        assert_eq!(parse(&image), Err(Fat32Error::IoError), "invalid {field}");
    }
    assert_eq!(parse(&fat12[..fat12.len() - 512]), Err(Fat32Error::IoError), "truncated image");
}

/// Tests that the FS Information Sector and the backup of the boot sector of a FAT32 volume lie in
/// its reserved region, unless their fields hold 0 or 0xFFFF, which tell that it has none.
#[test]
fn locates_fat32_sectors_in_the_reserved_region() {
    let fat32: Vec<u8> = format(
        40 * MIB,
        FormatVolumeOptions::new()
            .fat_type(::fatfs::FatType::Fat32)
            .bytes_per_cluster(512),
    );
    let reserved: u16 = u16::from_le_bytes([fat32[14], fat32[15]]);
    let with = |offset: usize, sector: u16| -> Result<BootSector, Fat32Error> {
        let mut image: Vec<u8> = fat32.clone();
        image[offset..offset + 2].copy_from_slice(&sector.to_le_bytes());
        parse(&image)
    };
    for (field, offset) in [("FS Information Sector", 48), ("backup boot sector", 50)] {
        for sector in [reserved, reserved + 1] {
            assert_eq!(with(offset, sector), Err(Fat32Error::IoError), "{field} at {sector}");
        }
        for sector in [0, reserved - 1, 0xFFFF] {
            assert!(with(offset, sector).is_ok(), "{field} at {sector}");
        }
    }
    for sector in [0, 0xFFFF] {
        let boot: BootSector = with(48, sector).expect("volume without FS Information Sector");
        assert_eq!(boot.fs_info_offset(), None, "FS Information Sector at {sector}");
    }
    let boot: BootSector = with(48, reserved - 1).expect("last reserved sector");
    assert_eq!(boot.fs_info_offset(), Some(usize::from(reserved - 1) * 512), "last reserved");
}

/// Tests that only the clusters of the data region have offsets.
#[test]
fn cluster_offsets_cover_the_data_region() {
    let boot: BootSector = parse(&format(128 * KIB, FormatVolumeOptions::new())).expect("parse");
    let last: usize = boot
        .cluster_offset(boot.max_cluster())
        .expect("last cluster");
    assert!(last + boot.cluster_size() as usize <= 128 * KIB, "last cluster lies in the volume");
    for cluster in [0, 1, boot.max_cluster() + 1] {
        assert_eq!(boot.cluster_offset(cluster), Err(Fat32Error::IoError), "cluster {cluster}");
    }
}
