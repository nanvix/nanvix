// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use crate::fat::format_volume;
use ::alloc::{
    vec,
    vec::Vec,
};

/// Helper: builds a checked FAT-local path from a normalized test literal.
///
/// Shared with the read-only tests, which import it from this module.
pub(super) fn test_path(path: &str) -> FatResolvedPath {
    FatResolvedPath::new(alloc::string::String::from(path)).expect("test path should be normalized")
}

/// Helper: creates formatted FAT image in a heap buffer and returns a `Fat`.
///
/// The returned `Vec<u8>` must be kept alive for the lifetime of the `Fat`, which reads and writes
/// it through a pointer: drop the `Fat` before the `Vec`.
fn make_fat(size: usize) -> (Fat, Vec<u8>) {
    let mut buf: Vec<u8> = vec![0u8; size];
    format_volume(&mut buf).expect("format should succeed");

    let fat: Fat = unsafe { Fat::from_memory(buf.as_mut_ptr(), size).expect("valid fat") };
    (fat, buf)
}

/// Wrapper that ensures `Fat` is dropped before its backing buffer.
///
/// `Fat` reads and writes the buffer through a pointer, so the buffer must outlive it. This wrapper
/// enforces the correct drop order.
struct FatHandle {
    /// Fat filesystem — dropped first.
    fat: core::mem::ManuallyDrop<Fat>,
    /// Backing memory — dropped second (after `fat`).
    _buf: Vec<u8>,
}

impl FatHandle {
    fn new() -> Self {
        let (fat, buf) = make_fat(IMG_SIZE);
        Self {
            fat: core::mem::ManuallyDrop::new(fat),
            _buf: buf,
        }
    }
}

impl core::ops::Deref for FatHandle {
    type Target = Fat;
    fn deref(&self) -> &Fat {
        &self.fat
    }
}

impl Drop for FatHandle {
    fn drop(&mut self) {
        // SAFETY: `fat` is dropped exactly once, before `_buf`.
        unsafe {
            core::mem::ManuallyDrop::drop(&mut self.fat);
        }
    }
}

const IMG_SIZE: usize = 128 * 1024;

// -- from_memory tests -------------------------------------------------------

/// Tests that `from_memory` rejects a null pointer.
#[test]
fn from_memory_null_ptr_fails() {
    let result: Result<Fat, Fat32Error> = unsafe { Fat::from_memory(core::ptr::null_mut(), 1024) };
    assert!(result.is_err(), "null pointer should be rejected");
}

/// Tests that `from_memory` rejects zero size.
#[test]
fn from_memory_zero_size_fails() {
    let mut buf: Vec<u8> = vec![0u8; 1024];
    let result: Result<Fat, Fat32Error> = unsafe { Fat::from_memory(buf.as_mut_ptr(), 0) };
    assert!(result.is_err(), "zero size should be rejected");
}

/// Tests that `from_memory` succeeds on a formatted image.
#[test]
fn from_memory_valid_image() {
    let _fat: FatHandle = FatHandle::new();
}

// -- open / create / read / write tests --------------------------------------

/// Tests creating a file, writing, and reading it back.
#[test]
fn write_and_read_file() {
    let fat: FatHandle = FatHandle::new();

    // Create and write.
    {
        let mut file = fat
            .open(&test_path("test.txt"), false, true, true, false)
            .expect("create should succeed");
        file.write(b"hello fat32").expect("write should succeed");
        file.flush().expect("flush should succeed");
    }

    // Read back.
    {
        let mut file = fat
            .open(&test_path("test.txt"), true, false, false, false)
            .expect("open for read should succeed");
        let mut buf: [u8; 64] = [0u8; 64];
        let n: usize = file.read(&mut buf).expect("read should succeed");
        assert_eq!(n, 11, "should read 11 bytes");
        assert_eq!(&buf[..n], b"hello fat32");
    }
}

/// Tests that opening a non-existent file without create fails.
#[test]
fn open_nonexistent_fails() {
    let fat: FatHandle = FatHandle::new();
    let result = fat.open(&test_path("nonexistent.txt"), true, false, false, false);
    assert!(result.is_err(), "opening non-existent file should fail");
}

/// Tests open with truncate.
#[test]
fn open_truncate() {
    let fat: FatHandle = FatHandle::new();

    // Write initial content.
    {
        let mut file = fat
            .open(&test_path("trunc.txt"), false, true, true, false)
            .expect("create should succeed");
        file.write(b"initial content")
            .expect("write should succeed");
        file.flush().expect("flush should succeed");
    }

    // Open with truncate.
    {
        let mut file = fat
            .open(&test_path("trunc.txt"), true, true, false, true)
            .expect("open with truncate should succeed");
        let mut buf: [u8; 64] = [0u8; 64];
        let n: usize = file.read(&mut buf).expect("read should succeed");
        assert_eq!(n, 0, "truncated file should be empty");
    }
}

/// Tests `create_new` succeeds for a new file.
#[test]
fn create_new_succeeds() {
    let fat: FatHandle = FatHandle::new();
    let _file = fat
        .create_new(&test_path("new.txt"), true, true)
        .expect("create_new should succeed");
}

/// Tests `create_new` fails if file already exists.
#[test]
fn create_new_existing_fails() {
    let fat: FatHandle = FatHandle::new();

    {
        let mut f = fat
            .open(&test_path("exists.txt"), false, true, true, false)
            .expect("create should succeed");
        f.write(b"data").expect("write should succeed");
        f.flush().expect("flush should succeed");
    }

    let result: Result<FatFile<'_>, Fat32Error> =
        fat.create_new(&test_path("exists.txt"), true, true);
    assert_eq!(
        result.unwrap_err(),
        Fat32Error::AlreadyExists,
        "create_new on existing file should return AlreadyExists"
    );
}

// -- file size tests ---------------------------------------------------------

/// Tests that the size of a file grows with writes past its end, but not with writes within it.
#[test]
fn file_len_follows_writes() {
    let fat: FatHandle = FatHandle::new();
    let mut file: FatFile<'_> = fat
        .open(&test_path("grow.txt"), true, true, true, false)
        .expect("create should succeed");
    assert_eq!(file.len().expect("len should succeed"), 0, "new file should be empty");

    file.write(b"hello").expect("write should succeed");
    assert_eq!(file.len().expect("len should succeed"), 5, "append should grow the file");
    file.write(b" world").expect("write should succeed");
    assert_eq!(file.len().expect("len should succeed"), 11, "append should grow the file");

    file.seek(crate::SeekFrom::Start(0))
        .expect("seek should succeed");
    file.write(b"J").expect("write should succeed");
    assert_eq!(file.len().expect("len should succeed"), 11, "overwrite should keep the size");

    file.seek(crate::SeekFrom::Start(0))
        .expect("seek should succeed");
    let mut buf: [u8; 64] = [0u8; 64];
    let n: usize = file.read(&mut buf).expect("read should succeed");
    assert_eq!(&buf[..n], b"Jello world", "read should return the written data");
}

/// Tests that the size of a file is right when first queried after a write.
#[test]
fn file_len_queried_after_write() {
    let fat: FatHandle = FatHandle::new();
    {
        let mut file: FatFile<'_> = fat
            .open(&test_path("query.txt"), false, true, true, false)
            .expect("create should succeed");
        file.write(b"hello world").expect("write should succeed");
        file.flush().expect("flush should succeed");
    }

    let mut file: FatFile<'_> = fat
        .open(&test_path("query.txt"), true, true, false, false)
        .expect("open should succeed");
    file.write(b"J").expect("write should succeed");
    assert_eq!(file.len().expect("len should succeed"), 11, "overwrite should keep the size");
}

/// Tests that the size of a file follows truncations.
#[test]
fn file_len_follows_truncation() {
    let fat: FatHandle = FatHandle::new();
    let mut file: FatFile<'_> = fat
        .open(&test_path("shrink.txt"), true, true, true, false)
        .expect("create should succeed");
    file.write(b"hello world").expect("write should succeed");
    assert_eq!(file.len().expect("len should succeed"), 11, "write should grow the file");

    file.seek(crate::SeekFrom::Start(5))
        .expect("seek should succeed");
    file.truncate().expect("truncate should succeed");
    assert_eq!(file.len().expect("len should succeed"), 5, "truncate should shrink the file");

    file.seek(crate::SeekFrom::Start(0))
        .expect("seek should succeed");
    file.truncate().expect("truncate should succeed");
    assert_eq!(file.len().expect("len should succeed"), 0, "truncate should empty the file");

    file.write(b"abc").expect("write should succeed");
    assert_eq!(file.len().expect("len should succeed"), 3, "write should grow the emptied file");
}

/// Tests that querying the size of a file between reads keeps the file position.
#[test]
fn file_len_keeps_position() {
    // Spans several clusters, and does not end at a cluster boundary.
    const FILE_SIZE: usize = 4 * 1024 + 7;
    const CHUNK_SIZE: usize = 300;

    let fat: FatHandle = FatHandle::new();
    let data: Vec<u8> = (0..FILE_SIZE).map(|i| (i % 251) as u8).collect();
    {
        let mut file: FatFile<'_> = fat
            .open(&test_path("big.bin"), false, true, true, false)
            .expect("create should succeed");
        let mut written: usize = 0;
        while written < data.len() {
            let n: usize = file.write(&data[written..]).expect("write should succeed");
            assert!(n > 0, "write should make progress");
            written += n;
        }
        file.flush().expect("flush should succeed");
    }

    let mut file: FatFile<'_> = fat
        .open(&test_path("big.bin"), true, false, false, false)
        .expect("open for read should succeed");
    let mut read: Vec<u8> = Vec::new();
    let mut buf: [u8; CHUNK_SIZE] = [0u8; CHUNK_SIZE];
    loop {
        let n: usize = file.read(&mut buf).expect("read should succeed");
        // The first query happens past the start of the file, and seeks to find the size.
        assert_eq!(
            file.len().expect("len should succeed"),
            FILE_SIZE as u64,
            "size should match the written data"
        );
        if n == 0 {
            break;
        }
        read.extend_from_slice(&buf[..n]);
    }
    assert_eq!(read, data, "reads should return the file contents in order");
}

// -- write visibility tests --------------------------------------------------

/// Helper: writes all of `data` to a file, looping on short writes.
fn write_all(file: &mut FatFile<'_>, data: &[u8]) {
    let mut written: usize = 0;
    while written < data.len() {
        let n: usize = file.write(&data[written..]).expect("write should succeed");
        assert!(n > 0, "write should make progress");
        written += n;
    }
}

/// Helper: reads a file from its current position to its end.
fn read_to_end(file: &mut FatFile<'_>) -> Vec<u8> {
    let mut data: Vec<u8> = Vec::new();
    let mut buf: [u8; 512] = [0u8; 512];
    loop {
        let n: usize = file.read(&mut buf).expect("read should succeed");
        if n == 0 {
            return data;
        }
        data.extend_from_slice(&buf[..n]);
    }
}

/// Tests that data written through a file is visible to a handle opened afterwards, while the
/// writer is still open.
#[test]
fn writes_visible_to_new_handles() {
    // Spans several clusters, and does not end at a cluster boundary.
    const FILE_SIZE: usize = 4 * 1024 + 7;

    let fat: FatHandle = FatHandle::new();
    let data: Vec<u8> = (0..FILE_SIZE).map(|i| (i % 251) as u8).collect();
    let mut writer: FatFile<'_> = fat
        .create_new(&test_path("shared.bin"), false, true)
        .expect("create should succeed");
    write_all(&mut writer, &data);

    let mut reader: FatFile<'_> = fat
        .open(&test_path("shared.bin"), true, false, false, false)
        .expect("open for read should succeed");
    assert_eq!(
        reader.len().expect("len should succeed"),
        FILE_SIZE as u64,
        "reader should see the size of the written data"
    );
    assert_eq!(read_to_end(&mut reader), data, "reader should see the written data");
}

/// Tests that the size of a file that is open for writing is visible to `stat()`.
#[test]
fn writes_visible_to_stat() {
    let fat: FatHandle = FatHandle::new();
    let mut writer: FatFile<'_> = fat
        .create_new(&test_path("growing.txt"), false, true)
        .expect("create should succeed");

    writer.write(b"12345").expect("write should succeed");
    let info: FatStat = fat
        .stat(&test_path("growing.txt"))
        .expect("stat should succeed");
    assert_eq!(info.size, 5, "stat should see the first write");

    writer.write(b"678").expect("write should succeed");
    let info: FatStat = fat
        .stat(&test_path("growing.txt"))
        .expect("stat should succeed");
    assert_eq!(info.size, 8, "stat should see the append");
}

/// Tests that a file that is open for writing can be read in place.
#[test]
fn writes_visible_to_raw_region() {
    let fat: FatHandle = FatHandle::new();
    let data: &[u8] = b"raw region data";
    let mut writer: FatFile<'_> = fat
        .create_new(&test_path("raw.txt"), false, true)
        .expect("create should succeed");
    writer.write(data).expect("write should succeed");

    let (ptr, size): (*const u8, usize) = fat
        .file_raw_region(&test_path("raw.txt"))
        .expect("a file within one cluster should be contiguous");
    assert_eq!(size, data.len(), "raw region size should match the written data");
    let slice: &[u8] = unsafe { core::slice::from_raw_parts(ptr, size) };
    assert_eq!(slice, data, "raw region data should match the written data");
}

/// Tests that truncating a file when opening it is visible to a handle opened afterwards, before
/// anything is written to the truncated file.
#[test]
fn open_truncation_visible_to_new_handles() {
    let fat: FatHandle = FatHandle::new();
    for create in [false, true] {
        {
            let mut file: FatFile<'_> = fat
                .open(&test_path("reset.txt"), false, true, true, false)
                .expect("create should succeed");
            file.write(b"initial content")
                .expect("write should succeed");
        }

        let _truncated: FatFile<'_> = fat
            .open(&test_path("reset.txt"), false, true, create, true)
            .expect("open with truncate should succeed");
        let info: FatStat = fat
            .stat(&test_path("reset.txt"))
            .expect("stat should succeed");
        assert_eq!(info.size, 0, "stat should see the truncation (create: {create})");
        let mut reader: FatFile<'_> = fat
            .open(&test_path("reset.txt"), true, false, false, false)
            .expect("open for read should succeed");
        assert_eq!(
            read_to_end(&mut reader),
            b"",
            "reader should see an empty file (create: {create})"
        );
    }
}

/// Tests that truncating a file through a handle is visible to handles opened afterwards.
#[test]
fn truncation_visible_to_new_handles() {
    let fat: FatHandle = FatHandle::new();
    {
        let mut file: FatFile<'_> = fat
            .create_new(&test_path("shrink.txt"), false, true)
            .expect("create should succeed");
        file.write(b"hello world").expect("write should succeed");
    }

    let mut writer: FatFile<'_> = fat
        .open(&test_path("shrink.txt"), false, true, false, false)
        .expect("open for write should succeed");
    let expectations: [(u64, &[u8]); 2] = [(5, b"hello"), (0, b"")];
    for (position, expected) in expectations {
        writer
            .seek(crate::SeekFrom::Start(position))
            .expect("seek should succeed");
        writer.truncate().expect("truncate should succeed");
        let mut reader: FatFile<'_> = fat
            .open(&test_path("shrink.txt"), true, false, false, false)
            .expect("open for read should succeed");
        assert_eq!(read_to_end(&mut reader), expected, "reader should see the truncation");
    }

    // Writing to the emptied file allocates its first cluster again.
    writer.write(b"abc").expect("write should succeed");
    let mut reader: FatFile<'_> = fat
        .open(&test_path("shrink.txt"), true, false, false, false)
        .expect("open for read should succeed");
    assert_eq!(read_to_end(&mut reader), b"abc", "reader should see the write");
}

/// Tests that closing a file that was removed or renamed after it was written to, while it was
/// open, leaves the directory intact.
#[test]
fn close_after_unlink_or_rename_keeps_directory() {
    let fat: FatHandle = FatHandle::new();
    {
        let mut file: FatFile<'_> = fat
            .create_new(&test_path("removed.txt"), false, true)
            .expect("create should succeed");
        file.write(b"data").expect("write should succeed");
        fat.unlink(&test_path("removed.txt"))
            .expect("unlink should succeed");
    }
    {
        let mut file: FatFile<'_> = fat
            .create_new(&test_path("source.txt"), false, true)
            .expect("create should succeed");
        file.write(b"data").expect("write should succeed");
        fat.rename(&test_path("source.txt"), &test_path("target.txt"))
            .expect("rename should succeed");
    }

    let entries: Vec<FatDirEntry> = fat
        .read_dir(&test_path(""))
        .expect("read_dir should succeed");
    let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["target.txt"], "closing the files should not bring back their old entries");
    let mut reader: FatFile<'_> = fat
        .open(&test_path("target.txt"), true, false, false, false)
        .expect("open for read should succeed");
    assert_eq!(read_to_end(&mut reader), b"data", "renamed file should keep its data");
}

// -- stat tests --------------------------------------------------------------

/// Tests stat on root directory.
#[test]
fn stat_root() {
    let fat: FatHandle = FatHandle::new();
    let info: FatStat = fat.stat(&test_path("")).expect("stat root should succeed");
    assert!(info.is_dir, "root should be a directory");
}

/// Tests stat on a file.
#[test]
fn stat_file() {
    let fat: FatHandle = FatHandle::new();

    {
        let mut f = fat
            .open(&test_path("sized.txt"), false, true, true, false)
            .expect("create should succeed");
        f.write(b"12345").expect("write should succeed");
        f.flush().expect("flush should succeed");
    }

    let info: FatStat = fat
        .stat(&test_path("sized.txt"))
        .expect("stat should succeed");
    assert!(!info.is_dir, "should not be a directory");
    assert_eq!(info.size, 5, "file size should be 5");
}

/// Tests that stat reports the number of directory entries that an entry spans: none for the root,
/// and one for the short name and one per 13 characters of the long name of a file or directory.
#[test]
fn stat_reports_entry_spans() {
    let fat: FatHandle = FatHandle::new();
    fat.mkdir(&test_path("Long Directory Name"))
        .expect("mkdir should succeed");
    for name in [
        "a.txt",
        "Long Directory Name/abcdefghijklmnopqrstuvwxyz0123.txt",
    ] {
        fat.open(&test_path(name), false, true, true, false)
            .expect("create should succeed");
    }
    let entries = |path: &str| {
        fat.stat(&test_path(path))
            .expect("stat should succeed")
            .entries
    };
    assert_eq!(entries(""), 0, "root");
    assert_eq!(entries("a.txt"), 2, "one long entry");
    assert_eq!(entries("LONGDI~1"), 3, "directory with two long entries, by its short name");
    let name: &str = "LONGDI~1/abcdefghijklmnopqrstuvwxyz0123.txt";
    assert_eq!(entries(name), 4, "file with three long entries, through a short name");
}

/// Tests stat on a non-existent path.
#[test]
fn stat_nonexistent() {
    let fat: FatHandle = FatHandle::new();
    let result: Result<FatStat, Fat32Error> = fat.stat(&test_path("nope.txt"));
    assert_eq!(result.unwrap_err(), Fat32Error::NotFound);
}

/// Tests that a path through a file names no directory.
#[test]
fn paths_through_files_fail() {
    let fat: FatHandle = FatHandle::new();
    fat.create_new(&test_path("file.txt"), false, true)
        .expect("create should succeed");
    let stat: Result<FatStat, Fat32Error> = fat.stat(&test_path("file.txt/child"));
    assert_eq!(stat.unwrap_err(), Fat32Error::NotADirectory);
    let listing: Result<Vec<FatDirEntry>, Fat32Error> = fat.read_dir(&test_path("file.txt"));
    assert_eq!(listing.unwrap_err(), Fat32Error::NotADirectory);
}
/// Tests lookup through a long file name's short alias.
#[test]
fn stat_short_name_alias() {
    let fat: FatHandle = FatHandle::new();
    fat.create_new(&test_path("Long File Name.txt"), true, true)
        .expect("create should succeed");

    let when: i64 = 1_718_454_600;
    fat.set_times(&test_path("LONGFI~1.TXT"), Some(when), Some(when))
        .expect("short alias should resolve");
    fat.stat(&test_path("LONGFI~1.TXT"))
        .expect("short alias should resolve");
}

/// Tests that the canonical spelling of a path spells the entries that it names by their short
/// names, including a directory and a short name without a numeric tail, with their long names, and
/// keeps the components that name no entry.
#[test]
fn canonical_path_spells_short_names_long() {
    let fat: FatHandle = FatHandle::new();
    fat.mkdir(&test_path("Long Directory"))
        .expect("mkdir should succeed");
    fat.create_new(&test_path("Long Directory/Long File Name.txt"), true, true)
        .expect("create should succeed");
    fat.create_new(&test_path("foo."), true, true)
        .expect("create should succeed");
    let canonical = |path: &str| fat.canonical_path(&test_path(path));

    assert_eq!(canonical("LONGDI~1/LONGFI~1.TXT"), "Long Directory/Long File Name.txt");
    assert_eq!(canonical("long directory/LONGFI~1.TXT"), "Long Directory/Long File Name.txt");
    assert_eq!(canonical("FOO"), "foo.", "a short name may have no numeric tail");
    assert_eq!(canonical("LONGDI~1/missing/file"), "Long Directory/missing/file");
    assert_eq!(canonical("LONGDI~1/LONGFI~1.TXT/a"), "Long Directory/Long File Name.txt/a");
}
/// Tests that the canonical spelling of a path finds an entry by its short name as fatfs decodes
/// it, with the bytes that are not ASCII as the replacement character, as an entry of an imported
/// image may have.
#[test]
fn canonical_path_decodes_short_names_as_fatfs_does() {
    let mut fat: FatHandle = FatHandle::new();
    fat.create_new(&test_path("Résumé Long Name.txt"), true, true)
        .expect("create should succeed");
    // Give the entry the short name that a code page that has `é` gives it.
    set_short_name_byte(&mut fat._buf, b"R_SUM_~1TXT", 1, 0x82);
    let alias: FatResolvedPath = test_path("R\u{FFFD}SUM_~1.TXT");
    fat.stat(&alias)
        .expect("fatfs should find the entry by its decoded short name");
    assert_eq!(fat.canonical_path(&alias), "Résumé Long Name.txt");
}

/// Sets byte `index` of the short name `short` of an entry of `image` to `byte`, and updates the
/// checksums of the long-name entries before it, which bind the long name to the short one.
fn set_short_name_byte(image: &mut [u8], short: &[u8; 11], index: usize, byte: u8) {
    let position: usize = image
        .windows(short.len())
        .position(|window| window == short)
        .expect("the short name should be in the image");
    image[position + index] = byte;
    let checksum: u8 = image[position..position + short.len()]
        .iter()
        .fold(0, |sum: u8, &byte| sum.rotate_right(1).wrapping_add(byte));
    let mut entry: usize = position;
    // A long-name entry has the attributes 0x0F, at offset 11, and the checksum at offset 13.
    while entry >= 32 && image[entry - 32 + 11] == 0x0F {
        entry -= 32;
        image[entry + 13] = checksum;
    }
}
/// Tests that set_times is reflected by a later stat.
#[test]
fn set_times_roundtrip() {
    let fat: FatHandle = FatHandle::new();
    fat.create_new(&test_path("t.txt"), true, true)
        .expect("create should succeed");

    // 2024-06-15T12:30:00Z.
    let when: i64 = 1_718_454_600;
    fat.set_times(&test_path("t.txt"), Some(when), Some(when))
        .expect("set_times should succeed");

    let info: FatStat = fat.stat(&test_path("t.txt")).expect("stat should succeed");
    // FAT stores modification at 2s resolution.
    assert!((info.mtime - when).abs() <= 2, "mtime should round-trip");
    // FAT stores access as a date only: truncated to midnight.
    assert_eq!(info.atime, when - when % 86_400, "atime is date-only");
}

/// Tests that set_times rejects timestamps outside the FAT range.
#[test]
fn set_times_rejects_unsupported_timestamp() {
    let fat: FatHandle = FatHandle::new();
    fat.create_new(&test_path("range.txt"), true, true)
        .expect("create should succeed");

    assert_eq!(
        fat.set_times(&test_path("range.txt"), Some(0), None),
        Err(Fat32Error::InvalidArgument)
    );
    assert_eq!(
        fat.set_times(&test_path("range.txt"), None, Some(4_354_819_200)),
        Err(Fat32Error::InvalidArgument)
    );
}

/// Tests that set_times omits the field passed as `None`.
#[test]
fn set_times_omit_leaves_mtime() {
    let fat: FatHandle = FatHandle::new();
    fat.create_new(&test_path("omit.txt"), true, true)
        .expect("create should succeed");

    let base: i64 = 1_718_454_600;
    fat.set_times(&test_path("omit.txt"), Some(base), Some(base))
        .expect("set_times should succeed");
    // Change only atime; mtime must stay put.
    fat.set_times(&test_path("omit.txt"), Some(base + 86_400), None)
        .expect("set_times should succeed");

    let info: FatStat = fat
        .stat(&test_path("omit.txt"))
        .expect("stat should succeed");
    assert!((info.mtime - base).abs() <= 2, "mtime unchanged");
}

// -- mkdir / rmdir tests -----------------------------------------------------

/// Tests creating and stat-ing a directory.
#[test]
fn mkdir_and_stat() {
    let fat: FatHandle = FatHandle::new();
    fat.mkdir(&test_path("subdir"))
        .expect("mkdir should succeed");
    let info: FatStat = fat
        .stat(&test_path("subdir"))
        .expect("stat subdir should succeed");
    assert!(info.is_dir, "should be a directory");
}

/// Tests that creating a duplicate directory fails.
#[test]
fn mkdir_duplicate_fails() {
    let fat: FatHandle = FatHandle::new();
    fat.mkdir(&test_path("dup"))
        .expect("first mkdir should succeed");
    let result: Result<(), Fat32Error> = fat.mkdir(&test_path("dup"));
    assert_eq!(result.unwrap_err(), Fat32Error::AlreadyExists);
}

/// Tests that mkdir with an empty path returns NotFound (defense-in-depth).
#[test]
fn mkdir_empty_path_fails() {
    let fat: FatHandle = FatHandle::new();
    let result: Result<(), Fat32Error> = fat.mkdir(&test_path(""));
    assert_eq!(result.unwrap_err(), Fat32Error::NotFound);
}

/// Tests removing an empty directory.
#[test]
fn rmdir_empty() {
    let fat: FatHandle = FatHandle::new();
    fat.mkdir(&test_path("torm")).expect("mkdir should succeed");
    fat.rmdir(&test_path("torm")).expect("rmdir should succeed");
    let result: Result<FatStat, Fat32Error> = fat.stat(&test_path("torm"));
    assert_eq!(result.unwrap_err(), Fat32Error::NotFound);
}

/// Tests that rmdir on a file fails.
#[test]
fn rmdir_on_file_fails() {
    let fat: FatHandle = FatHandle::new();
    {
        let mut f = fat
            .open(&test_path("file-a.txt"), false, true, true, false)
            .expect("create should succeed");
        f.write(b"x").expect("write should succeed");
        f.flush().expect("flush should succeed");
    }
    let result: Result<(), Fat32Error> = fat.rmdir(&test_path("file-a.txt"));
    assert_eq!(result.unwrap_err(), Fat32Error::NotADirectory);
}

/// Tests that rmdir with an empty path returns NotFound (defense-in-depth).
#[test]
fn rmdir_empty_path_fails() {
    let fat: FatHandle = FatHandle::new();
    let result: Result<(), Fat32Error> = fat.rmdir(&test_path(""));
    assert_eq!(result.unwrap_err(), Fat32Error::NotFound);
}

// -- unlink tests ------------------------------------------------------------

/// Tests deleting a file.
#[test]
fn unlink_file() {
    let fat: FatHandle = FatHandle::new();
    {
        let mut f = fat
            .open(&test_path("del.txt"), false, true, true, false)
            .expect("create should succeed");
        f.write(b"bye").expect("write should succeed");
        f.flush().expect("flush should succeed");
    }
    fat.unlink(&test_path("del.txt"))
        .expect("unlink should succeed");
    assert_eq!(fat.stat(&test_path("del.txt")).unwrap_err(), Fat32Error::NotFound);
}

/// Tests that unlink on a directory fails.
#[test]
fn unlink_on_dir_fails() {
    let fat: FatHandle = FatHandle::new();
    fat.mkdir(&test_path("adir")).expect("mkdir should succeed");
    let result: Result<(), Fat32Error> = fat.unlink(&test_path("adir"));
    assert_eq!(result.unwrap_err(), Fat32Error::NotAFile);
}

/// Tests that unlink with an empty path returns NotFound (defense-in-depth).
#[test]
fn unlink_empty_path_fails() {
    let fat: FatHandle = FatHandle::new();
    let result: Result<(), Fat32Error> = fat.unlink(&test_path(""));
    assert_eq!(result.unwrap_err(), Fat32Error::NotFound);
}

// -- read_dir tests ----------------------------------------------------------

/// Tests listing an empty root directory.
#[test]
fn read_dir_empty_root() {
    let fat: FatHandle = FatHandle::new();
    let entries: Vec<FatDirEntry> = fat
        .read_dir(&test_path(""))
        .expect("read_dir root should succeed");
    assert!(entries.is_empty(), "fresh root should be empty");
}

/// Tests listing root with files and directories.
#[test]
fn read_dir_with_entries() {
    let fat: FatHandle = FatHandle::new();
    {
        let mut f = fat
            .open(&test_path("f1.txt"), false, true, true, false)
            .expect("create should succeed");
        f.write(b"a").expect("write should succeed");
        f.flush().expect("flush should succeed");
    }
    fat.mkdir(&test_path("d1")).expect("mkdir should succeed");

    let entries: Vec<FatDirEntry> = fat
        .read_dir(&test_path(""))
        .expect("read_dir should succeed");
    assert_eq!(entries.len(), 2, "should have 2 entries");

    let names: alloc::vec::Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
    assert!(names.contains(&"f1.txt"), "should contain f1.txt");
    assert!(names.contains(&"d1"), "should contain d1");
}

// -- rename tests ------------------------------------------------------------

/// Tests renaming a file.
#[test]
fn rename_file() {
    let fat: FatHandle = FatHandle::new();
    {
        let mut f = fat
            .open(&test_path("old.txt"), false, true, true, false)
            .expect("create should succeed");
        f.write(b"content").expect("write should succeed");
        f.flush().expect("flush should succeed");
    }

    fat.rename(&test_path("old.txt"), &test_path("new.txt"))
        .expect("rename should succeed");
    assert_eq!(fat.stat(&test_path("old.txt")).unwrap_err(), Fat32Error::NotFound);
    let info: FatStat = fat
        .stat(&test_path("new.txt"))
        .expect("stat new.txt should succeed");
    assert!(!info.is_dir);
    assert_eq!(info.size, 7);
}

/// Tests that rename with an empty old path returns NotFound.
#[test]
fn rename_empty_old_path_fails() {
    let fat: FatHandle = FatHandle::new();
    let result: Result<(), Fat32Error> = fat.rename(&test_path(""), &test_path("new.txt"));
    assert_eq!(result.unwrap_err(), Fat32Error::NotFound);
}

/// Tests that rename with an empty new path returns NotFound.
#[test]
fn rename_empty_new_path_fails() {
    let fat: FatHandle = FatHandle::new();
    fat.mkdir(&test_path("src")).expect("mkdir should succeed");
    let result: Result<(), Fat32Error> = fat.rename(&test_path("src"), &test_path(""));
    assert_eq!(result.unwrap_err(), Fat32Error::NotFound);
}

// -- non-ASCII name tests ----------------------------------------------------

/// Names that start with a character that is not ASCII, which UTF-8 encodes in two and three
/// bytes.
const NON_ASCII_NAMES: [&str; 2] = ["été.txt", "日本語.txt"];

/// Helper: returns the sorted names of the entries of the directory at `path`.
fn sorted_names(fat: &Fat, path: &str) -> Vec<alloc::string::String> {
    let entries: Vec<FatDirEntry> = fat
        .read_dir(&test_path(path))
        .expect("read_dir should succeed");
    let mut names: Vec<alloc::string::String> = entries.into_iter().map(|e| e.name).collect();
    names.sort_unstable();
    names
}

/// Tests that files whose names start with a character that is not ASCII can be created, listed,
/// read, and removed.
#[test]
fn non_ascii_names_create_list_unlink() {
    let fat: FatHandle = FatHandle::new();
    for name in NON_ASCII_NAMES {
        let mut file: FatFile<'_> = fat
            .create_new(&test_path(name), false, true)
            .expect("create should succeed");
        write_all(&mut file, name.as_bytes());
    }

    let mut expected: [&str; 2] = NON_ASCII_NAMES;
    expected.sort_unstable();
    assert_eq!(sorted_names(&fat, ""), expected, "the files should be listed by their names");

    for name in NON_ASCII_NAMES {
        {
            let mut reader: FatFile<'_> = fat
                .open(&test_path(name), true, false, false, false)
                .expect("open for read should succeed");
            assert_eq!(read_to_end(&mut reader), name.as_bytes(), "{name} should keep its data");
        }
        fat.unlink(&test_path(name)).expect("unlink should succeed");
    }
    assert!(sorted_names(&fat, "").is_empty(), "the files should be removed");
}

/// Tests that files and directories can be created and renamed with names that start with a
/// character that is not ASCII, within a directory and across directories.
#[test]
fn non_ascii_names_mkdir_rename_rmdir() {
    let fat: FatHandle = FatHandle::new();
    {
        let mut file: FatFile<'_> = fat
            .create_new(&test_path("plain.txt"), false, true)
            .expect("create should succeed");
        write_all(&mut file, b"data");
    }

    fat.rename(&test_path("plain.txt"), &test_path("été.txt"))
        .expect("rename within a directory should succeed");
    fat.mkdir(&test_path("ñandú"))
        .expect("mkdir should succeed");
    fat.rename(&test_path("été.txt"), &test_path("ñandú/日本語.txt"))
        .expect("rename across directories should succeed");
    fat.rename(&test_path("ñandú"), &test_path("ödir"))
        .expect("rename of a directory should succeed");
    assert_eq!(sorted_names(&fat, ""), ["ödir"], "the directory should be renamed");
    assert_eq!(sorted_names(&fat, "ödir"), ["日本語.txt"], "the file should be moved");
    {
        let mut reader: FatFile<'_> = fat
            .open(&test_path("ödir/日本語.txt"), true, false, false, false)
            .expect("open for read should succeed");
        assert_eq!(read_to_end(&mut reader), b"data", "the renamed file should keep its data");
    }

    fat.unlink(&test_path("ödir/日本語.txt"))
        .expect("unlink should succeed");
    fat.rmdir(&test_path("ödir")).expect("rmdir should succeed");
    assert!(sorted_names(&fat, "").is_empty(), "the directory should be removed");
}

/// Tests that creating a file whose name starts with a character outside the Basic Multilingual
/// Plane, which fatfs does not support in long names, fails.
#[test]
fn non_ascii_name_outside_bmp_fails() {
    let fat: FatHandle = FatHandle::new();
    let result: Option<Fat32Error> = fat.create_new(&test_path("😀.txt"), false, true).err();
    assert_eq!(result, Some(Fat32Error::InvalidPath), "create should fail");
    assert!(sorted_names(&fat, "").is_empty(), "no file should be created");
}

/// Helper: creates `z.txt`, with `wrong`, and then `\u{FFFD}.txt`, with `right file`, in the
/// formatted image, and puts an unpaired surrogate in place of the `z` of the long name of the
/// former, which then shows as `\u{FFFD}.txt` too. Shared with the read-only tests.
pub(super) fn seed_surrogate_collision(image: &mut [u8]) {
    {
        let fat: Fat = unsafe { Fat::from_memory(image.as_mut_ptr(), image.len()) }.expect("fat");
        for (name, data) in [
            ("z.txt", b"wrong" as &[u8]),
            ("\u{FFFD}.txt", b"right file"),
        ] {
            let mut file: FatFile<'_> = fat
                .create_new(&test_path(name), false, true)
                .expect("create should succeed");
            write_all(&mut file, data);
        }
    }
    let short: usize = image
        .windows(11)
        .position(|name: &[u8]| name == b"Z       TXT")
        .expect("short entry");
    // The first UTF-16 unit of the long entry right before the short entry.
    image[short - 31..short - 29].copy_from_slice(&0xD800u16.to_le_bytes());
}

/// Tests that a long name that holds an unpaired surrogate, which shows as U+FFFD, names nothing:
/// the file whose long name is `\u{FFFD}.txt` is the one that `stat()`, `file_raw_region()` and
/// `open()` find by that name, although the other one comes first, which only its short name names.
#[test]
fn unpaired_surrogates_name_nothing() {
    let (fat, mut image): (Fat, Vec<u8>) = make_fat(IMG_SIZE);
    drop(fat);
    seed_surrogate_collision(&mut image);
    let fat: Fat = unsafe { Fat::from_memory(image.as_mut_ptr(), IMG_SIZE) }.expect("fat");
    let path: FatResolvedPath = test_path("\u{FFFD}.txt");
    assert_eq!(fat.stat(&path).expect("stat").size, 10, "stat");
    let (data, len): (*const u8, usize) = fat.file_raw_region(&path).expect("region");
    // SAFETY: The region lies in the image, which outlives this borrow.
    assert_eq!(unsafe { core::slice::from_raw_parts(data, len) }, b"right file", "region");
    {
        let mut reader: FatFile<'_> = fat
            .open(&path, true, false, false, false)
            .expect("open for read should succeed");
        assert_eq!(read_to_end(&mut reader), b"right file", "open");
    }
    assert_eq!(fat.stat(&test_path("Z.TXT")).expect("stat").size, 5, "short name");
    assert_eq!(fat.canonical_path(&test_path("z.txt")), "Z.TXT", "canonical spelling");
    drop(fat);
}

// -- rejected name tests -----------------------------------------------------

/// Helper: returns names that fatfs rejects, with a reserved character, with a character outside
/// the Basic Multilingual Plane, or with more than 255 bytes.
fn rejected_names() -> [alloc::string::String; 4] {
    [
        alloc::string::String::from("b:c"),
        alloc::string::String::from("a*b"),
        alloc::string::String::from("😀.txt"),
        "x".repeat(256),
    ]
}

/// Tests that renaming a file to a name that fatfs rejects fails, within a directory and across
/// directories, and leaves the file in place with its data.
#[test]
fn rename_to_rejected_name_keeps_source() {
    let fat: FatHandle = FatHandle::new();
    fat.mkdir(&test_path("dir")).expect("mkdir should succeed");
    for path in ["source.txt", "dir/source.txt"] {
        let mut file: FatFile<'_> = fat
            .create_new(&test_path(path), false, true)
            .expect("create should succeed");
        write_all(&mut file, b"data");
    }
    let free: u32 = fat.stats().expect("stats should succeed").free_clusters;

    for name in rejected_names() {
        let renames: [(&str, alloc::string::String); 3] = [
            ("source.txt", name.clone()),
            ("source.txt", alloc::format!("dir/{name}")),
            ("dir/source.txt", name.clone()),
        ];
        for (source, target) in renames {
            assert_eq!(
                fat.rename(&test_path(source), &test_path(&target)),
                Err(Fat32Error::InvalidPath),
                "rename of {source} to {target} should fail"
            );
        }
    }

    for path in ["source.txt", "dir/source.txt"] {
        let mut reader: FatFile<'_> = fat
            .open(&test_path(path), true, false, false, false)
            .expect("the source should remain");
        assert_eq!(read_to_end(&mut reader), b"data", "{path} should keep its data");
    }
    assert_eq!(sorted_names(&fat, ""), ["dir", "source.txt"], "no entry should change");
    assert_eq!(sorted_names(&fat, "dir"), ["source.txt"], "no entry should change");
    let stats: FatStats = fat.stats().expect("stats should succeed");
    assert_eq!(stats.free_clusters, free, "no cluster should leak");
}

/// Tests that creating a directory with a name that fatfs rejects fails without leaking a cluster.
#[test]
fn mkdir_with_rejected_name_keeps_clusters() {
    let fat: FatHandle = FatHandle::new();
    fat.mkdir(&test_path("dir")).expect("mkdir should succeed");
    let free: u32 = fat.stats().expect("stats should succeed").free_clusters;

    for name in rejected_names() {
        for path in [name.clone(), alloc::format!("dir/{name}")] {
            assert_eq!(
                fat.mkdir(&test_path(&path)),
                Err(Fat32Error::InvalidPath),
                "mkdir of {path} should fail"
            );
        }
    }

    assert_eq!(sorted_names(&fat, ""), ["dir"], "no directory should be created");
    assert!(sorted_names(&fat, "dir").is_empty(), "no directory should be created");
    let stats: FatStats = fat.stats().expect("stats should succeed");
    assert_eq!(stats.free_clusters, free, "no cluster should leak");
}

/// Tests that a rename to, or the creation of a directory with, a name that fatfs rejects reports
/// a missing source or parent directory first, as fatfs does.
#[test]
fn rejected_name_reports_lookup_errors_first() {
    let fat: FatHandle = FatHandle::new();
    fat.create_new(&test_path("file.txt"), false, true)
        .expect("create should succeed");

    let missing_source: Result<(), Fat32Error> =
        fat.rename(&test_path("missing.txt"), &test_path("b:c"));
    assert_eq!(missing_source, Err(Fat32Error::NotFound), "rename should miss the source");
    let missing_parent: Result<(), Fat32Error> =
        fat.rename(&test_path("file.txt"), &test_path("missing/b:c"));
    assert_eq!(missing_parent, Err(Fat32Error::NotFound), "rename should miss the parent");
    let missing_parent: Result<(), Fat32Error> = fat.mkdir(&test_path("missing/b:c"));
    assert_eq!(missing_parent, Err(Fat32Error::NotFound), "mkdir should miss the parent");
    let file_parent: Result<(), Fat32Error> = fat.mkdir(&test_path("file.txt/b:c"));
    assert_eq!(file_parent, Err(Fat32Error::NotADirectory), "mkdir should find a file parent");
}

// -- file_raw_region tests ---------------------------------------------------

/// Tests that file_raw_region returns None for non-existent files.
#[test]
fn raw_region_nonexistent() {
    let fat: FatHandle = FatHandle::new();
    assert!(fat.file_raw_region(&test_path("nope.txt")).is_none());
}

/// Tests that file_raw_region returns a valid region for a contiguous file.
#[test]
fn raw_region_contiguous_file() {
    let fat: FatHandle = FatHandle::new();
    let data: &[u8] = b"raw region data";
    {
        let mut f = fat
            .open(&test_path("raw.txt"), false, true, true, false)
            .expect("create should succeed");
        f.write(data).expect("write should succeed");
        f.flush().expect("flush should succeed");
    }

    if let Some((ptr, size)) = fat.file_raw_region(&test_path("raw.txt")) {
        assert_eq!(size, data.len(), "raw region size should match");
        let slice: &[u8] = unsafe { core::slice::from_raw_parts(ptr, size) };
        assert_eq!(slice, data, "raw region data should match");
    }
    // Note: if clusters are not contiguous, None is acceptable.
}

// -- modification epoch tests ------------------------------------------------

/// A timestamp within the FAT range, used to set the times of files (2024-06-15T12:30:00Z).
const EPOCH_TEST_TIME: i64 = 1_718_454_600;

/// Helper: runs `modify`, and asserts that it advances the epoch of a filesystem.
///
/// Returns whatever `modify` returns, so that it can hand out file handles.
fn assert_advances_epoch<T>(fat: &Fat, what: &str, modify: impl FnOnce() -> T) -> T {
    let before: u64 = fat.epoch();
    let result: T = modify();
    assert_ne!(fat.epoch(), before, "{what} should advance the epoch");
    result
}

/// Tests that creating a file advances the epoch.
#[test]
fn epoch_advances_on_create() {
    let fat: FatHandle = FatHandle::new();
    let _opened: FatFile<'_> = assert_advances_epoch(&fat, "open() that creates a file", || {
        fat.open(&test_path("opened.txt"), false, true, true, false)
            .expect("create should succeed")
    });
    let _created: FatFile<'_> = assert_advances_epoch(&fat, "create_new()", || {
        fat.create_new(&test_path("created.txt"), false, true)
            .expect("create should succeed")
    });
}

/// Tests that truncating a file when opening it advances the epoch.
#[test]
fn epoch_advances_on_truncating_open() {
    let fat: FatHandle = FatHandle::new();
    for create in [false, true] {
        {
            let mut file: FatFile<'_> = fat
                .open(&test_path("reset.txt"), false, true, true, false)
                .expect("create should succeed");
            write_all(&mut file, b"initial content");
        }

        let _truncated: FatFile<'_> = assert_advances_epoch(
            &fat,
            &alloc::format!("open() that truncates a file (create: {create})"),
            || {
                fat.open(&test_path("reset.txt"), false, true, create, true)
                    .expect("open with truncate should succeed")
            },
        );
    }
}

/// Tests that creating and removing a directory advances the epoch.
#[test]
fn epoch_advances_on_directory_changes() {
    let fat: FatHandle = FatHandle::new();
    assert_advances_epoch(&fat, "mkdir()", || {
        fat.mkdir(&test_path("dir")).expect("mkdir should succeed");
    });
    assert_advances_epoch(&fat, "rmdir()", || {
        fat.rmdir(&test_path("dir")).expect("rmdir should succeed");
    });
}

/// Tests that renaming and removing a file advances the epoch.
#[test]
fn epoch_advances_on_rename_and_unlink() {
    let fat: FatHandle = FatHandle::new();
    fat.create_new(&test_path("old.txt"), false, true)
        .expect("create should succeed");
    assert_advances_epoch(&fat, "rename()", || {
        fat.rename(&test_path("old.txt"), &test_path("new.txt"))
            .expect("rename should succeed");
    });
    assert_advances_epoch(&fat, "unlink()", || {
        fat.unlink(&test_path("new.txt"))
            .expect("unlink should succeed");
    });
}

/// Tests that setting the times of a file or a directory advances the epoch.
#[test]
fn epoch_advances_on_set_times() {
    let fat: FatHandle = FatHandle::new();
    fat.create_new(&test_path("times.txt"), false, true)
        .expect("create should succeed");
    fat.mkdir(&test_path("dir")).expect("mkdir should succeed");
    for path in ["times.txt", "dir"] {
        assert_advances_epoch(&fat, path, || {
            fat.set_times(&test_path(path), Some(EPOCH_TEST_TIME), Some(EPOCH_TEST_TIME))
                .expect("set_times should succeed");
        });
    }
}

/// Tests that writing and truncating through a handle advance the epoch, even though they do not go
/// through the filesystem.
#[test]
fn epoch_advances_on_handle_changes() {
    let fat: FatHandle = FatHandle::new();
    let mut file: FatFile<'_> = fat
        .create_new(&test_path("handle.txt"), true, true)
        .expect("create should succeed");

    assert_advances_epoch(&fat, "write()", || {
        file.write(b"hello world").expect("write should succeed");
    });
    file.seek(crate::SeekFrom::Start(5))
        .expect("seek should succeed");
    assert_advances_epoch(&fat, "truncate()", || {
        file.truncate().expect("truncate should succeed");
    });
}

/// Tests that dropping the last handle of a removed file advances the epoch, as it frees the data of
/// the file, and that dropping another handle does not.
#[test]
fn epoch_advances_on_freeing_close() {
    let fat: FatHandle = FatHandle::new();
    let mut writer: FatFile<'_> = fat
        .create_new(&test_path("removed.txt"), false, true)
        .expect("create should succeed");
    write_all(&mut writer, b"data");
    let reader: FatFile<'_> = fat
        .open(&test_path("removed.txt"), true, false, false, false)
        .expect("open should succeed");
    fat.unlink(&test_path("removed.txt"))
        .expect("unlink should succeed");

    let before: u64 = fat.epoch();
    drop(writer);
    assert_eq!(fat.epoch(), before, "a close that frees nothing should not advance the epoch");
    assert_advances_epoch(&fat, "the last close of a removed file", || drop(reader));
}

/// Tests that operations that only read the filesystem leave its epoch unchanged.
#[test]
fn epoch_unchanged_by_reads() {
    let fat: FatHandle = FatHandle::new();
    {
        let mut file: FatFile<'_> = fat
            .create_new(&test_path("data.txt"), true, true)
            .expect("create should succeed");
        write_all(&mut file, b"some data");
    }
    fat.mkdir(&test_path("dir")).expect("mkdir should succeed");

    let before: u64 = fat.epoch();

    fat.stat(&test_path("data.txt"))
        .expect("stat should succeed");
    assert_eq!(
        fat.stat(&test_path("missing.txt")).unwrap_err(),
        Fat32Error::NotFound,
        "stat of a missing file should fail"
    );
    fat.read_dir(&test_path(""))
        .expect("read_dir should succeed");
    assert!(fat.file_raw_region(&test_path("data.txt")).is_some(), "file should be contiguous");
    assert!(
        fat.has_non_directory_ancestor(&test_path("data.txt/child")),
        "a file is not a directory"
    );
    {
        // Opening an existing file with `create` set, but without `truncate`, leaves it alone.
        let mut file: FatFile<'_> = fat
            .open(&test_path("data.txt"), true, false, true, false)
            .expect("open for read should succeed");
        assert_eq!(read_to_end(&mut file), b"some data", "file should keep its data");
        file.len().expect("len should succeed");
        file.flush().expect("flush should succeed");
    }
    // Setting nothing changes nothing.
    fat.set_times(&test_path("data.txt"), None, None)
        .expect("set_times should succeed");

    assert_eq!(fat.epoch(), before, "reads should not advance the epoch");
}

// -- Debug trait test --------------------------------------------------------

/// Tests that Fat implements Debug.
#[test]
fn fat_debug() {
    let handle: FatHandle = FatHandle::new();
    let fat: &Fat = &handle;
    let debug: alloc::string::String = alloc::format!("{fat:?}");
    assert!(debug.contains("Fat"), "debug should contain type name");
}

// -- stats tests -------------------------------------------------------------

/// Tests that the statistics of a filesystem follow the clusters that its files take and give back.
#[test]
fn stats_follow_allocations() {
    let fat: FatHandle = FatHandle::new();
    let empty: FatStats = fat.stats().expect("stats should succeed");
    assert!(empty.cluster_size > 0, "a cluster should have a size");
    assert!(empty.total_clusters > 0, "the filesystem should have clusters");
    assert!(empty.free_clusters <= empty.total_clusters, "free clusters should be clusters");

    // Three clusters of data, in a file of the root directory, which takes no cluster on FAT12.
    let data: Vec<u8> = vec![0xa5; 3 * empty.cluster_size as usize];
    {
        let mut file: FatFile<'_> = fat
            .create_new(&test_path("data.bin"), false, true)
            .expect("create should succeed");
        write_all(&mut file, &data);
        file.flush().expect("flush should succeed");
    }
    let written: FatStats = fat.stats().expect("stats should succeed");
    assert_eq!(written.cluster_size, empty.cluster_size, "the cluster size should not change");
    assert_eq!(written.total_clusters, empty.total_clusters, "the clusters should not change");
    assert_eq!(written.free_clusters, empty.free_clusters - 3, "data should take three clusters");

    fat.unlink(&test_path("data.bin"))
        .expect("unlink should succeed");
    let removed: FatStats = fat.stats().expect("stats should succeed");
    assert_eq!(removed, empty, "unlink should give the clusters back");
}

// -- node tests --------------------------------------------------------------

/// Tests that the times of a directory are set.
#[test]
fn set_times_on_directory() {
    let fat: FatHandle = FatHandle::new();
    fat.mkdir(&test_path("dir")).expect("mkdir should succeed");
    fat.set_times(&test_path("dir"), Some(EPOCH_TEST_TIME), Some(EPOCH_TEST_TIME))
        .expect("set_times should succeed");
    let info: FatStat = fat.stat(&test_path("dir")).expect("stat should succeed");
    let day: i64 = EPOCH_TEST_TIME - EPOCH_TEST_TIME % 86_400;
    assert_eq!((info.mtime, info.atime), (EPOCH_TEST_TIME, day), "times of the directory");
}

/// Tests that a file that is created and written in an odd second does not report that its status
/// changed after it was last modified, although FAT keeps odd seconds of creation times only,
/// whether its path, its node or a handle reports it.
#[test]
fn status_changes_with_the_last_modification() {
    // 2026-08-11T21:02:05Z.
    const ODD_SECOND: i64 = 1_786_482_125;

    let mut image: Vec<u8> = vec![0u8; IMG_SIZE];
    format_volume(&mut image).expect("format should succeed");
    // SAFETY: The image outlives the filesystem.
    let view: Image = unsafe { Image::new(image.as_mut_ptr(), IMG_SIZE, true) }.expect("image");
    let volume: Volume = Volume::new(view).expect("volume should be valid");
    let fat: Fat = Fat {
        tree: Box::new(Tree::new(volume, || ODD_SECOND)),
        epoch: Box::new(Epoch::new()),
    };
    let path: FatResolvedPath = test_path("file.txt");
    let mut file: FatFile<'_> = fat
        .create_new(&path, false, true)
        .expect("create should succeed");
    write_all(&mut file, b"data");
    let node: FatNode = fat.node(&path).expect("node should exist");
    assert_eq!(fat.tree.stat(node.index).map(|stat| stat.created), Ok(ODD_SECOND));

    for info in [fat.stat(&path), fat.stat_node(node), file.stat()] {
        let info: FatStat = info.expect("stat should succeed");
        assert_eq!((info.mtime, info.ctime), (ODD_SECOND - 1, ODD_SECOND - 1));
    }
}

/// Tests that the number of a file tells it apart from other files, follows it when it is renamed,
/// and goes with it when it is removed.
#[test]
fn file_numbers_identify_files() {
    let fat: FatHandle = FatHandle::new();
    let ino = |path: &str| fat.stat(&test_path(path)).expect("stat should succeed").ino;
    for path in ["a.txt", "b.txt"] {
        fat.create_new(&test_path(path), false, true)
            .expect("create should succeed");
    }
    let a: u64 = ino("a.txt");
    assert!(a != ino("b.txt") && a != ino(""), "files should have their own numbers");
    fat.rename(&test_path("a.txt"), &test_path("c.txt"))
        .expect("rename should succeed");
    assert_eq!(ino("c.txt"), a, "a renamed file should keep its number");
    fat.unlink(&test_path("c.txt"))
        .expect("unlink should succeed");
    fat.create_new(&test_path("c.txt"), false, true)
        .expect("create should succeed");
    assert_ne!(ino("c.txt"), a, "a new file should get a new number");
}

/// Tests that the node of a directory reports its metadata whatever becomes of its path, and
/// nothing once the directory is removed, even if another directory takes its place.
#[test]
fn nodes_follow_their_directory() {
    let fat: FatHandle = FatHandle::new();
    fat.mkdir(&test_path("dir")).expect("mkdir should succeed");
    let node: FatNode = fat.node(&test_path("dir")).expect("node should exist");
    let number: u64 = fat
        .stat(&test_path("dir"))
        .expect("stat should succeed")
        .ino;
    assert_eq!(node.number(), number, "the node should have the number of the directory");

    fat.rename(&test_path("dir"), &test_path("moved"))
        .expect("rename should succeed");
    fat.create_new(&test_path("dir"), false, true)
        .expect("create should succeed");
    let info: FatStat = fat.stat_node(node).expect("stat_node should succeed");
    assert!(info.is_dir && info.ino == number, "the node should report the moved directory");

    fat.rmdir(&test_path("moved"))
        .expect("rmdir should succeed");
    fat.mkdir(&test_path("other"))
        .expect("mkdir should succeed");
    assert_eq!(fat.stat_node(node).unwrap_err(), Fat32Error::NotFound, "directory removed");
}

/// Tests that the handles of a file share it: they see each other's writes, keep writing the file
/// when it is renamed, and keep its data when it is removed, until the last of them is dropped.
#[test]
fn handles_share_their_file() {
    let fat: FatHandle = FatHandle::new();
    fat.mkdir(&test_path("dir")).expect("mkdir should succeed");
    let free: u32 = fat.stats().expect("stats should succeed").free_clusters;
    let mut writer: FatFile<'_> = fat
        .create_new(&test_path("file.txt"), false, true)
        .expect("create should succeed");
    let mut reader: FatFile<'_> = fat
        .open(&test_path("file.txt"), true, false, false, false)
        .expect("open should succeed");
    write_all(&mut writer, b"data");
    assert_eq!(read_to_end(&mut reader), b"data", "the reader should see the write");
    fat.rename(&test_path("file.txt"), &test_path("dir/moved.txt"))
        .expect("rename should succeed");
    write_all(&mut writer, b" more");
    let info: FatStat = fat
        .stat(&test_path("dir/moved.txt"))
        .expect("stat should succeed");
    assert_eq!(info.size, 9, "the renamed file should be written");
    fat.unlink(&test_path("dir/moved.txt"))
        .expect("unlink should succeed");
    write_all(&mut writer, b"!");
    assert_eq!(read_to_end(&mut reader), b" more!", "the removed file should keep its data");
    assert_eq!(fat.stats().expect("stats").free_clusters, free - 1, "data kept");
    drop(writer);
    drop(reader);
    assert_eq!(fat.stats().expect("stats").free_clusters, free, "data freed on the last close");
}
