// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use crate::fat::{
    boot_sector::{
        FatType,
        RootDirectory,
    },
    image::Image,
    test_images::{
        format,
        mount,
        OracleFs,
    },
    timestamp::date_to_unix,
    volume::Volume,
};
use ::fatfs::{
    Date,
    DateTime,
    FormatVolumeOptions,
    Time,
    Write as _,
};
use ::std::vec::Vec;

/// Long name of the file of the test volume.
const LONG_NAME: &str = "Long File Name.txt";

/// Returns the first entries of the root directory of a FAT12 volume.
fn root_entries(image: &mut [u8], count: usize) -> Vec<[u8; ENTRY_SIZE]> {
    // SAFETY: The image outlives the volume.
    let image: Image =
        unsafe { Image::new(image.as_mut_ptr(), image.len(), false) }.expect("image");
    let volume: Volume = Volume::new(image).expect("volume");
    let RootDirectory::Region { offset, .. } = volume.boot().root() else {
        panic!("a FAT12 volume should have a root directory region");
    };
    (0..count)
        .map(|index: usize| {
            volume
                .image()
                .read_array(offset + index * ENTRY_SIZE)
                .expect("entry")
        })
        .collect()
}

/// Tests that the entries that rust-fatfs writes decode to what it wrote, and that the native
/// encoders write the same bytes.
#[test]
fn decodes_the_entries_that_rust_fatfs_writes() {
    let mut image: Vec<u8> = format(128 * 1024, FormatVolumeOptions::new());
    {
        let fs: OracleFs<'_> = mount(&mut image);
        let mut file = fs.root_dir().create_file(LONG_NAME).expect("create");
        file.write_all(&[7; 600]).expect("write");
        file.set_created(DateTime::new(Date::new(2026, 8, 11), Time::new(21, 2, 5, 370)));
        file.set_modified(DateTime::new(Date::new(2024, 1, 1), Time::new(0, 0, 4, 0)));
        file.set_accessed(Date::new(2025, 12, 25));
        drop(file);
        fs.root_dir().create_dir("Sub").expect("create directory");
    }
    let slots: Vec<[u8; ENTRY_SIZE]> = root_entries(&mut image, 6);
    let entries: Vec<Entry> = slots.iter().map(Entry::decode).collect();

    let Entry::Short(file) = entries[2] else {
        panic!("the third entry should be the short entry of the file");
    };
    assert_eq!(&file.name, b"LONGFI~1TXT");
    assert_eq!((file.size, file.is_dir(), file.is_volume_label()), (600, false, false));
    assert_eq!(file.created.to_unix(), 1_786_482_125, "2026-08-11T21:02:05Z");
    assert_eq!(file.modified.to_unix(), 1_704_067_204, "2024-01-01T00:00:04Z");
    assert_eq!(date_to_unix(file.accessed), 1_766_620_800, "2025-12-25");
    assert_eq!(file.encode(), slots[2], "short entry");

    let units: Vec<u16> = LONG_NAME.encode_utf16().collect();
    let long: Vec<LongEntry> = long_entries(&units, checksum(&file.name)).collect();
    assert_eq!(long.iter().map(LongEntry::encode).collect::<Vec<_>>(), slots[..2], "long entries");
    assert_eq!([long[0].position(), long[1].position()], [2, 1]);
    assert_eq!([long[0].is_last(), long[1].is_last()], [true, false]);
    assert_eq!(entries[..2], [Entry::Long(long[0]), Entry::Long(long[1])]);

    let Entry::Short(directory) = entries[4] else {
        panic!("the fifth entry should be the short entry of the directory");
    };
    assert_eq!(&directory.name, b"SUB        ");
    assert!(
        directory.is_dir() && directory.first_cluster(FatType::Fat12) != 0 && directory.size == 0
    );
    assert_eq!(entries[5], Entry::End, "end of the directory");
}

/// Tests that the high word of the first cluster counts on FAT32 only, and that it is kept on FAT12
/// and FAT16, where it is reserved.
#[test]
fn reads_the_first_cluster_by_variant() {
    let mut entry: ShortEntry = ShortEntry {
        name: *b"FILE    TXT",
        cluster_high: 1,
        cluster_low: 2,
        ..ShortEntry::default()
    };
    assert_eq!(entry.first_cluster(FatType::Fat12), 2);
    assert_eq!(entry.first_cluster(FatType::Fat16), 2);
    assert_eq!(entry.first_cluster(FatType::Fat32), 0x1_0002);
    entry.set_first_cluster(FatType::Fat16, 5);
    assert_eq!((entry.cluster_high, entry.cluster_low), (1, 5), "reserved word kept");
    assert_eq!(Entry::decode(&entry.encode()), Entry::Short(entry), "round trip");
    entry.set_first_cluster(FatType::Fat32, 0x2_0003);
    assert_eq!((entry.cluster_high, entry.cluster_low), (2, 3));
}

/// Tests that long names that fill their last long entry are neither ended nor padded, and that
/// free entries and volume labels are told apart from files.
#[test]
fn encodes_whole_long_entries_and_decodes_other_entries() {
    let label: ShortEntry = ShortEntry {
        attributes: attributes::VOLUME_ID,
        ..ShortEntry::default()
    };
    let mut slot: [u8; ENTRY_SIZE] = ShortEntry {
        name: *b"NO NAME    ",
        ..label
    }
    .encode();
    assert!(matches!(Entry::decode(&slot), Entry::Short(entry) if entry.is_volume_label()));
    slot[0] = FREE;
    assert_eq!(Entry::decode(&slot), Entry::Free);
    let units: Vec<u16> = "abcdefghijklm".encode_utf16().collect();
    let entries: Vec<LongEntry> = long_entries(&units, 0x5A).collect();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].units.as_slice(), units.as_slice());
    assert_eq!((entries[0].order, entries[0].checksum), (0x41, 0x5A));
}
