// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::{
    DirEntry,
    Ext4,
    FileType,
    Inode,
    BLOCK_MAP_SIZE,
    EXTENTS_FL,
    EXTENT_MAGIC,
    ROOT_INODE,
};
use std::{
    fs::File,
    io::{
        Cursor,
        Read,
        Seek,
        SeekFrom,
        Write,
    },
    path::{
        Path,
        PathBuf,
    },
};

/// Size of the blocks of the file systems that the tests build.
const BLOCK_SIZE: usize = 1024;

/// Mode of a regular file.
const FILE_MODE: u16 = 0o100644;

/// Returns the file of the layer `name` of the test image, which `tests/fixtures/lcow/generate.sh`
/// converts with tar2ext4, as the `windows-lcow` snapshotter of containerd does.
pub(crate) fn layer_file(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/lcow")
        .join(name)
        .join("layer.vhd")
}

/// Returns the `size` bytes of a file of the test image, as `pattern()` of `gen.go` does.
pub(crate) fn pattern(size: usize) -> Vec<u8> {
    (0..size)
        .map(|i: usize| u8::try_from(i % 251).expect("not a byte"))
        .collect()
}

/// Opens the layer `name` of the test image.
fn open(name: &str) -> Ext4<File> {
    let file: File = File::open(layer_file(name)).expect("failed to open the layer");
    Ext4::new(file).expect("failed to read the layer")
}

/// Returns the inode at `path` of `fs`, if any.
fn lookup<R: Read + Seek>(fs: &mut Ext4<R>, path: &str) -> Option<Inode> {
    let mut inode: Inode = fs.inode(ROOT_INODE).expect("failed to read the root");
    for name in path.split('/').filter(|name: &&str| !name.is_empty()) {
        let entries: Vec<DirEntry> = fs.read_dir(&inode).expect("failed to read a directory");
        let entry: DirEntry = entries
            .into_iter()
            .find(|entry: &DirEntry| entry.name == name.as_bytes())?;
        inode = fs.inode(entry.inode).expect("failed to read an inode");
    }
    Some(inode)
}

/// Returns the contents of the file of `inode`, which `copy_file()` writes over other contents.
fn read<R: Read + Seek>(fs: &mut Ext4<R>, inode: &Inode) -> anyhow::Result<Vec<u8>> {
    let mut output: File = tempfile::tempfile()?;
    output.write_all(&[0xEE; 4 * BLOCK_SIZE])?;
    fs.copy_file(inode, &mut output)?;
    let mut contents: Vec<u8> = Vec::new();
    output.seek(SeekFrom::Start(0))?;
    output.read_to_end(&mut contents)?;
    Ok(contents)
}

/// Returns a file system with blocks of [`BLOCK_SIZE`] bytes that `image` holds, without the inode
/// table and the block group descriptors that `Ext4::new()` reads: the tests build their inodes.
fn image(image: Vec<u8>) -> Ext4<Cursor<Vec<u8>>> {
    Ext4 {
        size: u64::try_from(image.len()).expect("image too large"),
        source: Cursor::new(image),
        block_size: u64::try_from(BLOCK_SIZE).expect("block too large"),
        inodes_count: 0,
        inodes_per_group: 1,
        inode_size: 128,
        descriptors: 2048,
    }
}

/// Returns an extent tree node of depth `depth` that holds `entries`.
fn extent_node(depth: u16, entries: &[[u8; 12]]) -> Vec<u8> {
    let count: u16 = u16::try_from(entries.len()).expect("too many entries");
    let mut node: Vec<u8> = [EXTENT_MAGIC, count, 4, depth, 0, 0]
        .iter()
        .flat_map(|field: &u16| field.to_le_bytes())
        .collect();
    node.extend(entries.iter().flatten());
    node
}

/// Returns an entry of an extent tree node for the blocks of a file from `logical`: an index entry
/// whose child node is the block `target` of the file system if `length` is `None`, or else a leaf
/// entry that maps `length` blocks to the blocks from `target` (an uninitialized extent if `length`
/// exceeds 32768).
fn extent(logical: u32, length: Option<u16>, target: u32) -> [u8; 12] {
    let mut entry: [u8; 12] = [0; 12];
    entry[0..4].copy_from_slice(&logical.to_le_bytes());
    match length {
        None => entry[4..8].copy_from_slice(&target.to_le_bytes()),
        Some(length) => {
            entry[4..6].copy_from_slice(&length.to_le_bytes());
            entry[8..12].copy_from_slice(&target.to_le_bytes());
        },
    }
    entry
}

/// Returns an inode of `mode` and `size`, whose extent tree has the root node `root`.
fn inode(mode: u16, size: usize, root: &[u8]) -> Inode {
    let mut block: [u8; BLOCK_MAP_SIZE] = [0; BLOCK_MAP_SIZE];
    block[..root.len()].copy_from_slice(root);
    Inode {
        mode,
        size: u64::try_from(size).expect("size too large"),
        flags: EXTENTS_FL,
        block,
        xattr_block: 0,
        xattrs: Vec::new(),
    }
}

/// The reader reads the files and directories of a layer that tar2ext4 converts, including a file
/// and a directory that span several blocks.
#[test]
fn reads_files_and_directories_of_tar2ext4_layer() {
    let mut fs: Ext4<File> = open("layer0");
    let app: Inode = lookup(&mut fs, "/initrd/app.elf").expect("no /initrd/app.elf");
    assert_eq!(app.file_type(), FileType::Regular);
    assert_eq!(read(&mut fs, &app).expect("failed to read app.elf"), b"app v0");
    let libc: Inode = lookup(&mut fs, "/ramfs/lib/libc.so").expect("no /ramfs/lib/libc.so");
    assert_eq!(read(&mut fs, &libc).expect("failed to read libc.so"), pattern(3 * 4096 + 100));

    let many: Inode = lookup(&mut fs, "/ramfs/many").expect("no /ramfs/many");
    assert_eq!(many.file_type(), FileType::Directory);
    assert!(many.size > 4096, "the directory fits in a block");
    let mut names: Vec<String> = fs
        .read_dir(&many)
        .expect("failed to read the directory")
        .iter()
        .map(|entry: &DirEntry| String::from_utf8_lossy(&entry.name).into_owned())
        .collect();
    names.sort();
    let expected: Vec<String> = (0..100)
        .map(|i: u32| format!("entry-with-a-reasonably-long-name-{i:03}"))
        .collect();
    assert_eq!(names, expected);
}

/// The reader tells a whiteout of tar2ext4, a character device 0/0, from another device, and finds
/// the extended attribute that makes a directory opaque, which tar2ext4 writes in the inode, or in
/// a block if the inode lacks space for it.
#[test]
fn reads_overlayfs_markers() {
    let mut fs: Ext4<File> = open("layer2");
    for path in ["/initrd/tool.elf", "/ramfs/gone"] {
        let whiteout: Inode = lookup(&mut fs, path).expect("no whiteout");
        assert!(whiteout.is_whiteout(), "{path} is not a whiteout");
    }
    let device: Inode = lookup(&mut fs, "/ramfs/dev/null").expect("no /ramfs/dev/null");
    assert_eq!(device.file_type(), FileType::CharDevice);
    assert!(!device.is_whiteout(), "device 1/3 taken as a whiteout");
    let file: Inode = lookup(&mut fs, "/ramfs/data/config.txt").expect("no config.txt");
    assert!(!file.is_whiteout(), "regular file taken as a whiteout");

    let mut fs: Ext4<File> = open("layer1");
    let cache: Inode = lookup(&mut fs, "/ramfs/cache").expect("no /ramfs/cache");
    assert_eq!(cache.xattr_block, 0, "the marker of /ramfs/cache is not in its inode");
    assert!(fs.is_opaque(&cache).expect("failed to read /ramfs/cache"));
    let opt: Inode = lookup(&mut fs, "/ramfs/opt").expect("no /ramfs/opt");
    assert_ne!(opt.xattr_block, 0, "the marker of /ramfs/opt is not in a block");
    assert!(fs.is_opaque(&opt).expect("failed to read /ramfs/opt"));
    let data: Inode = lookup(&mut fs, "/ramfs/data").expect("no /ramfs/data");
    assert!(!fs.is_opaque(&data).expect("failed to read /ramfs/data"));
}

/// The reader follows the index nodes of an extent tree, which tar2ext4 writes only for files
/// larger than 512 MiB, and reads holes and uninitialized extents (of decoded length) as zeros,
/// also into a file that held other contents.
#[test]
fn reads_extent_tree_with_index_node() {
    let mut blocks: Vec<u8> = vec![0; 6 * BLOCK_SIZE];
    let leaves: Vec<u8> = extent_node(0, &[extent(0, Some(32769), 5), extent(2, Some(1), 4)]);
    blocks[2 * BLOCK_SIZE..][..leaves.len()].copy_from_slice(&leaves);
    blocks[4 * BLOCK_SIZE..5 * BLOCK_SIZE].fill(0xAA);
    blocks[5 * BLOCK_SIZE..].fill(0xBB);
    let mut fs: Ext4<Cursor<Vec<u8>>> = image(blocks);

    // Block 0 of the file is in an uninitialized extent, block 1 is a hole, and block 2 is data.
    let size: usize = 2 * BLOCK_SIZE + 500;
    let file: Inode = inode(FILE_MODE, size, &extent_node(1, &[extent(0, None, 2)]));
    let mut expected: Vec<u8> = vec![0; 2 * BLOCK_SIZE];
    expected.resize(size, 0xAA);
    assert_eq!(read(&mut fs, &file).expect("failed to read the file"), expected);
}

/// The reader rejects an extent tree whose depth does not decrease, that points beyond the end of
/// the file system, whose index entries name the same node, or whose extents are empty, overlap
/// (even if uninitialized) or lie outside of the keys of their index entry, a directory entry that
/// would not advance through its block, and an inode whose extra fields would end beyond it.
#[test]
fn rejects_corrupt_extent_trees_directories_and_inodes() {
    let mut blocks: Vec<u8> = vec![0; 5 * BLOCK_SIZE];
    // An empty leaf, which only one index entry may name.
    blocks[..12].copy_from_slice(&extent_node(0, &[]));
    let leaf: Vec<u8> = extent_node(0, &[extent(0, Some(1), 3)]);
    blocks[BLOCK_SIZE..][..leaf.len()].copy_from_slice(&leaf);
    let looping: Vec<u8> = extent_node(1, &[extent(0, None, 2)]);
    blocks[2 * BLOCK_SIZE..][..looping.len()].copy_from_slice(&looping);
    // An entry of the inode 12, named "a", whose length is 0.
    blocks[3 * BLOCK_SIZE..][..9].copy_from_slice(&[12, 0, 0, 0, 0, 0, 1, 1, b'a']);
    blocks[4 * BLOCK_SIZE..][..24].copy_from_slice(&extent_node(0, &[extent(1, Some(1), 3)]));
    // The inode 1, at the start of the inode table (the block 0), with 65535 bytes of extra fields.
    blocks[128..130].copy_from_slice(&[0xFF, 0xFF]);
    let mut fs: Ext4<Cursor<Vec<u8>>> = image(blocks);
    (fs.inodes_count, fs.inode_size) = (1, 256);

    for (root, message) in [
        (looping, "extent tree depth"),
        (extent_node(0, &[extent(0, Some(1), 9)]), "read beyond its end"),
        (extent_node(1, &[extent(0, None, 0), extent(1, None, 0)]), "named twice"),
        (extent_node(0, &[extent(0, Some(2), 2), extent(1, Some(1), 3)]), "overlapping"),
        (extent_node(0, &[extent(0, Some(0), 1), extent(0, Some(0), 1)]), "empty extent"),
        (extent_node(0, &[extent(0, Some(32769), 1), extent(0, Some(1), 1)]), "overlapping"),
        (extent_node(0, &[extent(0, Some(1), 1), extent(0, Some(32769), 1)]), "overlapping"),
        // Index keys out of order with the extents of their children, which a lookup would miss.
        (extent_node(1, &[extent(0, None, 1), extent(2, None, 4)]), "overlapping"),
        (extent_node(1, &[extent(0, None, 1), extent(0, None, 4)]), "overlapping"),
    ] {
        let file: Inode = inode(FILE_MODE, 2 * BLOCK_SIZE, &root);
        let error: anyhow::Error = read(&mut fs, &file).expect_err("read a corrupt extent tree");
        assert!(error.to_string().contains(message), "unexpected error: {error:#}");
    }
    let directory: Inode = inode(0o040755, BLOCK_SIZE, &leaf);
    let error: anyhow::Error = fs
        .read_dir(&directory)
        .expect_err("read a corrupt directory");
    assert!(error.to_string().contains("corrupt ext4 directory entry"), "{error:#}");
    let error: anyhow::Error = fs.inode(1).expect_err("read a corrupt inode");
    assert!(error.to_string().contains("corrupt ext4 inode 1"), "{error:#}");
}

/// The reader rejects what is not an ext4 file system, and an ext4 file system that needs a feature
/// that it lacks, such as a journal to replay.
#[test]
fn rejects_unsupported_file_systems() {
    let layer: Vec<u8> = std::fs::read(layer_file("layer0")).expect("failed to read the layer");
    // The magic number of the superblock, and the incompatible feature `recover`.
    for (offset, value, message) in [
        (1024 + 56, 0, "not an ext4 file system"),
        (1024 + 96, 0x46, "unsupported ext4 features (incompatible: 0x4)"),
    ] {
        let mut image: Vec<u8> = layer.clone();
        image[offset] = value;
        let error: anyhow::Error = Ext4::new(Cursor::new(image))
            .err()
            .expect("opened an unsupported file system");
        assert!(error.to_string().contains(message), "unexpected error: {error:#}");
    }
}
