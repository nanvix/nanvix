// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use crate::{
    fat::{
        file::FatFile,
        host_image::FatImage,
    },
    path::FatResolvedPath,
};
use ::std::{
    string::String,
    vec,
    vec::Vec,
};

/// Formats an image with the native formatter.
fn native(len: usize, options: &FormatOptions) -> Result<Vec<u8>, Fat32Error> {
    let mut image: Vec<u8> = vec![0; len];
    // SAFETY: The image outlives the view of it.
    let raw: Image = unsafe { Image::new(image.as_mut_ptr(), len, true) }?;
    format(&raw, options)?;
    Ok(image)
}

/// Zeroes the boot code of the boot sectors of an image, which only rust-fatfs wrote.
fn without_boot_code(image: &mut [u8]) {
    let fat32: bool = image[22] == 0 && image[23] == 0;
    let (start, sectors): (usize, &[usize]) = if fat32 { (90, &[0, 6]) } else { (62, &[0]) };
    let sector_size: usize = usize::from(u16::from_le_bytes([image[11], image[12]]));
    for &sector in sectors {
        image[sector * sector_size + start..sector * sector_size + 510].fill(0);
    }
}

/// Returns the 64-bit FNV-1a hash of some data.
fn fnv1a(data: &[u8]) -> u64 {
    data.iter()
        .fold(0xCBF2_9CE4_8422_2325, |hash: u64, &byte: &u8| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01B3)
        })
}

/// Tests that the native formatter lays volumes out as rust-fatfs, which formatted the images of
/// Nanvix before, does, byte for byte but the boot code, by default and with options, and that the
/// volumes can be written and read.
///
/// The images hash to what the images that rust-fatfs formatted with the same options hashed to,
/// without their boot code.
#[test]
fn formats_as_rust_fatfs_does() {
    const KIB: usize = 1024;
    let fat16_512: FormatOptions = FormatOptions {
        fat_type: Some(FatType::Fat16),
        bytes_per_cluster: Some(512),
        ..FormatOptions::default()
    };
    let fat32_512: FormatOptions = FormatOptions {
        fat_type: Some(FatType::Fat32),
        bytes_per_cluster: Some(512),
        ..FormatOptions::default()
    };
    let sectors_4096: FormatOptions = FormatOptions {
        bytes_per_sector: Some(4096),
        ..FormatOptions::default()
    };
    let fat32: FormatOptions = FormatOptions {
        fat_type: Some(FatType::Fat32),
        ..FormatOptions::default()
    };
    let clusters_512: FormatOptions = FormatOptions {
        bytes_per_cluster: Some(512),
        ..FormatOptions::default()
    };
    let defaults: FormatOptions = FormatOptions::default();
    let cases: [(usize, FormatOptions, u64); 16] = [
        (64 * KIB, defaults, 0x6BE0_6816_127B_91AA),
        (100 * KIB, defaults, 0xDAE1_7598_6F61_6C82),
        (702 * KIB, defaults, 0xC7FB_285C_4425_4AB7),
        (1025 * KIB, defaults, 0x8693_23CE_9958_67C3),
        (2049 * KIB, defaults, 0xD179_3A81_B1E3_E159),
        (2062 * KIB, defaults, 0x1FED_8822_2E29_B8BF),
        (4199 * KIB, defaults, 0x68AC_0EE0_95ED_BBB2),
        (4200 * KIB, defaults, 0xE01A_7FBE_F266_44DB),
        (4384 * KIB, defaults, 0x5CE7_03D8_5B07_D5AA),
        (16385 * KIB, defaults, 0xDC50_E591_AE7E_352A),
        (4096 * KIB, fat16_512, 0x918B_DDEC_40FF_D337),
        (40960 * KIB, fat32_512, 0x84A2_915C_DDDE_3898),
        (65536 * KIB, fat32, 0x95E0_3F2B_B04A_5B69),
        (65536 * KIB, clusters_512, 0x95E0_3F2B_B04A_5B69),
        (2048 * KIB, sectors_4096, 0xE487_6057_E504_5DDE),
        (8192 * KIB, sectors_4096, 0xEE7A_1C58_1B94_BF9C),
    ];
    for (len, options, hash) in cases {
        let mut ours: Vec<u8> = native(len, &options).expect("native format");
        without_boot_code(&mut ours);
        assert_eq!(fnv1a(&ours), hash, "image of {} KiB", len / KIB);

        let image: FatImage = FatImage::open(ours).expect("open");
        image.create_file("file.txt", &[7; 3000]).expect("create");
        let path: FatResolvedPath = FatResolvedPath::new(String::from("file.txt")).expect("path");
        let mut file: FatFile<'_> = image
            .fat()
            .open(&path, true, false, false, false)
            .expect("open");
        let mut read: Vec<u8> = vec![0; 4000];
        assert_eq!(file.read(&mut read).expect("read"), 3000, "image of {} KiB", len / KIB);
        assert!(read[..3000].iter().all(|&byte: &u8| byte == 7), "image of {} KiB", len / KIB);
    }
}
/// Tests the layouts of volumes too large to format in a test against what rust-fatfs lays out:
/// sizes of clusters and allocation tables, and numbers of clusters.
#[test]
fn lays_large_volumes_out_as_rust_fatfs_does() {
    const MIB: usize = 1024 * 1024;
    // (size, variant, sectors per cluster, reserved sectors, sectors per table, clusters).
    let cases: [(usize, FatType, u32, u32, u32, u32); 6] = [
        (64 * MIB, FatType::Fat16, 4, 1, 128, 32695),
        (128 * MIB, FatType::Fat16, 4, 1, 256, 65399),
        (256 * MIB, FatType::Fat16, 8, 1, 256, 65467),
        (512 * MIB - 1024, FatType::Fat16, 16, 1, 256, 65501),
        (512 * MIB, FatType::Fat32, 8, 8, 1023, 130815),
        (600 * MIB, FatType::Fat32, 8, 8, 1198, 153299),
    ];
    for (len, fat_type, sectors_per_cluster, reserved_sectors, fat_sectors, clusters) in cases {
        let layout: Layout = Layout::new(len, &FormatOptions::default()).expect("layout");
        let actual = (layout.fat_type, layout.sectors_per_cluster, layout.reserved_sectors);
        assert_eq!(actual, (fat_type, sectors_per_cluster, reserved_sectors), "{} MiB", len / MIB);
        assert_eq!(
            (layout.fat_sectors, layout.cluster_count),
            (fat_sectors, clusters),
            "{} MiB",
            len / MIB
        );
    }
}

/// Tests that options that are not valid, and volumes that cannot hold what the options ask for,
/// are rejected, and that a read-only image is not formatted.
#[test]
fn rejects_what_cannot_be_formatted() {
    let invalid: [(usize, FormatOptions); 5] = [
        (4096, FormatOptions::default()),
        (
            65536,
            FormatOptions {
                bytes_per_sector: Some(300),
                ..FormatOptions::default()
            },
        ),
        (
            65536,
            FormatOptions {
                bytes_per_cluster: Some(1536),
                ..FormatOptions::default()
            },
        ),
        (
            4 << 20,
            FormatOptions {
                fat_type: Some(FatType::Fat32),
                ..FormatOptions::default()
            },
        ),
        (
            8 << 20,
            FormatOptions {
                fat_type: Some(FatType::Fat12),
                bytes_per_cluster: Some(512),
                ..FormatOptions::default()
            },
        ),
    ];
    for (len, options) in invalid {
        assert_eq!(native(len, &options).err(), Some(Fat32Error::InvalidArgument), "{options:?}");
    }
    let mut buf: Vec<u8> = vec![0; 65536];
    // SAFETY: The buffer outlives the view of it.
    let image: Image = unsafe { Image::new(buf.as_mut_ptr(), buf.len(), false) }.expect("image");
    assert_eq!(format(&image, &FormatOptions::default()), Err(Fat32Error::ReadOnly));
}
