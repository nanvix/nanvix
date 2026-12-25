// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use ::fat32::{
    FatFile,
    FatImage,
    FatResolvedPath,
};
use ::std::path::Path;

use super::check_one_extent;

//==================================================================================================
// Constants
//==================================================================================================

/// Size of the in-memory images that the tests format.
const IMAGE_SIZE: usize = 4 * 1024 * 1024;

//==================================================================================================
// Helpers
//==================================================================================================

/// Formats an in-memory FAT image, as `mkfatfs()` formats one, and opens it.
fn format_memory_fs() -> FatImage {
    FatImage::format(IMAGE_SIZE).expect("failed to format the image")
}

/// Returns the size of the clusters of `image`.
fn cluster_size(image: &FatImage) -> usize {
    image
        .fat()
        .stats()
        .expect("failed to read the statistics of the image")
        .cluster_size as usize
}

/// Writes `data` at the position of `file`.
fn write(file: &mut FatFile<'_>, data: &[u8]) {
    assert_eq!(file.write(data).expect("failed to write the file"), data.len());
}

//==================================================================================================
// Unit Tests
//==================================================================================================

/// A file written at once is one extent, however many clusters it spans.
#[test]
fn file_written_at_once_is_one_extent() {
    let image: FatImage = format_memory_fs();
    let cluster_size: usize = cluster_size(&image);

    image
        .create_file("big.bin", &vec![0xA5; 3 * cluster_size + 1])
        .expect("failed to create the file");

    check_one_extent(image.fat(), "big.bin", Path::new("big.bin"))
        .expect("a contiguous file was rejected");
}

/// An empty file has no extent, and passes the check.
#[test]
fn empty_file_has_no_extent() {
    let image: FatImage = format_memory_fs();
    image
        .create_file("empty.bin", &[])
        .expect("failed to create the file");

    check_one_extent(image.fat(), "empty.bin", Path::new("empty.bin"))
        .expect("an empty file was rejected");
}

/// A file whose clusters are interleaved with those of another file is split into several
/// extents, and fails the check with an error that names it.
#[test]
fn interleaved_file_fails_check() {
    let image: FatImage = format_memory_fs();
    let cluster_size: usize = cluster_size(&image);
    let path = |name: &str| FatResolvedPath::new(String::from(name)).expect("invalid path");
    let mut fragmented: FatFile<'_> = image
        .fat()
        .create_new(&path("fragmented.bin"), false, true)
        .expect("failed to create the file");
    let mut other: FatFile<'_> = image
        .fat()
        .create_new(&path("other.bin"), false, true)
        .expect("failed to create the other file");

    write(&mut fragmented, &vec![1; cluster_size]);
    write(&mut other, b"interleaved");
    write(&mut fragmented, &vec![2; cluster_size]);
    drop((fragmented, other));

    let error: std::io::Error =
        check_one_extent(image.fat(), "fragmented.bin", Path::new("fragmented.bin"))
            .expect_err("a fragmented file passed the check");
    let message: String = error.to_string();
    assert!(message.contains("fragmented.bin is split into several extents"), "{message}");
}
