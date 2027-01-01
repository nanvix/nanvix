// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use crate::fat::{
    boot_sector::FatType,
    image::Image,
    node::ROOT_NUMBER,
    table::write_entry,
    test_images::{
        format,
        mount,
        OracleFs,
    },
    timestamp::FAT_EPOCH_SECS,
};
use ::fatfs::{
    Date,
    DateTime,
    FatType as OracleType,
    FormatVolumeOptions,
    Time,
    Write as _,
};
use ::std::{
    string::String,
    vec,
    vec::Vec,
};

/// Path of a directory with a long name.
const DIRECTORY: &str = "Long Directory";

/// Path of a file with a long name, whose clusters interleave with those of [`OTHER`].
const FRAGMENTED: &str = "Long Directory/Long File Name.txt";

/// Path of a file whose clusters interleave with those of [`FRAGMENTED`].
const OTHER: &str = "Long Directory/other.bin";

/// Path of a file whose clusters are contiguous.
const CONTIGUOUS: &str = "contiguous.bin";

/// Size of [`FRAGMENTED`].
const FRAGMENTED_LEN: usize = 2000;

/// Returns the data of a file of the test volumes, which repeats every 251 bytes, so that no two
/// clusters of a file hold the same data.
fn pattern(seed: u8, len: usize) -> Vec<u8> {
    (0..len)
        .map(|index: usize| ((index % 251) as u8).wrapping_mul(31).wrapping_add(seed))
        .collect()
}

/// Formats a volume with clusters of 512 bytes, and populates it with rust-fatfs.
fn populated(fat_type: OracleType) -> Vec<u8> {
    let len: usize = match fat_type {
        OracleType::Fat12 => 256 * 1024,
        OracleType::Fat16 => 4096 * 1024,
        OracleType::Fat32 => 40960 * 1024,
    };
    let mut image: Vec<u8> = format(
        len,
        FormatVolumeOptions::new()
            .fat_type(fat_type)
            .bytes_per_cluster(512),
    );
    {
        let fs: OracleFs<'_> = mount(&mut image);
        let root = fs.root_dir();
        root.create_file("foo.").expect("create");
        root.create_dir(DIRECTORY).expect("create directory");
        let (mut fragmented, mut other) = (
            root.create_file(FRAGMENTED).expect("create"),
            root.create_file(OTHER).expect("create"),
        );
        let (data, other_data): (Vec<u8>, Vec<u8>) = (pattern(1, FRAGMENTED_LEN), pattern(2, 1200));
        for (part, other_part) in data
            .chunks(512)
            .zip(other_data.chunks(512).chain([[].as_slice()]))
        {
            fragmented.write_all(part).expect("write");
            other.write_all(other_part).expect("write");
        }
        fragmented.set_created(DateTime::new(Date::new(2026, 8, 11), Time::new(21, 2, 5, 370)));
        fragmented.set_modified(DateTime::new(Date::new(2024, 1, 1), Time::new(0, 0, 4, 0)));
        fragmented.set_accessed(Date::new(2025, 12, 25));
        drop(fragmented);
        drop(other);
        let mut contiguous = root.create_file(CONTIGUOUS).expect("create");
        contiguous.write_all(&pattern(3, 1500)).expect("write");
    }
    image
}

/// Opens the tree of an image.
fn tree(image: &mut [u8]) -> Tree {
    // SAFETY: The image outlives the tree in every test.
    let image: Image =
        unsafe { Image::new(image.as_mut_ptr(), image.len(), false) }.expect("image");
    Tree::new(Volume::new(image).expect("volume"), || FAT_EPOCH_SECS)
}

/// Tests that paths are looked up, by long and short names, to nodes whose metadata is what
/// rust-fatfs wrote and whose numbers tell them apart, for every variant.
#[test]
fn looks_up_what_rust_fatfs_wrote() {
    for fat_type in [OracleType::Fat12, OracleType::Fat16, OracleType::Fat32] {
        let mut image: Vec<u8> = populated(fat_type);
        let names: Vec<String> = {
            let fs: OracleFs<'_> = mount(&mut image);
            let entries = fs.root_dir().iter();
            entries
                .map(|entry| entry.expect("entry").file_name())
                .collect()
        };
        let tree: Tree = tree(&mut image);
        let file: NodeIndex = tree.lookup(FRAGMENTED).expect("file");
        assert_eq!(tree.lookup("long directory/LONGFI~1.TXT"), Ok(file), "{fat_type:?}");
        let stat: NodeStat = tree.stat(file).expect("stat");
        let expected: NodeStat = NodeStat {
            number: stat.number,
            is_dir: false,
            size: FRAGMENTED_LEN as u64,
            accessed: 1_766_620_800,
            modified: 1_704_067_204,
            created: 1_786_482_125,
        };
        assert_eq!(stat, expected, "metadata of {fat_type:?}");
        let root: NodeStat = tree.stat(ROOT).expect("root");
        assert_eq!((root.number, root.is_dir, root.modified), (ROOT_NUMBER, true, FAT_EPOCH_SECS));

        let listed: Vec<Listing> = tree.read_dir(ROOT).expect("listing");
        let listed_names: Vec<&str> = listed.iter().map(|entry| entry.name.as_str()).collect();
        assert_eq!(listed_names, names, "listing of {fat_type:?}");
        let mut numbers: Vec<u64> = vec![stat.number, ROOT_NUMBER];
        for entry in &listed {
            let node: NodeIndex = tree.lookup(&entry.name).expect("lookup");
            assert_eq!(tree.stat(node), Ok(entry.stat), "{} of {fat_type:?}", entry.name);
            numbers.push(entry.stat.number);
        }
        numbers.sort_unstable();
        numbers.dedup();
        assert_eq!(numbers.len(), listed.len() + 2, "distinct numbers of {fat_type:?}");
    }
}

/// Tests that paths that name nothing, or that go through files, are rejected.
#[test]
fn rejects_invalid_paths() {
    let mut image: Vec<u8> = populated(OracleType::Fat12);
    let tree: Tree = tree(&mut image);
    assert_eq!(tree.lookup("missing"), Err(Fat32Error::NotFound));
    assert_eq!(tree.lookup("Long Directory/missing"), Err(Fat32Error::NotFound));
    assert_eq!(tree.lookup("contiguous.bin/file"), Err(Fat32Error::NotADirectory));
    assert_eq!(tree.lookup("Long Directory/.."), Err(Fat32Error::InvalidPath));
    let file: NodeIndex = tree.lookup(CONTIGUOUS).expect("file");
    assert_eq!(tree.read_dir(file), Err(Fat32Error::NotADirectory));
    let directory: NodeIndex = tree.lookup(DIRECTORY).expect("directory");
    assert_eq!(
        tree.read_at(directory, 0, &mut [0; 8], &mut Cursor::default()),
        Err(Fat32Error::NotAFile)
    );
}

/// Tests that files read as rust-fatfs wrote them, in order and out of order, for every variant.
#[test]
fn reads_what_rust_fatfs_wrote() {
    let data: Vec<u8> = pattern(1, FRAGMENTED_LEN);
    for fat_type in [OracleType::Fat12, OracleType::Fat16, OracleType::Fat32] {
        let mut image: Vec<u8> = populated(fat_type);
        let tree: Tree = tree(&mut image);
        let file: NodeIndex = tree.lookup(FRAGMENTED).expect("file");
        let mut cursor: Cursor = Cursor::default();
        let mut read: Vec<u8> = Vec::new();
        let mut buf: [u8; 300] = [0; 300];
        loop {
            let count: usize = tree
                .read_at(file, read.len() as u64, &mut buf, &mut cursor)
                .expect("read");
            if count == 0 {
                break;
            }
            read.extend_from_slice(&buf[..count]);
        }
        assert!(read == data, "sequential reads of {fat_type:?}");
        for offset in [1900, 10, 1023, 0] {
            let count: usize = tree
                .read_at(file, offset as u64, &mut buf, &mut cursor)
                .expect("read");
            assert_eq!(
                count,
                (FRAGMENTED_LEN - offset).min(300),
                "read at {offset} of {fat_type:?}"
            );
            assert!(
                buf[..count] == data[offset..offset + count],
                "data at {offset} of {fat_type:?}"
            );
        }
        assert_eq!(tree.read_at(file, 5000, &mut buf, &mut cursor), Ok(0), "past the end");
    }
}

/// Tests that reads fail on a cluster that is not in a chain, past the chain of a file, and past the
/// clusters of the volume, which only a chain that loops reaches.
#[test]
fn rejects_reads_of_broken_chains() {
    let mut image: Vec<u8> = populated(OracleType::Fat12);
    {
        // SAFETY: The image outlives the volume.
        let raw: Image =
            unsafe { Image::new(image.as_mut_ptr(), image.len(), true) }.expect("image");
        let volume: Volume = Volume::new(raw).expect("volume");
        let find = |directory: Directory, name: &str| -> NamedEntry {
            directory.find(&volume, name).expect("find").expect("entry")
        };
        let root: Directory = Directory::root(&volume);
        let first: u32 = find(root, CONTIGUOUS).entry.first_cluster(FatType::Fat12);
        write_entry(volume.image(), volume.boot(), first, ClusterEntry::Free).expect("free");
        let directory: Directory = Directory::of(&volume, &find(root, DIRECTORY).entry);
        // Make the chain of the fragmented file loop, and both files of the directory larger than
        // their chains.
        for name in ["Long File Name.txt", "other.bin"] {
            let mut file: NamedEntry = find(directory, name);
            let first: u32 = file.entry.first_cluster(FatType::Fat12);
            if name.starts_with("Long") {
                let last: u32 = volume.chain(first).last().expect("last").expect("cluster");
                write_entry(volume.image(), volume.boot(), last, ClusterEntry::Next(first))
                    .expect("loop");
            }
            file.entry.size = u32::MAX;
            volume
                .image()
                .write(file.offset, &file.entry.encode())
                .expect("size");
        }
    }
    let tree: Tree = tree(&mut image);
    let mut buf: [u8; 16] = [0; 16];
    let mut read = |path: &str, offset: u64| -> Result<usize, Fat32Error> {
        let node: NodeIndex = tree.lookup(path).expect("lookup");
        tree.read_at(node, offset, &mut buf, &mut Cursor::default())
    };
    assert_eq!(read(CONTIGUOUS, 0), Err(Fat32Error::IoError), "free cluster");
    assert_eq!(read(OTHER, 1536), Err(Fat32Error::IoError), "past the chain");
    let past: u64 = u64::from(tree.volume.boot().cluster_count()) * 512;
    assert_eq!(read(FRAGMENTED, past), Err(Fat32Error::IoError), "past the volume");
}
/// Tests that only files whose clusters are contiguous are served in place, and that their canonical
/// paths spell them by their names.
#[test]
fn serves_contiguous_files_in_place() {
    let mut image: Vec<u8> = populated(OracleType::Fat16);
    let tree: Tree = tree(&mut image);
    let region = |path: &str| {
        tree.raw_region(tree.lookup(path).expect("lookup"))
            .expect("region")
    };
    let (address, len): (*const u8, usize) = region(CONTIGUOUS).expect("contiguous file");
    // SAFETY: The region lies in the image, which outlives the slice.
    let bytes: &[u8] = unsafe { ::core::slice::from_raw_parts(address, len) };
    assert!(bytes == pattern(3, 1500), "data in place");
    assert_eq!(region(FRAGMENTED), None, "fragmented file");
    assert_eq!(region("foo."), None, "empty file");
    assert_eq!(region(DIRECTORY), None, "directory");

    let cases: [(&str, &str); 4] = [
        ("longdi~1/LONGFI~1.TXT", FRAGMENTED),
        ("FOO", "foo."),
        ("LONGDI~1/missing/file", "Long Directory/missing/file"),
        ("LONGDI~1/LONGFI~1.TXT/a", "Long Directory/Long File Name.txt/a"),
    ];
    for (path, canonical) in cases {
        assert_eq!(tree.canonical_path(path), canonical, "{path}");
    }
}

/// Tests that canonical paths resolve nothing in a directory without a cluster, as lookups do not.
#[test]
fn canonical_paths_resolve_what_lookups_do() {
    let mut image: Vec<u8> = populated(OracleType::Fat12);
    let before: Tree = tree(&mut image);
    let node: NodeIndex = before.lookup(DIRECTORY).expect("lookup");
    let nodes: RefMut<'_, NodeTable> = before.nodes().expect("nodes");
    let offset: usize = nodes.get(node).expect("node").location.expect("entry");
    // Give the directory no cluster: the low half of its first cluster is at offset 26 of its entry.
    image[offset + 26..offset + 28].fill(0);
    let tree: Tree = tree(&mut image);
    assert_eq!(tree.lookup("LONGDI~1/FOO"), Err(Fat32Error::IoError), "broken directory");
    assert_eq!(tree.canonical_path("LONGDI~1/FOO"), "Long Directory/FOO", "broken directory");
}

/// Tests that a node counts its open handles.
#[test]
fn counts_open_handles() {
    let mut image: Vec<u8> = populated(OracleType::Fat12);
    let tree: Tree = tree(&mut image);
    let file: NodeIndex = tree.lookup(CONTIGUOUS).expect("file");
    tree.open(file).expect("open");
    tree.open(file).expect("open again");
    tree.close(file).expect("close");
    tree.close(file).expect("close again");
    assert_eq!(tree.close(file), Err(Fat32Error::IoError), "closed file");
}
