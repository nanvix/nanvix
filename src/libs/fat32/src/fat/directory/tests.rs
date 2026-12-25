// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use crate::{
    fat::{
        boot_sector::FatType,
        dir_entry::long_entries,
        format::FormatOptions,
        host_image::FatImage,
        image::Image,
        test_images::formatted,
    },
    path::FatResolvedPath,
};
use ::std::{
    format,
    string::String,
    vec::Vec,
};

/// Names of the files of the root directories of the test volumes, of one to three long entries.
const NAMES: [&str; 5] = [
    "a.txt",
    "Long File Name.txt",
    "Twenty-seven characters!.x",
    "README",
    "résumé.txt",
];

/// Name of the subdirectory of the test volumes.
const SUBDIRECTORY: &str = "Sub Directory";

/// A file or directory as a listing gives it: name, short name, whether it is a directory, size.
type Listed = (String, String, bool, u64);

/// Formats a volume of a variant with clusters of 512 bytes.
fn formatted_volume(fat_type: FatType) -> Vec<u8> {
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

/// Formats a volume with clusters of 512 bytes, and populates it.
///
/// The root directory holds [`NAMES`] and [`SUBDIRECTORY`], which holds twelve files whose entries
/// take three slots and so straddle clusters, but the fourth, which is removed.
fn populated(fat_type: FatType) -> Vec<u8> {
    let image: FatImage = FatImage::open(formatted_volume(fat_type)).expect("open");
    for (index, name) in NAMES.iter().enumerate() {
        image
            .create_file(name, &[1; 600][..index * 100])
            .expect("create");
    }
    image.create_dir(SUBDIRECTORY).expect("create directory");
    let file = |number: u32| format!("{SUBDIRECTORY}/file number {number}.txt");
    for number in 0..12 {
        image.create_file(&file(number), &[]).expect("create");
    }
    let removed: FatResolvedPath = FatResolvedPath::new(file(3)).expect("path");
    image.fat().unlink(&removed).expect("remove");
    image.into_bytes()
}
/// Opens the volume of an image.
fn open(image: &mut [u8]) -> Volume {
    // SAFETY: The image outlives the volume in every test.
    let image: Image = unsafe { Image::new(image.as_mut_ptr(), image.len(), true) }.expect("image");
    Volume::new(image).expect("volume")
}

/// Lists a directory as the native implementation reads it, and checks where its entries are.
fn list(volume: &Volume, directory: Directory) -> Vec<Listed> {
    let entries: Vec<NamedEntry> = directory
        .entries(volume)
        .collect::<Result<_, _>>()
        .expect("entries");
    for entry in &entries {
        let last: usize = (entry.first_slot + entry.slot_count - 1) as usize;
        let offset: usize = directory
            .slots(volume)
            .nth(last)
            .expect("slot")
            .expect("offset");
        assert_eq!(offset, entry.offset, "short entry of {}", entry.name);
        // Every entry whose name is not its short name, as the dot entries' are, has a long name.
        let units: u32 = u32::try_from(entry.name.encode_utf16().count()).expect("units");
        let long: u32 = if short_name::decode(&entry.entry.name, entry.entry.case) == entry.name {
            0
        } else {
            units.div_ceil(13)
        };
        assert_eq!(entry.slot_count, long + 1, "slots of {}", entry.name);
    }
    entries
        .into_iter()
        .map(|entry: NamedEntry| {
            let short: String = short_name::decode(&entry.entry.name, entry.entry.case);
            (entry.name, short, entry.entry.is_dir(), u64::from(entry.entry.size))
        })
        .collect()
}

/// Tests that the files and directories of the root directory and of a subdirectory are listed as
/// rust-fatfs listed the same files and directories, in the same order, for every variant.
///
/// The short names of the files of the subdirectory differ from the fifth file on: rust-fatfs then
/// derived their tails from a checksum, as Windows does, while the native implementation keeps
/// counting, as the FAT specification describes.
#[test]
fn lists_what_rust_fatfs_lists() {
    let listed = |entries: &[(&str, &str, bool, u64)]| -> Vec<Listed> {
        entries
            .iter()
            .map(|&(name, short, is_dir, size)| {
                (String::from(name), String::from(short), is_dir, size)
            })
            .collect()
    };
    let root: Vec<Listed> = listed(&[
        ("a.txt", "A.TXT", false, 0),
        ("Long File Name.txt", "LONGFI~1.TXT", false, 100),
        ("Twenty-seven characters!.x", "TWENTY~1.X", false, 200),
        ("README", "README", false, 300),
        ("résumé.txt", "R_SUM_~1.TXT", false, 400),
        ("Sub Directory", "SUBDIR~1", true, 0),
    ]);
    let mut subdirectory: Vec<Listed> = listed(&[(".", ".", true, 0), ("..", "..", true, 0)]);
    for (number, tail) in (0..12)
        .zip(1..)
        .filter(|&(number, _): &(u32, u32)| number != 3)
    {
        let short: String = if tail < 10 {
            format!("FILENU~{tail}.TXT")
        } else {
            format!("FILEN~{tail}.TXT")
        };
        subdirectory.push((format!("file number {number}.txt"), short, false, 0));
    }

    for fat_type in [FatType::Fat12, FatType::Fat16, FatType::Fat32] {
        let mut image: Vec<u8> = populated(fat_type);
        let volume: Volume = open(&mut image);
        let directory: Directory = Directory::root(&volume);
        let found: NamedEntry = directory
            .find(&volume, SUBDIRECTORY)
            .expect("find")
            .expect("entry");
        let native: [Vec<Listed>; 2] = [
            list(&volume, directory),
            list(&volume, Directory::of(&volume, &found.entry)),
        ];
        assert_eq!(native, [root.clone(), subdirectory.clone()], "listings of {fat_type:?}");
    }
}
/// Tests that entries are found by their long and short names, regardless of the case of ASCII
/// letters, and that the slots of an entry whose long entries are not valid are free.
#[test]
fn finds_entries_by_name() {
    let mut image: Vec<u8> = populated(FatType::Fat12);
    let volume: Volume = open(&mut image);
    let root: Directory = Directory::root(&volume);
    let find = |name: &str| -> Option<NamedEntry> { root.find(&volume, name).expect("find") };
    let long: NamedEntry = find("long file name.TXT").expect("long name");
    for alias in ["LONGFI~1.TXT", "longfi~1.txt", "Long File Name.txt"] {
        assert_eq!(find(alias).as_ref(), Some(&long), "{alias}");
    }
    assert_eq!(find("R_SUM_~1.TXT").map(|entry| entry.name), Some(String::from("résumé.txt")));
    assert_eq!(find("Long File Name.tx"), None);
    assert!(!root.is_empty(&volume).expect("root"));
    let subdirectory: Directory = Directory::of(&volume, &find(SUBDIRECTORY).expect("dir").entry);
    assert_eq!(
        subdirectory
            .find(&volume, "file number 3.txt")
            .expect("find"),
        None,
        "removed"
    );

    // A long entry whose checksum does not match its short entry is an orphan.
    let offset: usize = root
        .slots(&volume)
        .nth(long.first_slot as usize)
        .expect("slot")
        .expect("offset");
    volume.image().write(offset + 13, &[0]).expect("checksum");
    let short: NamedEntry = find("LONGFI~1.TXT").expect("short name");
    assert_eq!((short.name.as_str(), short.slot_count), ("LONGFI~1.TXT", 1));
    assert_eq!(find("Long File Name.txt"), None, "orphaned long name");
}

/// Tests that runs of free slots are found where entries were removed and after the end of a
/// directory, that a directory grows by zeroed clusters, and that the root directory region of
/// FAT12 does not grow.
#[test]
fn allocates_slots() {
    let mut image: Vec<u8> = populated(FatType::Fat12);
    let volume: Volume = open(&mut image);
    let root: Directory = Directory::root(&volume);
    let subdirectory: Directory = Directory::of(
        &volume,
        &root
            .find(&volume, SUBDIRECTORY)
            .expect("find")
            .expect("entry")
            .entry,
    );
    // Two dot entries and twelve files of three slots, but the fourth, fill three clusters of 16
    // slots but ten.
    assert_eq!(subdirectory.allocate_slots(&volume, 3), Ok(2 + 3 * 3), "slots of the removed file");
    // A stale entry past the end mark stays hidden once a run takes the mark.
    let stale: ShortEntry = ShortEntry {
        name: *b"STALE   TXT",
        ..ShortEntry::default()
    };
    subdirectory
        .write_slots(&volume, 42, &[stale.encode()])
        .expect("stale entry");
    assert_eq!(subdirectory.allocate_slots(&volume, 4), Ok(38), "end of the directory");
    let after: usize = subdirectory
        .slots(&volume)
        .nth(42)
        .expect("slot")
        .expect("offset");
    assert_eq!(volume.image().read_array::<1>(after), Ok([END]), "end mark after the run");
    let free: u32 = volume.free_clusters().expect("free clusters");
    assert_eq!(subdirectory.allocate_slots(&volume, 20), Ok(38), "grown directory");
    assert_eq!(volume.free_clusters(), Ok(free - 1), "one more cluster");
    let slots: Vec<usize> = subdirectory
        .slots(&volume)
        .collect::<Result<_, _>>()
        .expect("slots");
    assert_eq!(slots.len(), 64, "four clusters");
    let zeroed = |offset: &usize| volume.image().read_array(*offset) == Ok([0; ENTRY_SIZE]);
    assert!(slots[48..].iter().all(zeroed), "zeroed cluster");

    let entry: ShortEntry = ShortEntry {
        name: *b"NEW     TXT",
        ..ShortEntry::default()
    };
    subdirectory
        .write_slots(&volume, 38, &[entry.encode()])
        .expect("write");
    let names: Vec<String> = subdirectory
        .entries(&volume)
        .map(|e| e.expect("entry").name)
        .collect();
    assert_eq!(names.last().map(String::as_str), Some("NEW.TXT"), "entry at the end");
    subdirectory.free_slots(&volume, 38, 1).expect("free");
    assert_eq!(subdirectory.find(&volume, "NEW.TXT"), Ok(None));
    assert_eq!(root.allocate_slots(&volume, 512), Err(Fat32Error::NoSpace), "fixed root region");
}

/// Tests that a directory that needs more clusters than the volume has free does not grow.
#[test]
fn grows_whole_or_not_at_all() {
    let mut image: Vec<u8> = populated(FatType::Fat12);
    let volume: Volume = open(&mut image);
    let root: Directory = Directory::root(&volume);
    let found: NamedEntry = root
        .find(&volume, SUBDIRECTORY)
        .expect("find")
        .expect("entry");
    let subdirectory: Directory = Directory::of(&volume, &found.entry);
    while volume.free_clusters().expect("free clusters") > 1 {
        volume.allocate(None).expect("allocate");
    }
    // Ten slots are free at the end of the directory, so twenty more take two clusters.
    assert_eq!(subdirectory.allocate_slots(&volume, 30), Err(Fat32Error::NoSpace));
    assert_eq!(volume.free_clusters(), Ok(1), "no cluster taken");
    assert_eq!(subdirectory.slots(&volume).count(), 48, "no cluster added");
}

/// Tests that long names that are not valid, `.` or longer than 255 UTF-16 units, are orphans, so
/// that a file cannot pass for a `.` entry, and that a run of more slots than a directory can hold
/// fails without growing the directory.
#[test]
fn rejects_invalid_long_names_and_runs() {
    let volume: FatImage = FatImage::open(formatted_volume(FatType::Fat12)).expect("open");
    volume.create_dir("Empty").expect("create directory");
    let mut image: Vec<u8> = volume.into_bytes();
    let volume: Volume = open(&mut image);
    let root: Directory = Directory::root(&volume);
    let empty: NamedEntry = root
        .find(&volume, "Empty")
        .expect("find")
        .expect("directory");
    let empty: Directory = Directory::of(&volume, &empty.entry);
    assert_eq!(empty.is_empty(&volume), Ok(true));
    let short: ShortEntry = ShortEntry {
        name: *b"PAYLOAD TXT",
        ..ShortEntry::default()
    };
    let cases: [(String, String); 3] = [
        (String::from("."), String::from("PAYLOAD.TXT")),
        ("a".repeat(255), "a".repeat(255)),
        ("b".repeat(256), String::from("PAYLOAD.TXT")),
    ];
    for (long, name) in cases {
        let units: Vec<u16> = long.encode_utf16().collect();
        let mut slots: Vec<[u8; ENTRY_SIZE]> = long_entries(&units, checksum(&short.name))
            .map(|entry| entry.encode())
            .collect();
        slots.push(short.encode());
        let count: u32 = u32::try_from(slots.len()).expect("slots");
        let first: u32 = empty.allocate_slots(&volume, count).expect("slots");
        empty.write_slots(&volume, first, &slots).expect("write");
        let entry: NamedEntry = empty
            .find(&volume, "PAYLOAD.TXT")
            .expect("find")
            .expect("entry");
        assert_eq!(entry.name, name, "long name of {} units", units.len());
        assert_eq!(empty.is_empty(&volume), Ok(false), "long name of {} units", units.len());
        empty.free_slots(&volume, first, count).expect("free");
    }
    let free: u32 = volume.free_clusters().expect("free clusters");
    assert_eq!(empty.allocate_slots(&volume, MAX_SLOTS + 1), Err(Fat32Error::NoSpace));
    assert_eq!(volume.free_clusters(), Ok(free), "nothing allocated");
}
