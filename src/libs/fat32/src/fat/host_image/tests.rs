// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use super::FatImage;
use crate::{
    error::Fat32Error,
    fat::{
        test_images::{
            self,
            OracleFs,
        },
        FatStats,
    },
    path::FatResolvedPath,
};
use ::fatfs::Read;
use ::std::{
    string::String,
    vec,
    vec::Vec,
};

//==================================================================================================
// Constants
//==================================================================================================

/// Size of the images that the tests build: a FAT12 volume.
const IMAGE_SIZE: usize = 1024 * 1024;

//==================================================================================================
// Unit Tests
//==================================================================================================

/// Tests that the files and directories of an image survive it being closed and opened again, and
/// that rust-fatfs reads them.
#[test]
fn builds_images_that_others_read() {
    let data: Vec<u8> = (0..5000).map(|i: u32| (i % 251) as u8).collect();
    let image: FatImage = FatImage::format(IMAGE_SIZE).expect("format should succeed");
    image.create_dir("dir").expect("create_dir should succeed");
    image
        .create_file("dir/A Long File Name.bin", &data)
        .expect("create_file should succeed");
    image
        .create_file("empty.txt", &[])
        .expect("create_file should succeed");

    let image: FatImage = FatImage::open(image.into_bytes()).expect("open should succeed");
    let path: FatResolvedPath =
        FatResolvedPath::new(String::from("dir/A Long File Name.bin")).expect("valid path");
    assert_eq!(image.fat().stat(&path).expect("stat should succeed").size, 5000);

    let mut bytes: Vec<u8> = image.into_bytes();
    let oracle: OracleFs<'_> = test_images::mount(&mut bytes);
    let mut file = oracle
        .root_dir()
        .open_file("dir/A Long File Name.bin")
        .expect("rust-fatfs should open the file");
    let mut read: Vec<u8> = Vec::new();
    let mut buf: [u8; 512] = [0; 512];
    loop {
        match file
            .read(&mut buf)
            .expect("rust-fatfs should read the file")
        {
            0 => break,
            count => read.extend_from_slice(&buf[..count]),
        }
    }
    assert_eq!(read, data, "rust-fatfs should read the data of the file");
    oracle
        .root_dir()
        .open_file("empty.txt")
        .expect("rust-fatfs should open the empty file");
}

/// Tests that an image reports what keeps it from holding a file, and that an image that holds no
/// FAT volume cannot be opened.
#[test]
fn reports_errors() {
    let image: FatImage = FatImage::format(IMAGE_SIZE).expect("format should succeed");
    let stats: FatStats = image.fat().stats().expect("stats should succeed");
    let free: usize = stats.free_clusters as usize * stats.cluster_size as usize;
    assert_eq!(
        image.create_file("big.bin", &vec![0; free + 1]),
        Err(Fat32Error::NoSpace),
        "a file larger than the free space should not fit"
    );
    assert_eq!(image.create_dir("/absolute"), Err(Fat32Error::InvalidPath));
    assert_eq!(FatImage::open(vec![0; IMAGE_SIZE]).err(), Some(Fat32Error::IoError));
    assert_eq!(FatImage::open(Vec::new()).err(), Some(Fat32Error::InvalidArgument));
    assert_eq!(FatImage::format(512).err(), Some(Fat32Error::InvalidArgument));
}
