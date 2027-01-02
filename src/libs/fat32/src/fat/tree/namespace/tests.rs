// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use crate::fat::{
    boot_sector::FatType,
    format::FormatOptions,
    image::Image,
    short_name,
    table::{
        write_entry,
        ClusterEntry,
    },
    test_images::formatted,
    tree::{
        Cursor,
        NodeStat,
    },
    volume::Volume,
};
use ::std::{
    format,
    string::String,
    vec,
    vec::Vec,
};

/// Time that the clock of the test trees reads: 2026-08-11T21:02:04Z.
const NOW: i64 = 1_786_482_124;

/// Formats an empty volume of a variant, with clusters of 512 bytes.
fn image(fat_type: FatType) -> Vec<u8> {
    let len: usize = match fat_type {
        FatType::Fat12 => 256 * 1024,
        FatType::Fat16 => 4096 * 1024,
        FatType::Fat32 => 40960 * 1024,
    };
    let options: FormatOptions = FormatOptions {
        fat_type: Some(fat_type),
        bytes_per_cluster: Some(512),
        ..FormatOptions::default()
    };
    formatted(len, options)
}

/// Opens the writable tree of an image, whose clock reads [`NOW`].
fn tree(image: &mut [u8]) -> Tree {
    // SAFETY: The image outlives the tree in every test.
    let image: Image = unsafe { Image::new(image.as_mut_ptr(), image.len(), true) }.expect("image");
    Tree::new(Volume::new(image).expect("volume"), || NOW)
}

/// Lists a directory of an image afresh: long names and short names, sorted.
fn reread_list(image: &mut [u8], path: &str) -> Vec<(String, String)> {
    let tree: Tree = tree(image);
    let node: NodeIndex = tree.lookup(path).expect("lookup");
    let directory: Directory = tree.directory(node).expect("directory");
    let mut names: Vec<(String, String)> = directory
        .entries(&tree.volume)
        .map(|entry| entry.expect("entry"))
        .map(|entry| (entry.name, short_name::decode(&entry.entry.name, entry.entry.case)))
        .collect();
    names.sort();
    names
}

/// Reads a file of an image afresh.
fn reread(image: &mut [u8], path: &str) -> Vec<u8> {
    let tree: Tree = tree(image);
    let node: NodeIndex = tree.lookup(path).expect("lookup");
    let mut data: Vec<u8> = vec![0; 4096];
    let len: usize = tree
        .read_at(node, 0, &mut data, &mut Cursor::default())
        .expect("read");
    data.truncate(len);
    data
}
/// Returns a sorted list of pairs of strings.
fn pairs(names: &[(&str, &str)]) -> Vec<(String, String)> {
    let mut pairs: Vec<(String, String)> = names
        .iter()
        .map(|&(long, short)| (String::from(long), String::from(short)))
        .collect();
    pairs.sort();
    pairs
}

/// Tests that another tree reads the files and directories that a tree creates, with the short
/// names that rust-fatfs read in them, data and times, and that names that are taken or not valid
/// are rejected.
#[test]
fn another_tree_reads_what_the_tree_creates() {
    for fat_type in [FatType::Fat12, FatType::Fat16, FatType::Fat32] {
        let mut image: Vec<u8> = image(fat_type);
        let tree: Tree = tree(&mut image);
        for name in [
            "README",
            "hello.txt",
            "Long File Name.txt",
            "Long File Name 2.txt",
            "foo.",
            "résumé.txt",
        ] {
            tree.create(ROOT, name, false).expect("create");
        }
        let directory: NodeIndex = tree
            .create(ROOT, "Sub Directory", true)
            .expect("create directory");
        let nested: NodeIndex = tree.create(directory, "nested.txt", false).expect("create");
        assert_eq!(tree.write_at(nested, 0, b"nested data", &mut Cursor::default()), Ok(11));
        assert_eq!(tree.create(ROOT, "HELLO.TXT", false), Err(Fat32Error::AlreadyExists));
        assert_eq!(tree.create(ROOT, "longfi~2.txt", true), Err(Fat32Error::AlreadyExists));
        for name in [".", "..", "a/b", "a*b", ""] {
            assert_eq!(tree.create(ROOT, name, false), Err(Fat32Error::InvalidPath), "{name:?}");
        }
        assert_eq!(tree.create(nested, "x", false), Err(Fat32Error::NotADirectory));
        let free: u32 = tree.volume.free_clusters().expect("free clusters");
        drop(tree);

        let root: Vec<(String, String)> = pairs(&[
            ("README", "README"),
            ("hello.txt", "HELLO.TXT"),
            ("Long File Name.txt", "LONGFI~1.TXT"),
            ("Long File Name 2.txt", "LONGFI~2.TXT"),
            ("foo.", "FOO"),
            ("résumé.txt", "R_SUM_~1.TXT"),
            ("Sub Directory", "SUBDIR~1"),
        ]);
        assert_eq!(reread_list(&mut image, ""), root, "root of {fat_type:?}");
        let sub: Vec<(String, String)> =
            pairs(&[(".", "."), ("..", ".."), ("nested.txt", "NESTED.TXT")]);
        assert_eq!(reread_list(&mut image, "Sub Directory"), sub, "subdirectory of {fat_type:?}");
        assert!(reread(&mut image, "Sub Directory/nested.txt") == b"nested data");
        let tree: Tree = self::tree(&mut image);
        let stat: NodeStat = tree
            .stat(tree.lookup("hello.txt").expect("lookup"))
            .expect("stat");
        let day: i64 = NOW - NOW % 86_400;
        assert_eq!((stat.created, stat.modified, stat.accessed), (NOW, NOW, day), "hello.txt");
        assert_eq!(tree.volume.free_clusters(), Ok(free), "free clusters of {fat_type:?}");
    }
}

/// Tests that files and empty directories are removed, with their clusters, and that what cannot be
/// removed is not.
#[test]
fn removes_files_and_empty_directories() {
    let mut image: Vec<u8> = image(FatType::Fat16);
    let tree: Tree = tree(&mut image);
    let free: u32 = tree.volume.free_clusters().expect("free clusters");
    let file: NodeIndex = tree.create(ROOT, "a.txt", false).expect("create");
    assert_eq!(tree.write_at(file, 0, &[1; 3000], &mut Cursor::default()), Ok(3000));
    let directory: NodeIndex = tree.create(ROOT, "dir", true).expect("create directory");
    tree.create(directory, "inner", false).expect("create");
    assert_eq!(tree.unlink(ROOT, "dir"), Err(Fat32Error::NotAFile));
    assert_eq!(tree.rmdir(ROOT, "a.txt"), Err(Fat32Error::NotADirectory));
    assert_eq!(tree.rmdir(ROOT, "dir"), Err(Fat32Error::NotEmpty));
    assert_eq!(tree.unlink(ROOT, "missing"), Err(Fat32Error::NotFound));
    assert_eq!(tree.unlink(directory, ".."), Err(Fat32Error::NotFound), "dot entry");
    tree.unlink(directory, "INNER").expect("unlink");
    tree.rmdir(ROOT, "DIR").expect("rmdir");
    tree.unlink(ROOT, "A.TXT").expect("unlink");
    assert_eq!(tree.lookup("a.txt"), Err(Fat32Error::NotFound));
    assert_eq!(tree.volume.free_clusters(), Ok(free), "every cluster freed");
    drop(tree);
    assert!(reread_list(&mut image, "").is_empty());
    assert_eq!(self::tree(&mut image).volume.free_clusters(), Ok(free));
}

/// Tests that a file that is removed while it is open keeps its data and clusters until it is
/// closed, and that a file created with its name is another file.
#[test]
fn keeps_open_files_until_they_close() {
    let mut image: Vec<u8> = image(FatType::Fat12);
    let tree: Tree = tree(&mut image);
    let free: u32 = tree.volume.free_clusters().expect("free clusters");
    let file: NodeIndex = tree.create(ROOT, "open.txt", false).expect("create");
    let data: Vec<u8> = (0..1000).map(|index: usize| (index % 251) as u8).collect();
    assert_eq!(tree.write_at(file, 0, &data, &mut Cursor::default()), Ok(1000));
    let number: u64 = tree.stat(file).expect("stat").number;
    tree.open(file).expect("open");
    tree.unlink(ROOT, "open.txt").expect("unlink");
    assert_eq!(tree.lookup("open.txt"), Err(Fat32Error::NotFound));

    let mut cursor: Cursor = Cursor::default();
    assert_eq!(tree.write_at(file, 1000, b"more", &mut cursor), Ok(4));
    let mut read: Vec<u8> = vec![0; 1004];
    assert_eq!(tree.read_at(file, 0, &mut read, &mut cursor), Ok(1004));
    assert!(read[..1000] == data && read[1000..] == *b"more", "data of the removed file");
    let again: NodeIndex = tree.create(ROOT, "open.txt", false).expect("create again");
    assert_ne!(tree.stat(again).expect("stat").number, number, "another file");
    assert_eq!(tree.volume.free_clusters(), Ok(free - 2), "clusters kept while open");

    tree.close(file).expect("close");
    assert_eq!(tree.stat(file), Err(Fat32Error::IoError), "node gone");
    assert_eq!(tree.volume.free_clusters(), Ok(free), "clusters freed on close");
    drop(tree);
    assert_eq!(reread_list(&mut image, ""), pairs(&[("open.txt", "OPEN.TXT")]));
    assert_eq!(self::tree(&mut image).volume.free_clusters(), Ok(free));
}

/// Tests that files and directories are renamed and moved, that their nodes follow them, so that an
/// open handle writes to the renamed entry, and that renames that cannot be made are rejected.
#[test]
fn renames_files_and_directories() {
    let mut image: Vec<u8> = image(FatType::Fat32);
    let tree: Tree = tree(&mut image);
    let file: NodeIndex = tree.create(ROOT, "old name.txt", false).expect("create");
    assert_eq!(tree.write_at(file, 0, b"data", &mut Cursor::default()), Ok(4));
    tree.open(file).expect("open");
    let number: u64 = tree.stat(file).expect("stat").number;
    let (a, b): (NodeIndex, NodeIndex) =
        (tree.create(ROOT, "A", true).expect("A"), tree.create(ROOT, "B", true).expect("B"));
    let moved: NodeIndex = tree
        .create(a, "Moved Directory", true)
        .expect("create directory");
    tree.create(moved, "inside.txt", false).expect("create");

    tree.rename(ROOT, "old name.txt", ROOT, "new name.txt")
        .expect("rename");
    assert_eq!(tree.lookup("old name.txt"), Err(Fat32Error::NotFound));
    assert_eq!(tree.lookup("new name.txt"), Ok(file), "the node follows the entry");
    assert_eq!(tree.write_at(file, 4, b" more", &mut Cursor::default()), Ok(5));
    tree.rename(ROOT, "NEW NAME.TXT", ROOT, "New Name.txt")
        .expect("rename to another spelling");
    assert_eq!(
        tree.stat(tree.lookup("New Name.txt").expect("lookup"))
            .map(|s| s.number),
        Ok(number)
    );

    tree.rename(a, "Moved Directory", b, "Moved")
        .expect("move directory");
    assert_eq!(tree.lookup("A/Moved Directory"), Err(Fat32Error::NotFound));
    assert_eq!(tree.lookup("B/Moved"), Ok(moved), "the node follows the directory");
    tree.lookup("B/Moved/inside.txt")
        .expect("contents moved along");
    let fat_type = tree.volume.boot().fat_type();
    let first = |node: NodeIndex| tree.entry(node).expect("entry").first_cluster(fat_type);
    let boot = tree.volume.boot();
    let at: usize = boot.cluster_offset(first(moved)).expect("offset") + ENTRY_SIZE;
    let dot_dot: ShortEntry = tree.read_short_entry(at, DOT_DOT).expect("..");
    assert_eq!(dot_dot.first_cluster(fat_type), first(b), "`..` points at the new parent");

    assert_eq!(
        tree.rename(ROOT, "B", moved, "B"),
        Err(Fat32Error::InvalidArgument),
        "below itself"
    );
    assert_eq!(tree.rename(ROOT, "B", b, "B"), Err(Fat32Error::InvalidArgument), "into itself");
    assert_eq!(tree.rename(ROOT, "New Name.txt", ROOT, "a"), Err(Fat32Error::AlreadyExists));
    assert_eq!(tree.rename(ROOT, "missing", ROOT, "x"), Err(Fat32Error::NotFound));
    assert_eq!(tree.rename(ROOT, "A", ROOT, "bad/name"), Err(Fat32Error::InvalidPath));
    tree.close(file).expect("close");
    drop(tree);

    let root: Vec<(String, String)> =
        pairs(&[("New Name.txt", "NEWNAM~1.TXT"), ("A", "A"), ("B", "B")]);
    assert_eq!(reread_list(&mut image, ""), root);
    assert!(reread(&mut image, "New Name.txt") == b"data more");
    self::tree(&mut image)
        .lookup("B/Moved/inside.txt")
        .expect("moved file");
}

/// Tests that new short names do not take the long names of other entries, that directories have
/// no handles, that removals and moves that would break the volume change nothing, and that an
/// entry is renamed to its own name in a full directory.
#[test]
fn keeps_the_volume_consistent() {
    let mut image: Vec<u8> = image(FatType::Fat12);
    let tree: Tree = tree(&mut image);
    let imported: ShortEntry = ShortEntry {
        name: *b"OTHER   TXT",
        ..ShortEntry::default()
    };
    let slots: Vec<[u8; ENTRY_SIZE]> = entry_slots("LONGFI~1.TXT", &imported);
    let root: Directory = Directory::root(&tree.volume);
    let first_slot: u32 = root.allocate_slots(&tree.volume, 2).expect("slots");
    tree.place(root, first_slot, &slots).expect("place");
    let created: NodeIndex = tree
        .create(ROOT, "Long File Name.txt", false)
        .expect("create");
    assert_eq!(tree.lookup("LONGFI~2.TXT"), Ok(created), "long name taken");
    assert_eq!(tree.open(ROOT), Err(Fat32Error::NotAFile), "directory");

    // A file whose chain loops, a directory whose chain is broken after its first cluster, and a
    // directory without a `..` entry.
    let file: NodeIndex = tree.create(ROOT, "file", false).expect("create");
    assert_eq!(tree.write_at(file, 0, &[1; 1024], &mut Cursor::default()), Ok(1024));
    let (broken, moved, a): (NodeIndex, NodeIndex, NodeIndex) = (
        tree.create(ROOT, "broken", true).expect("create"),
        tree.create(ROOT, "moved", true).expect("create"),
        tree.create(ROOT, "a", true).expect("create"),
    );
    let fat_type = tree.volume.boot().fat_type();
    let first = |node: NodeIndex| tree.entry(node).expect("entry").first_cluster(fat_type);
    let (raw, boot) = (tree.volume.image(), tree.volume.boot());
    write_entry(raw, boot, first(file), ClusterEntry::Next(first(file))).expect("loop");
    write_entry(raw, boot, first(broken), ClusterEntry::Next(boot.max_cluster())).expect("cut");
    let at: usize = boot.cluster_offset(first(moved)).expect("offset") + ENTRY_SIZE;
    raw.write(at, &[0xE5; ENTRY_SIZE]).expect("remove `..`");
    let free: u32 = tree.volume.free_clusters().expect("free clusters");
    assert_eq!(tree.unlink(ROOT, "file"), Err(Fat32Error::IoError), "looping chain");
    assert_eq!(tree.rmdir(ROOT, "broken"), Err(Fat32Error::IoError), "broken chain");
    assert_eq!(tree.rename(ROOT, "moved", a, "moved"), Err(Fat32Error::IoError), "no `..`");
    for path in ["file", "broken", "moved"] {
        tree.lookup(path).expect("kept");
    }
    assert_eq!(tree.lookup("a/moved"), Err(Fat32Error::NotFound), "not moved");
    assert_eq!(tree.volume.free_clusters(), Ok(free), "no cluster freed");

    let full: Option<Fat32Error> =
        (0..1000).find_map(|index: u32| tree.create(ROOT, &format!("F{index}"), false).err());
    assert_eq!(full, Some(Fat32Error::NoSpace), "full directory");
    assert_eq!(tree.rename(ROOT, "file", ROOT, "file"), Ok(()), "rename in a full directory");
    let renamed: NodeIndex = tree.lookup("F0").expect("lookup");
    tree.rename(ROOT, "F0", ROOT, "G0")
        .expect("rename to another name in a full directory");
    assert_eq!(tree.lookup("G0"), Ok(renamed), "the node follows the entry");
    tree.rename(ROOT, "Long File Name.txt", ROOT, "short")
        .expect("rename to a shorter name in a full directory");
    tree.lookup("short").expect("renamed entry");
}

/// Tests that a creation and a move that find the volume full change nothing.
#[test]
fn fails_whole_on_a_full_volume() {
    let mut image: Vec<u8> = image(FatType::Fat12);
    let tree: Tree = tree(&mut image);
    // The dot entries and 14 files fill the cluster of 16 slots of the directory.
    let directory: NodeIndex = tree.create(ROOT, "dir", true).expect("create directory");
    for index in 0..14 {
        tree.create(directory, &format!("F{index}"), false)
            .expect("create");
    }
    tree.create(ROOT, "x", false).expect("create");
    while tree.volume.free_clusters().expect("free clusters") > 1 {
        tree.volume.allocate(None).expect("allocate");
    }
    assert_eq!(tree.create(directory, "sub", true), Err(Fat32Error::NoSpace), "directory");
    let long: String = "y".repeat(255);
    assert_eq!(tree.rename(ROOT, "x", directory, &long), Err(Fat32Error::NoSpace), "21 slots");
    assert_eq!(tree.volume.free_clusters(), Ok(1), "no cluster taken");
    tree.lookup("x").expect("kept");
}

/// Tests that a directory whose chain loops takes no new entry, by creation or by rename, so that
/// the entries that it holds are not overwritten.
#[test]
fn keeps_looping_directories_unchanged() {
    let mut image: Vec<u8> = image(FatType::Fat12);
    let tree: Tree = tree(&mut image);
    let directory: NodeIndex = tree.create(ROOT, "dir", true).expect("create directory");
    tree.create(directory, "kept", false).expect("create");
    tree.create(ROOT, "x", false).expect("create");
    let first: u32 = tree
        .entry(directory)
        .expect("entry")
        .first_cluster(tree.volume.boot().fat_type());
    let (raw, boot) = (tree.volume.image(), tree.volume.boot());
    write_entry(raw, boot, first, ClusterEntry::Next(first)).expect("loop");
    let at: usize = boot.cluster_offset(first).expect("offset");
    let before: [u8; 512] = raw.read_array(at).expect("cluster");
    let long: String = "y".repeat(255);
    assert_eq!(tree.create(directory, &long, false), Err(Fat32Error::IoError), "create");
    assert_eq!(tree.rename(ROOT, "x", directory, &long), Err(Fat32Error::IoError), "rename");
    assert_eq!(raw.read_array::<512>(at), Ok(before), "entries kept");
    tree.lookup("x").expect("kept");
}

/// Tests that an entry without long entries, created or renamed in place, does not take the long
/// name of the long entries right before its slot that other implementations left without theirs.
#[test]
fn ignores_orphan_long_entries() {
    let mut image: Vec<u8> = image(FatType::Fat12);
    let tree: Tree = tree(&mut image);
    let root: Directory = Directory::root(&tree.volume);
    let slot: u32 = root.allocate_slots(&tree.volume, 1).expect("slot");
    let orphan = |long: &str, short: &[u8; NAME_LEN]| {
        let units: Vec<u16> = long.encode_utf16().collect();
        let slots: Vec<[u8; ENTRY_SIZE]> = long_entries(&units, checksum(short))
            .map(|entry| entry.encode())
            .collect();
        root.write_slots(&tree.volume, slot, &slots)
            .expect("orphan");
    };
    orphan("GHOST.TXT", b"B       TXT");
    tree.create(ROOT, "B.TXT", false).expect("create");
    assert_eq!(tree.lookup("GHOST.TXT"), Err(Fat32Error::NotFound), "created");
    orphan("PHANTOM.TXT", b"C       TXT");
    tree.rename(ROOT, "B.TXT", ROOT, "C.TXT").expect("rename");
    let names: Vec<(String, String)> = reread_list(&mut image, "");
    assert_eq!(names, pairs(&[("C.TXT", "C.TXT")]), "renamed in place");
}

/// Time that the tests give to directories before they change them: 2024-01-01T00:00:04Z.
const OLD: i64 = 1_704_067_204;

/// A change that a test makes to a tree.
type Change<'a> = &'a dyn Fn() -> Result<(), Fat32Error>;

/// Sets when directories were last modified to [`OLD`].
fn age(tree: &Tree, directories: &[NodeIndex]) {
    for &directory in directories {
        tree.set_times(directory, None, Some(OLD))
            .expect("set times");
    }
}

/// Returns when a directory was last modified, as its node keeps it, and checks that its entry in
/// the image, which the root directory does not have, holds the same.
fn modified(tree: &Tree, directory: NodeIndex) -> i64 {
    let node: Node = tree
        .nodes()
        .and_then(|nodes| nodes.get(directory).cloned())
        .expect("node");
    if let Some(location) = node.location {
        let stored: [u8; ENTRY_SIZE] = tree.volume.image().read_array(location).expect("entry");
        assert_eq!(stored, node.entry.encode(), "entry of the directory in the image");
    }
    node.entry.modified.to_unix()
}

/// Tests that creating, removing and renaming an entry stamps the directories that it changes, both
/// of them if the entry moves, and no other, and that renaming an entry to the name that it has
/// stamps none.
#[test]
fn stamps_the_directories_whose_entries_change() {
    for fat_type in [FatType::Fat12, FatType::Fat16, FatType::Fat32] {
        let mut image: Vec<u8> = image(fat_type);
        let tree: Tree = tree(&mut image);
        let a: NodeIndex = tree.create(ROOT, "a", true).expect("create");
        let b: NodeIndex = tree.create(a, "b", true).expect("create");
        let unlink_open = || {
            tree.open(tree.lookup("x")?)
                .and_then(|()| tree.unlink(ROOT, "x"))
        };
        // Each change, and when it leaves the root, `a` and `a/b` last modified.
        let changes: [(&str, Change<'_>, [i64; 3]); 11] = [
            ("create a file", &|| tree.create(a, "file", false).map(|_| ()), [OLD, NOW, OLD]),
            ("create a directory", &|| tree.create(b, "dir", true).map(|_| ()), [OLD, OLD, NOW]),
            ("create in the root", &|| tree.create(ROOT, "x", false).map(|_| ()), [NOW, OLD, OLD]),
            ("rename", &|| tree.rename(a, "file", a, "a long name"), [OLD, NOW, OLD]),
            ("spell anew", &|| tree.rename(a, "a long name", a, "A Long Name"), [OLD, NOW, OLD]),
            ("keep the name", &|| tree.rename(a, "A Long Name", a, "A Long Name"), [OLD; 3]),
            ("move a file", &|| tree.rename(a, "A Long Name", b, "file"), [OLD, NOW, NOW]),
            ("move a directory", &|| tree.rename(b, "dir", ROOT, "dir"), [NOW, OLD, NOW]),
            ("remove a file", &|| tree.unlink(b, "file"), [OLD, OLD, NOW]),
            ("remove an open file", &unlink_open, [NOW, OLD, OLD]),
            ("remove a directory", &|| tree.rmdir(ROOT, "dir"), [NOW, OLD, OLD]),
        ];
        for (what, change, expected) in changes {
            age(&tree, &[ROOT, a, b]);
            change().expect(what);
            let times: [i64; 3] = [ROOT, a, b].map(|directory| modified(&tree, directory));
            assert_eq!(times, expected, "{what} on {fat_type:?}");
        }
    }
}

/// Tests that a directory that moved is stamped at its new entry, and not where its old one was,
/// which the entry of another file takes, also when the directory grows.
#[test]
fn stamps_moved_directories_at_their_new_entries() {
    let mut image: Vec<u8> = image(FatType::Fat16);
    let tree: Tree = tree(&mut image);
    let (a, b): (NodeIndex, NodeIndex) =
        (tree.create(ROOT, "a", true).expect("a"), tree.create(ROOT, "b", true).expect("b"));
    let directory: NodeIndex = tree.create(a, "dir", true).expect("create directory");
    let location = |node: NodeIndex| {
        tree.nodes()
            .expect("nodes")
            .get(node)
            .expect("node")
            .location
    };
    let left: Option<usize> = location(directory);
    tree.rename(a, "dir", b, "moved").expect("move directory");
    let file: NodeIndex = tree.create(a, "file", false).expect("create");
    assert_eq!(location(file), left, "the file takes the place that the directory left");

    age(&tree, &[directory, file]);
    // The dot entries and 14 files fill the cluster of 16 slots of the directory, which then grows.
    for index in 0..20 {
        tree.create(directory, &format!("F{index}"), false)
            .expect("create");
    }
    drop(tree);
    let tree: Tree = self::tree(&mut image);
    let (directory, file): (NodeIndex, NodeIndex) =
        (tree.lookup("b/moved").expect("directory"), tree.lookup("a/file").expect("file"));
    assert_eq!([directory, file].map(|node| modified(&tree, node)), [NOW, OLD]);
    assert_eq!(tree.read_dir(directory).map(|listing| listing.len()), Ok(20), "entries");
}

/// Tests that a change that fails, as each does on a read-only volume, stamps no directory.
#[test]
fn failed_changes_stamp_no_directory() {
    let mut image: Vec<u8> = image(FatType::Fat12);
    let tree: Tree = tree(&mut image);
    let a: NodeIndex = tree.create(ROOT, "a", true).expect("create");
    let b: NodeIndex = tree.create(a, "b", true).expect("create");
    tree.create(ROOT, "x", false).expect("create");
    // The dot entries and 14 files fill the cluster of 16 slots of `a/b`, which then cannot grow.
    for index in 0..14 {
        tree.create(b, &format!("F{index}"), false).expect("create");
    }
    while tree.volume.free_clusters().expect("free clusters") > 0 {
        tree.volume.allocate(None).expect("allocate");
    }
    let changes: [(Change<'_>, Fat32Error); 9] = [
        (&|| tree.create(a, "b", false).map(|_| ()), Fat32Error::AlreadyExists),
        (&|| tree.create(b, "new", false).map(|_| ()), Fat32Error::NoSpace),
        (&|| tree.create(ROOT, "new", true).map(|_| ()), Fat32Error::NoSpace),
        (&|| tree.unlink(a, "missing"), Fat32Error::NotFound),
        (&|| tree.unlink(a, "b"), Fat32Error::NotAFile),
        (&|| tree.rmdir(a, "b"), Fat32Error::NotEmpty),
        (&|| tree.rename(ROOT, "x", a, "b"), Fat32Error::AlreadyExists),
        (&|| tree.rename(ROOT, "x", b, "x"), Fat32Error::NoSpace),
        (&|| tree.rename(ROOT, "a", b, "a"), Fat32Error::InvalidArgument),
    ];
    for (change, error) in changes {
        age(&tree, &[ROOT, a, b]);
        assert_eq!(change(), Err(error));
        let times: [i64; 3] = [ROOT, a, b].map(|directory| modified(&tree, directory));
        assert_eq!(times, [OLD; 3], "{error:?}");
    }
    drop(tree);

    // SAFETY: The image outlives the tree.
    let view: Image =
        unsafe { Image::new(image.as_mut_ptr(), image.len(), false) }.expect("read-only image");
    let tree: Tree = Tree::new(Volume::new(view).expect("volume"), || NOW);
    let (a, b): (NodeIndex, NodeIndex) =
        (tree.lookup("a").expect("a"), tree.lookup("a/b").expect("b"));
    assert_eq!(tree.create(a, "new", false), Err(Fat32Error::ReadOnly));
    assert_eq!(tree.rename(b, "F0", a, "F0"), Err(Fat32Error::ReadOnly));
    assert_eq!([a, b].map(|directory| modified(&tree, directory)), [OLD; 2], "read-only volume");
}

/// Tests that a change stands, and succeeds, even if the time of its directory cannot be written to
/// the image, and that the node of the directory keeps the time.
#[test]
fn changes_stand_if_their_time_cannot_be_written() {
    let mut image: Vec<u8> = image(FatType::Fat12);
    let tree: Tree = tree(&mut image);
    let directory: NodeIndex = tree.create(ROOT, "dir", true).expect("create directory");
    age(&tree, &[directory]);
    // Nothing can be written past the end of the image.
    let end: usize = tree.volume.image().len();
    tree.nodes()
        .and_then(|mut nodes| nodes.relocate(directory, Some(end)))
        .expect("relocate");
    assert_eq!(tree.set_times(directory, None, Some(OLD)), Err(Fat32Error::IoError));

    tree.create(directory, "file", false).expect("create");
    assert_eq!(tree.stat(directory).map(|stat| stat.modified), Ok(NOW), "time of the change");
    tree.rename(directory, "file", ROOT, "file").expect("move");
    tree.rename(ROOT, "file", directory, "back")
        .expect("move back");
    tree.unlink(directory, "back").expect("unlink");
    tree.create(directory, "sub", true)
        .expect("create directory");
    tree.rmdir(directory, "sub").expect("rmdir");
    assert_eq!(tree.read_dir(directory).map(|listing| listing.len()), Ok(0), "changes made");
}
