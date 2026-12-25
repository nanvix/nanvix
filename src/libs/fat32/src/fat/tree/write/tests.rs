// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use crate::fat::{
    image::Image,
    node::ROOT,
    table::{
        write_entry,
        ClusterEntry,
    },
    test_images::{
        format,
        mount,
        OracleFs,
    },
    tree::NodeStat,
    volume::Volume,
};
use ::fatfs::{
    Date,
    DateTime,
    FatType as OracleType,
    FormatVolumeOptions,
    Read as _,
    Time,
};
use ::std::{
    vec,
    vec::Vec,
};

/// Time that the clock of the test trees reads: 2026-08-11T21:02:04Z.
const NOW: i64 = 1_786_482_124;

/// Size of the clusters of the test volumes.
const CLUSTER: usize = 512;

/// Returns the data that the tests write, which repeats every 251 bytes, so that no two clusters of
/// a file hold the same data.
fn pattern(seed: usize, len: usize) -> Vec<u8> {
    (0..len)
        .map(|index: usize| ((index % 251) * 7 + seed * 13) as u8)
        .collect()
}

/// Formats a volume with rust-fatfs, which creates two empty files, `a.bin` and `b.bin`, and a
/// directory, `Sub`, in its root directory.
fn image(fat_type: OracleType) -> Vec<u8> {
    let len: usize = match fat_type {
        OracleType::Fat12 => 256 * 1024,
        OracleType::Fat16 => 4096 * 1024,
        OracleType::Fat32 => 40960 * 1024,
    };
    let options: FormatVolumeOptions = FormatVolumeOptions::new()
        .fat_type(fat_type)
        .bytes_per_cluster(CLUSTER as u32);
    let mut image: Vec<u8> = format(len, options);
    {
        let fs: OracleFs<'_> = mount(&mut image);
        fs.root_dir().create_file("a.bin").expect("create");
        fs.root_dir().create_file("b.bin").expect("create");
        fs.root_dir().create_dir("Sub").expect("create directory");
    }
    image
}

/// Opens the tree of an image, whose clock reads [`NOW`].
fn tree(image: &mut [u8], writable: bool) -> Tree {
    // SAFETY: The image outlives the tree in every test.
    let image: Image =
        unsafe { Image::new(image.as_mut_ptr(), image.len(), writable) }.expect("image");
    Tree::new(Volume::new(image).expect("volume"), || NOW)
}

/// Reads a file of the root directory with rust-fatfs.
fn oracle_read(fs: &OracleFs<'_>, name: &str) -> Vec<u8> {
    let mut file = fs.root_dir().open_file(name).expect("open");
    let mut data: Vec<u8> = Vec::new();
    let mut buf: [u8; CLUSTER] = [0; CLUSTER];
    loop {
        match file.read(&mut buf).expect("read") {
            0 => return data,
            count => data.extend_from_slice(&buf[..count]),
        }
    }
}

/// Reads a whole file with a tree.
fn read(tree: &Tree, node: NodeIndex, cursor: &mut Cursor) -> Vec<u8> {
    let size: usize = tree.stat(node).expect("stat").size as usize;
    let mut data: Vec<u8> = vec![0; size];
    let mut done: usize = 0;
    while done < size {
        done += tree
            .read_at(node, done as u64, &mut data[done..], cursor)
            .expect("read");
    }
    data
}

/// Tests that rust-fatfs reads the data, sizes, times and free clusters that a tree writes, for
/// appends that fragment two files, an overwrite, and a write past the end of a file.
#[test]
fn rust_fatfs_reads_what_the_tree_writes() {
    for fat_type in [OracleType::Fat12, OracleType::Fat16, OracleType::Fat32] {
        let mut image: Vec<u8> = image(fat_type);
        let tree: Tree = tree(&mut image, true);
        let nodes: [NodeIndex; 2] =
            ["a.bin", "b.bin"].map(|path: &str| tree.lookup(path).expect("lookup"));
        let mut expected: [Vec<u8>; 2] = [Vec::new(), Vec::new()];
        let mut cursors: [Cursor; 2] = [Cursor::default(); 2];
        for round in 0..8 {
            for index in 0..2 {
                let data: Vec<u8> = pattern(round * 2 + index, 300);
                let offset: u64 = expected[index].len() as u64;
                let written = tree.write_at(nodes[index], offset, &data, &mut cursors[index]);
                assert_eq!(written, Ok(300), "append to file {index} of {fat_type:?}");
                expected[index].extend_from_slice(&data);
            }
        }
        assert_eq!(tree.write_at(nodes[0], 1000, &[0xAB; 700], &mut cursors[0]), Ok(700));
        expected[0][1000..1700].fill(0xAB);
        assert_eq!(tree.write_at(nodes[1], 3000, b"tail", &mut cursors[1]), Ok(4));
        expected[1].resize(3000, 0);
        expected[1].extend_from_slice(b"tail");
        for index in 0..2 {
            assert!(read(&tree, nodes[index], &mut Cursor::default()) == expected[index]);
            assert_eq!(tree.stat(nodes[index]).map(|stat| stat.modified), Ok(NOW));
        }
        let free: u32 = tree.volume.free_clusters().expect("free clusters");

        let fs: OracleFs<'_> = mount(&mut image);
        for (name, data) in [("a.bin", &expected[0]), ("b.bin", &expected[1])] {
            assert!(oracle_read(&fs, name) == *data, "data of {name} on {fat_type:?}");
        }
        for entry in fs
            .root_dir()
            .iter()
            .map(|entry| entry.expect("entry"))
            .filter(|e| e.is_file())
        {
            let modified: DateTime = entry.modified();
            assert_eq!(
                (modified.date, modified.time),
                (Date::new(2026, 8, 11), Time::new(21, 2, 4, 0))
            );
        }
        assert_eq!(
            fs.stats().expect("stats").free_clusters(),
            free,
            "free clusters of {fat_type:?}"
        );
    }
}

/// Tests that files shrink and grow, that their new bytes read as zeros, that the clusters that
/// they no longer need are freed, and that a reader whose clusters were freed reads on right.
#[test]
fn truncates_and_extends_files() {
    let mut image: Vec<u8> = image(OracleType::Fat12);
    let tree: Tree = tree(&mut image, true);
    let (a, b): (NodeIndex, NodeIndex) =
        (tree.lookup("a.bin").expect("a"), tree.lookup("b.bin").expect("b"));
    let free: u32 = tree.volume.free_clusters().expect("free clusters");
    let mut cursor: Cursor = Cursor::default();
    assert_eq!(tree.write_at(a, 0, &pattern(1, 2000), &mut cursor), Ok(2000));
    // The reader ends at the fourth cluster of a.bin, which b.bin takes below.
    let mut reader: Cursor = Cursor::default();
    assert!(read(&tree, a, &mut reader) == pattern(1, 2000));
    tree.set_len(a, 700, &mut cursor).expect("shrink");
    assert_eq!(tree.volume.free_clusters(), Ok(free - 2), "two clusters freed");
    tree.set_len(a, 1500, &mut cursor).expect("grow");
    tree.set_len(a, 700, &mut cursor).expect("shrink again");
    assert_eq!(tree.write_at(b, 0, &pattern(2, 1024), &mut Cursor::default()), Ok(1024));
    tree.set_len(a, 1500, &mut cursor).expect("grow again");
    assert_eq!(tree.write_at(a, 1500, &pattern(3, 500), &mut cursor), Ok(500));
    let mut expected: Vec<u8> = pattern(1, 700);
    expected.resize(1500, 0);
    expected.extend_from_slice(&pattern(3, 500));
    let mut buf: [u8; 100] = [0; 100];
    assert_eq!(tree.read_at(a, 1900, &mut buf, &mut reader), Ok(100));
    assert!(buf[..] == expected[1900..], "reader after the chain changed");
    assert!(read(&tree, a, &mut Cursor::default()) == expected, "zeros after the old end");

    tree.set_len(a, 0, &mut cursor).expect("empty");
    assert_eq!(tree.stat(a).map(|stat| stat.size), Ok(0));
    assert_eq!(tree.volume.free_clusters(), Ok(free - 2), "only b.bin has clusters");
    let fs: OracleFs<'_> = mount(&mut image);
    assert!(oracle_read(&fs, "a.bin").is_empty());
    assert!(oracle_read(&fs, "b.bin") == pattern(2, 1024));
    assert_eq!(fs.stats().expect("stats").free_clusters(), free - 2);
}
/// Tests that the times of files and directories are set at their resolutions, and that rust-fatfs
/// reads them.
#[test]
fn sets_times_of_files_and_directories() {
    let mut image: Vec<u8> = image(OracleType::Fat16);
    let tree: Tree = tree(&mut image, true);
    for path in ["a.bin", "Sub"] {
        let node: NodeIndex = tree.lookup(path).expect("lookup");
        // 2025-12-25T01:00:00Z and 2024-01-01T00:00:05Z.
        tree.set_times(node, Some(1_766_624_400), Some(1_704_067_205))
            .expect("set times");
        tree.set_times(node, None, None).expect("keep times");
        let stat: NodeStat = tree.stat(node).expect("stat");
        assert_eq!((stat.accessed, stat.modified), (1_766_620_800, 1_704_067_204), "{path}");
    }
    tree.set_times(ROOT, None, Some(NOW)).expect("root");
    assert_eq!(tree.stat(ROOT).map(|stat| stat.modified), Ok(NOW));

    let fs: OracleFs<'_> = mount(&mut image);
    for entry in fs
        .root_dir()
        .iter()
        .map(|entry| entry.expect("entry"))
        .filter(|e| e.file_name() != "b.bin")
    {
        let modified: DateTime = entry.modified();
        assert_eq!(entry.accessed(), Date::new(2025, 12, 25), "{}", entry.file_name());
        assert_eq!((modified.date, modified.time), (Date::new(2024, 1, 1), Time::new(0, 0, 4, 0)));
    }
}

/// Tests that writes that cannot be made fail, and that a write that fills the volume writes what
/// fits.
#[test]
fn rejects_writes_that_cannot_be_made() {
    let mut image: Vec<u8> = image(OracleType::Fat12);
    {
        let tree: Tree = tree(&mut image, false);
        let a: NodeIndex = tree.lookup("a.bin").expect("a");
        assert_eq!(tree.write_at(a, 0, b"x", &mut Cursor::default()), Err(Fat32Error::ReadOnly));
        assert_eq!(tree.set_len(a, 1, &mut Cursor::default()), Err(Fat32Error::ReadOnly));
        assert_eq!(tree.set_times(a, Some(NOW), None), Err(Fat32Error::ReadOnly));
    }
    let tree: Tree = tree(&mut image, true);
    let (a, b): (NodeIndex, NodeIndex) =
        (tree.lookup("a.bin").expect("a"), tree.lookup("b.bin").expect("b"));
    let directory: NodeIndex = tree.lookup("Sub").expect("directory");
    let mut cursor: Cursor = Cursor::default();
    assert_eq!(tree.write_at(directory, 0, b"x", &mut cursor), Err(Fat32Error::NotAFile));
    assert_eq!(tree.set_len(directory, 0, &mut cursor), Err(Fat32Error::NotAFile));
    assert_eq!(tree.write_at(a, MAX_FILE_SIZE, b"x", &mut cursor), Err(Fat32Error::FileTooLarge));
    assert_eq!(tree.set_len(a, MAX_FILE_SIZE + 1, &mut cursor), Err(Fat32Error::FileTooLarge));

    let capacity: usize = tree.volume.free_clusters().expect("free clusters") as usize * CLUSTER;
    assert_eq!(tree.write_at(a, 0, &vec![1; capacity + 1000], &mut cursor), Ok(capacity));
    assert_eq!(tree.write_at(a, capacity as u64, b"x", &mut cursor), Err(Fat32Error::NoSpace));
    assert_eq!(tree.write_at(b, 100, b"x", &mut Cursor::default()), Err(Fat32Error::NoSpace));
    assert_eq!(tree.set_len(b, 10, &mut Cursor::default()), Err(Fat32Error::NoSpace));
    assert_eq!(tree.stat(b).map(|stat| stat.size), Ok(0), "b.bin keeps its size");
    let fs: OracleFs<'_> = mount(&mut image);
    assert_eq!(oracle_read(&fs, "a.bin").len(), capacity);
}

/// Tests that a file whose chain is broken is neither given stale clusters nor cut: a file with data
/// but no cluster can neither grow nor keep part of its data, though it can be emptied, a write
/// within a file does not walk its chain past its size, and a cut that would free a tail that leads
/// back into the file changes nothing.
#[test]
fn rejects_changes_to_broken_files() {
    let mut image: Vec<u8> = image(OracleType::Fat12);
    let tree: Tree = tree(&mut image, true);
    let fat_type = tree.volume.boot().fat_type();
    let (a, b): (NodeIndex, NodeIndex) =
        (tree.lookup("a.bin").expect("a"), tree.lookup("b.bin").expect("b"));
    let mut entry: ShortEntry = tree.entry(a).expect("entry");
    entry.size = 100;
    tree.store(a, entry).expect("size without a cluster");
    let free: u32 = tree.volume.free_clusters().expect("free clusters");
    assert_eq!(tree.write_at(a, 100, b"x", &mut Cursor::default()), Err(Fat32Error::IoError));
    assert_eq!(tree.volume.free_clusters(), Ok(free), "nothing allocated");
    assert_eq!(tree.set_len(a, 10, &mut Cursor::default()), Err(Fat32Error::IoError), "cut");
    assert_eq!(tree.stat(a).map(|stat| stat.size), Ok(100), "a.bin keeps its size");
    assert_eq!(tree.set_len(a, 0, &mut Cursor::default()), Ok(()), "emptied");
    assert_eq!(tree.stat(a).map(|stat| stat.size), Ok(0), "a.bin is empty");

    // The chain of b.bin loops past its only cluster.
    assert_eq!(tree.write_at(b, 0, &[1; 100], &mut Cursor::default()), Ok(100));
    let first: u32 = tree.entry(b).expect("entry").first_cluster(fat_type);
    let second: u32 = tree.volume.allocate(Some(first)).expect("second cluster");
    let looped: ClusterEntry = ClusterEntry::Next(first);
    write_entry(tree.volume.image(), tree.volume.boot(), second, looped).expect("loop");
    assert_eq!(tree.write_at(b, 0, &[2; 50], &mut Cursor::default()), Ok(50), "overwrite");
    assert_eq!(tree.set_len(b, 10, &mut Cursor::default()), Err(Fat32Error::IoError), "cut");
    assert_eq!(tree.volume.entry(first), Ok(ClusterEntry::Next(second)), "chain left as it is");
    assert_eq!(tree.stat(b).map(|stat| stat.size), Ok(100), "size left as it is");
}
