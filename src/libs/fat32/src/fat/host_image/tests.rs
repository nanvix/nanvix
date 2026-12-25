// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use super::FatImage;
use crate::{
    error::Fat32Error,
    fat::{
        FatFile,
        FatStats,
    },
    path::FatResolvedPath,
};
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

/// Tests that the files and directories of an image survive it being closed and opened again.
#[test]
fn builds_images_that_survive_reopening() {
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
    let path = |path: &str| FatResolvedPath::new(String::from(path)).expect("valid path");
    let mut file: FatFile<'_> = image
        .fat()
        .open(&path("dir/A Long File Name.bin"), true, false, false, false)
        .expect("open should succeed");
    let mut read: Vec<u8> = vec![0; 6000];
    assert_eq!(file.read(&mut read).expect("read should succeed"), 5000);
    assert_eq!(read[..5000], data, "the file should keep its data");
    let empty = image
        .fat()
        .stat(&path("empty.txt"))
        .expect("stat should succeed");
    assert_eq!((empty.size, empty.is_dir), (0, false), "the empty file should stay empty");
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
