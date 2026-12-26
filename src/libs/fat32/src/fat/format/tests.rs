// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use crate::fat::test_images::{
    format as oracle_format,
    mount,
    OracleFs,
};
use ::fatfs::{
    FatType as OracleType,
    FormatVolumeOptions,
    Read as _,
    Write as _,
};
use ::std::{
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

/// Zeroes the boot code of the boot sectors of an image, which only rust-fatfs writes.
fn without_boot_code(image: &mut [u8]) {
    let fat32: bool = image[22] == 0 && image[23] == 0;
    let (start, sectors): (usize, &[usize]) = if fat32 { (90, &[0, 6]) } else { (62, &[0]) };
    let sector_size: usize = usize::from(u16::from_le_bytes([image[11], image[12]]));
    for &sector in sectors {
        image[sector * sector_size + start..sector * sector_size + 510].fill(0);
    }
}

/// Tests that the native formatter lays volumes out as rust-fatfs does, byte for byte but the boot
/// code, by default and with options, and that rust-fatfs reads and writes the volumes.
#[test]
fn formats_as_rust_fatfs_does() {
    const KIB: usize = 1024;
    let fat16_512: (FormatOptions, FormatVolumeOptions) = (
        FormatOptions {
            fat_type: Some(FatType::Fat16),
            bytes_per_cluster: Some(512),
            ..FormatOptions::default()
        },
        FormatVolumeOptions::new()
            .fat_type(OracleType::Fat16)
            .bytes_per_cluster(512),
    );
    let fat32_512: (FormatOptions, FormatVolumeOptions) = (
        FormatOptions {
            fat_type: Some(FatType::Fat32),
            bytes_per_cluster: Some(512),
            ..FormatOptions::default()
        },
        FormatVolumeOptions::new()
            .fat_type(OracleType::Fat32)
            .bytes_per_cluster(512),
    );
    let sectors_4096 = || {
        let options: FormatOptions = FormatOptions {
            bytes_per_sector: Some(4096),
            ..FormatOptions::default()
        };
        (options, FormatVolumeOptions::new().bytes_per_sector(4096))
    };
    let fat32: (FormatOptions, FormatVolumeOptions) = (
        FormatOptions {
            fat_type: Some(FatType::Fat32),
            ..FormatOptions::default()
        },
        FormatVolumeOptions::new().fat_type(OracleType::Fat32),
    );
    let clusters_512: (FormatOptions, FormatVolumeOptions) = (
        FormatOptions {
            bytes_per_cluster: Some(512),
            ..FormatOptions::default()
        },
        FormatVolumeOptions::new().bytes_per_cluster(512),
    );
    let defaults = || (FormatOptions::default(), FormatVolumeOptions::new());
    let cases: [(usize, (FormatOptions, FormatVolumeOptions)); 16] = [
        (64 * KIB, defaults()),
        (100 * KIB, defaults()),
        (702 * KIB, defaults()),
        (1025 * KIB, defaults()),
        (2049 * KIB, defaults()),
        (2062 * KIB, defaults()),
        (4199 * KIB, defaults()),
        (4200 * KIB, defaults()),
        (4384 * KIB, defaults()),
        (16385 * KIB, defaults()),
        (4096 * KIB, fat16_512),
        (40960 * KIB, fat32_512),
        (65536 * KIB, fat32),
        (65536 * KIB, clusters_512),
        (2048 * KIB, sectors_4096()),
        (8192 * KIB, sectors_4096()),
    ];
    for (len, (options, oracle_options)) in cases {
        let mut ours: Vec<u8> = native(len, &options).expect("native format");
        let mut theirs: Vec<u8> = oracle_format(len, oracle_options);
        without_boot_code(&mut ours);
        without_boot_code(&mut theirs);
        let difference: Option<usize> = ours.iter().zip(&theirs).position(|(a, b)| a != b);
        assert_eq!(difference, None, "first difference in the image of {} KiB", len / KIB);

        let fs: OracleFs<'_> = mount(&mut ours);
        let mut file = fs.root_dir().create_file("file.txt").expect("create");
        file.write_all(&[7; 3000]).expect("write");
        drop(file);
        let mut read: Vec<u8> = vec![0; 3000];
        fs.root_dir()
            .open_file("file.txt")
            .expect("open")
            .read_exact(&mut read)
            .expect("read");
        assert!(read.iter().all(|&byte: &u8| byte == 7), "data of the image of {} KiB", len / KIB);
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
