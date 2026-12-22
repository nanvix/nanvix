// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use ::std::{
    io::Cursor,
    path::Path,
};

use super::{
    check_one_extent,
    extent_count,
};

//==================================================================================================
// Constants
//==================================================================================================

/// Size of the in-memory images that the tests format.
const IMAGE_SIZE: usize = 4 * 1024 * 1024;

//==================================================================================================
// Helpers
//==================================================================================================

/// An in-memory FAT file system.
type MemoryFs = fatfs::FileSystem<fatfs::StdIoWrapper<Cursor<Vec<u8>>>>;

/// Formats an in-memory FAT image, as `mkfatfs()` formats a file, and opens it.
fn format_memory_fs() -> MemoryFs {
    let mut image: Cursor<Vec<u8>> = Cursor::new(vec![0u8; IMAGE_SIZE]);
    fatfs::format_volume(
        &mut fatfs::StdIoWrapper::new(&mut image),
        fatfs::FormatVolumeOptions::new(),
    )
    .expect("failed to format the image");
    image.set_position(0);
    fatfs::FileSystem::new(fatfs::StdIoWrapper::new(image), fatfs::FsOptions::new())
        .expect("failed to open the image")
}

/// Writes `data` at the position of `file`, and flushes it.
fn write<IO, TP, OCC>(file: &mut fatfs::File<'_, IO, TP, OCC>, data: &[u8])
where
    IO: fatfs::ReadWriteSeek,
    TP: fatfs::TimeProvider,
{
    fatfs::Write::write_all(file, data).expect("failed to write the file");
    fatfs::Write::flush(file).expect("failed to flush the file");
}

//==================================================================================================
// Unit Tests
//==================================================================================================

/// A file written at once is one extent, however many clusters it spans.
#[test]
fn file_written_at_once_is_one_extent() {
    let fs: MemoryFs = format_memory_fs();
    let cluster_size: usize = fs.cluster_size() as usize;
    let mut file = fs
        .root_dir()
        .create_file("big.bin")
        .expect("failed to create the file");

    write(&mut file, &vec![0xA5; 3 * cluster_size + 1]);

    assert_eq!(extent_count(&mut file).expect("failed to count the extents"), 1);
    check_one_extent(&mut file, Path::new("big.bin")).expect("a contiguous file was rejected");
}

/// An empty file has no extent, and passes the check.
#[test]
fn empty_file_has_no_extent() {
    let fs: MemoryFs = format_memory_fs();
    let mut file = fs
        .root_dir()
        .create_file("empty.bin")
        .expect("failed to create the file");

    assert_eq!(extent_count(&mut file).expect("failed to count the extents"), 0);
    check_one_extent(&mut file, Path::new("empty.bin")).expect("an empty file was rejected");
}

/// A file whose clusters are interleaved with those of another file is split into several
/// extents, and fails the check with an error that names it.
#[test]
fn interleaved_file_fails_check() {
    let fs: MemoryFs = format_memory_fs();
    let cluster_size: usize = fs.cluster_size() as usize;
    let root = fs.root_dir();
    let mut fragmented = root
        .create_file("fragmented.bin")
        .expect("failed to create the file");
    let mut other = root
        .create_file("other.bin")
        .expect("failed to create the other file");

    write(&mut fragmented, &vec![1; cluster_size]);
    write(&mut other, b"interleaved");
    write(&mut fragmented, &vec![2; cluster_size]);

    assert_eq!(extent_count(&mut fragmented).expect("failed to count the extents"), 2);
    let error: std::io::Error = check_one_extent(&mut fragmented, Path::new("fragmented.bin"))
        .expect_err("a fragmented file passed the check");
    let message: String = error.to_string();
    assert!(message.contains("fragmented.bin is split into 2 extents"), "{message}");
}
