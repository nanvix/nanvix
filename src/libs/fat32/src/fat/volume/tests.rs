// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use crate::fat::{
    boot_sector::{
        FatType,
        RootDirectory,
    },
    format::FormatOptions,
    node::ROOT,
    test_images::formatted,
    tree::{
        Cursor,
        Tree,
    },
};
use ::std::{
    vec,
    vec::Vec,
};

/// One kibibyte.
const KIB: usize = 1024;

/// Size of the clusters of the test volumes.
const CLUSTER: usize = 512;

/// Formats a volume of a variant.
fn image(fat_type: FatType) -> Vec<u8> {
    let len: usize = match fat_type {
        FatType::Fat12 => 256 * KIB,
        FatType::Fat16 => 4096 * KIB,
        FatType::Fat32 => 40960 * KIB,
    };
    let options: FormatOptions = FormatOptions {
        fat_type: Some(fat_type),
        bytes_per_cluster: Some(CLUSTER as u32),
        ..FormatOptions::default()
    };
    formatted(len, options)
}

/// Formats a volume of each variant.
fn images() -> [Vec<u8>; 3] {
    [FatType::Fat12, FatType::Fat16, FatType::Fat32].map(image)
}

/// Opens the volume of an image.
fn open(image: &mut [u8], writable: bool) -> Volume {
    // SAFETY: The image outlives the volume in every test.
    let image: Image =
        unsafe { Image::new(image.as_mut_ptr(), image.len(), writable) }.expect("image");
    Volume::new(image).expect("volume")
}

/// Returns the offset of a cluster.
fn offset(volume: &Volume, cluster: u32) -> u64 {
    volume
        .boot()
        .cluster_offset(cluster)
        .expect("cluster offset") as u64
}

/// Returns the number of free clusters that the FS Information Sector of a FAT32 volume holds.
fn fs_info_free_clusters(volume: &Volume) -> Option<u32> {
    let offset: usize = volume.boot().fs_info_offset()?;
    volume.image().read_u32(offset + fs_info::FREE_COUNT).ok()
}

/// Returns the offset of the short entry of a file of the root directory of a fresh volume.
fn short_entry(volume: &Volume, name: &[u8; 11]) -> usize {
    let start: usize = match volume.boot().root() {
        RootDirectory::Region { offset, .. } => offset,
        RootDirectory::Chain { first_cluster } => offset(volume, first_cluster) as usize,
    };
    (start..)
        .step_by(32)
        .find(|&entry: &usize| volume.image().read_array::<11>(entry).expect("entry") == *name)
        .expect("short entry")
}

/// Tests that two files that grow by turns get the chains that rust-fatfs gave them, which are
/// read back, and that the free clusters are those that rust-fatfs counted.
#[test]
fn chains_and_free_clusters_match_rust_fatfs() {
    // The offsets of the clusters of the two files, and the free clusters, that rust-fatfs gave
    // and counted when the files grew by turns, by a cluster at a time.
    let expected: [([u64; 3], [u64; 3], u32); 3] = [
        ([18944, 19968, 20992], [19456, 20480, 21504], 469),
        ([49664, 50688, 51712], [50176, 51200, 52224], 8089),
        ([650752, 651776, 652800], [651264, 652288, 653312], 80643),
    ];
    for (mut image, (a, b, free)) in images().into_iter().zip(expected) {
        let volume: Volume = open(&mut image, true);
        let fat_type: FatType = volume.boot().fat_type();
        let mut chains: [Vec<u32>; 2] = [Vec::new(), Vec::new()];
        for _ in 0..3 {
            for chain in &mut chains {
                let cluster: u32 = volume.allocate(chain.last().copied()).expect("allocate");
                chain.push(cluster);
            }
        }
        for (chain, clusters) in chains.iter().zip([a, b]) {
            let read: Vec<u64> = volume
                .chain(chain[0])
                .map(|cluster: Result<u32, Fat32Error>| offset(&volume, cluster.expect("chain")))
                .collect();
            assert_eq!(read, clusters, "chain of {fat_type:?}");
        }
        assert_eq!(volume.free_clusters(), Ok(free), "free clusters of {fat_type:?}");
        let reopened: Volume = open(&mut image, false);
        assert_eq!(reopened.free_clusters(), Ok(free), "free clusters of {fat_type:?}, counted");
    }
}

/// Tests that a file reads the chains that the allocator writes, and that the FS Information
/// Sector of FAT32 holds the number of free clusters.
#[test]
fn files_read_the_chains_of_the_allocator() {
    for mut image in images() {
        let tree: Tree = Tree::new(open(&mut image, true), || 0);
        tree.create(ROOT, "A.TXT", false).expect("create");
        drop(tree);
        let volume: Volume = open(&mut image, true);
        let fat_type: FatType = volume.boot().fat_type();

        // The third cluster cannot follow the second one, which the cluster of another chain does.
        let first: u32 = volume.allocate(None).expect("first cluster");
        let second: u32 = volume.allocate(Some(first)).expect("second cluster");
        let other: u32 = volume.allocate(None).expect("other chain");
        let third: u32 = volume.allocate(Some(second)).expect("third cluster");
        assert_eq!([second, other], [first + 1, second + 1], "contiguous clusters of {fat_type:?}");
        assert_eq!(third, other + 1, "cluster after the other chain of {fat_type:?}");
        let mut data: Vec<u8> = Vec::new();
        for (index, cluster) in [first, second, third].into_iter().enumerate() {
            let fill: u8 = u8::try_from(index).expect("index") + 1;
            let at: usize = offset(&volume, cluster) as usize;
            volume.image().fill(at, CLUSTER, fill).expect("fill");
            data.extend_from_slice(&[fill; CLUSTER]);
        }
        let entry: usize = short_entry(&volume, b"A       TXT");
        let raw: &Image = volume.image();
        raw.write_u16(entry + 20, u16::try_from(first >> 16).expect("high"))
            .expect("high");
        raw.write_u16(entry + 26, u16::try_from(first & 0xFFFF).expect("low"))
            .expect("low");
        raw.write_u32(entry + 28, u32::try_from(data.len()).expect("size"))
            .expect("size");
        let free: u32 = volume.free_clusters().expect("free clusters");
        let expected: Option<u32> = (fat_type == FatType::Fat32).then_some(free);
        assert_eq!(fs_info_free_clusters(&volume), expected, "FS Information of {fat_type:?}");

        let tree: Tree = Tree::new(open(&mut image, false), || 0);
        let file = tree.lookup("A.TXT").expect("lookup");
        let mut read: Vec<u8> = vec![0; data.len()];
        assert_eq!(tree.read_at(file, 0, &mut read, &mut Cursor::default()), Ok(data.len()));
        assert!(read == data, "data of {fat_type:?}");
        assert_eq!(tree.volume().free_clusters(), Ok(free), "free clusters of {fat_type:?}");
    }
}
/// Tests that the allocator allocates every free cluster but bad ones, then fails, and that the
/// clusters that it frees can be allocated again.
#[test]
fn allocates_every_free_cluster() {
    let mut image: Vec<u8> = image(FatType::Fat12);
    let volume: Volume = open(&mut image, true);
    table::write_entry(volume.image(), volume.boot(), FIRST_CLUSTER, ClusterEntry::Bad)
        .expect("bad");
    let free: u32 = volume.free_clusters().expect("free clusters");
    assert_eq!(free, volume.boot().cluster_count() - 1, "the bad cluster is not free");

    let first: u32 = volume.allocate(None).expect("first cluster");
    let mut last: u32 = first;
    for _ in 1..free {
        last = volume.allocate(Some(last)).expect("allocate");
    }
    assert_eq!(volume.free_clusters(), Ok(0));
    assert_eq!(volume.allocate(None), Err(Fat32Error::NoSpace), "full volume");
    let chain: Vec<u32> = volume
        .chain(first)
        .collect::<Result<_, _>>()
        .expect("chain");
    assert_eq!(chain.len(), free as usize);
    assert!(!chain.contains(&FIRST_CLUSTER), "bad cluster allocated");

    volume.free_chain(first).expect("free chain");
    assert_eq!(volume.free_clusters(), Ok(free));
    assert_eq!(open(&mut image, false).free_clusters(), Ok(free), "counted again");
}

/// Tests that FAT12 packs the entries of a pair of clusters in three bytes, in every allocation
/// table, and that entries that are not valid are rejected.
#[test]
fn packs_fat12_entries() {
    let mut image: Vec<u8> = image(FatType::Fat12);
    let volume: Volume = open(&mut image, true);
    let write = |cluster: u32, entry: ClusterEntry| -> Result<(), Fat32Error> {
        table::write_entry(volume.image(), volume.boot(), cluster, entry)
    };
    write(2, ClusterEntry::Next(5)).expect("entry 2");
    write(3, ClusterEntry::End).expect("entry 3");
    assert_eq!(
        [volume.entry(2), volume.entry(3)],
        [Ok(ClusterEntry::Next(5)), Ok(ClusterEntry::End)]
    );
    for fat in volume.boot().written_fat_offsets() {
        let bytes: [u8; 6] = volume.image().read_array(fat).expect("entries");
        assert_eq!(bytes, [0xF8, 0xFF, 0xFF, 0x05, 0xF0, 0xFF], "table at {fat}");
    }

    let max: u32 = volume.boot().max_cluster();
    assert_eq!(write(2, ClusterEntry::Next(max + 1)), Err(Fat32Error::InvalidArgument));
    assert_eq!(write(2, ClusterEntry::Invalid), Err(Fat32Error::InvalidArgument));
    assert_eq!(write(max + 1, ClusterEntry::End), Err(Fat32Error::IoError));
    assert_eq!(volume.entry(1), Err(Fat32Error::IoError), "reserved entry");
}

/// Tests that a chain is extended at its end only, and that a failed extension allocates nothing.
#[test]
fn extends_chains_at_their_end_only() {
    let mut image: Vec<u8> = image(FatType::Fat12);
    let volume: Volume = open(&mut image, true);
    let first: u32 = volume.allocate(None).expect("first cluster");
    let second: u32 = volume.allocate(Some(first)).expect("second cluster");
    let free: u32 = volume.free_clusters().expect("free clusters");
    assert_eq!(volume.allocate(Some(1)), Err(Fat32Error::IoError), "reserved cluster");
    assert_eq!(volume.allocate(Some(first)), Err(Fat32Error::InvalidArgument), "inner cluster");
    assert_eq!(volume.allocate(Some(second + 1)), Err(Fat32Error::InvalidArgument), "free cluster");
    assert_eq!(volume.chain(first).collect::<Result<Vec<u32>, _>>(), Ok(vec![first, second]));
    assert_eq!(open(&mut image, false).free_clusters(), Ok(free), "nothing allocated");
}

/// Tests that FAT32 entries are read without their reserved high bits, which each allocation table
/// keeps as they are.
#[test]
fn keeps_the_reserved_bits_of_fat32_entries() {
    let mut image: Vec<u8> = image(FatType::Fat32);
    let volume: Volume = open(&mut image, true);
    let cluster: u32 = volume.allocate(None).expect("cluster");
    let entries: Vec<(usize, u32)> = volume
        .boot()
        .written_fat_offsets()
        .zip([0x1000_0000, 0xA000_0000])
        .map(|(fat, high): (usize, u32)| (fat + cluster as usize * 4, high))
        .collect();
    for &(at, high) in &entries {
        let value: u32 = volume.image().read_u32(at).expect("entry");
        volume
            .image()
            .write_u32(at, value | high)
            .expect("reserved bits");
    }
    assert_eq!(volume.entry(cluster), Ok(ClusterEntry::End), "reserved bits read");
    let next: ClusterEntry = ClusterEntry::Next(cluster + 1);
    table::write_entry(volume.image(), volume.boot(), cluster, next).expect("write");
    assert_eq!(volume.entry(cluster), Ok(next));
    for (at, high) in entries {
        assert_eq!(volume.image().read_u32(at), Ok(high | (cluster + 1)), "table at {at}");
    }
}

/// Tests that chains that loop or that lead to a free cluster are rejected, and that a chain that
/// is not valid is not freed at all.
#[test]
fn rejects_invalid_chains() {
    let mut image: Vec<u8> = image(FatType::Fat12);
    let volume: Volume = open(&mut image, true);
    let first: u32 = volume.allocate(None).expect("first cluster");
    let second: u32 = volume.allocate(Some(first)).expect("second cluster");
    let free: u32 = volume.free_clusters().expect("free clusters");
    table::write_entry(volume.image(), volume.boot(), second, ClusterEntry::Next(first))
        .expect("loop");
    assert_eq!(volume.chain(first).find_map(Result::err), Some(Fat32Error::IoError), "loop");
    assert_eq!(volume.free_chain(first), Err(Fat32Error::IoError), "loop");
    assert_eq!(volume.next_cluster(first), Ok(Some(second)), "loop left as it is");
    assert_eq!(volume.free_clusters(), Ok(free));
    table::write_entry(volume.image(), volume.boot(), second, ClusterEntry::Free).expect("free");
    assert_eq!(volume.next_cluster(second), Err(Fat32Error::IoError), "free cluster");
    assert_eq!(volume.free_chain(first), Err(Fat32Error::IoError), "chain to a free cluster");
    assert_eq!(volume.entry(first), Ok(ClusterEntry::Next(second)), "chain left as it is");
}

/// Tests that a read-only volume counts its free clusters but neither allocates nor frees any.
#[test]
fn read_only_volume_allocates_nothing() {
    let mut image: Vec<u8> = image(FatType::Fat12);
    let volume: Volume = open(&mut image, false);
    assert!(volume.free_clusters().is_ok_and(|free: u32| free > 0));
    assert_eq!(volume.allocate(None), Err(Fat32Error::ReadOnly));
    assert_eq!(volume.free_chain(FIRST_CLUSTER), Err(Fat32Error::ReadOnly));
}
