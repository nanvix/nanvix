// Copyright (c) The Maintainers of Nanvix.
// Licensed under the MIT license.

use super::*;
use crate::fat::RawMemoryStorage;
use ::alloc::{
    format,
    string::String,
    vec,
    vec::Vec,
};

/// Size of the test image.
const IMG_SIZE: usize = 128 * 1024;

/// Tests that [`is_entry_name()`] accepts the names with which fatfs creates a file, and only
/// them: names with every ASCII character but the path separator, names with characters beyond
/// ASCII, in and outside the Basic Multilingual Plane, and names around the longest one that fatfs
/// accepts.
#[test]
fn entry_names_match_fatfs() {
    let mut names: Vec<String> = (0..=0x7f_u8)
        .map(char::from)
        .filter(|c: &char| *c != '/')
        .chain(['\u{80}', 'é', '\u{FFFF}', '\u{10000}', '😀'])
        .map(|c: char| format!("a{c}b"))
        .collect();
    names.extend([
        "x".repeat(255),
        "x".repeat(256),
        "é".repeat(127),
        "é".repeat(128),
    ]);

    // Declared first, so that it is dropped after the filesystem, which flushes to it.
    let mut image: Vec<u8> = vec![0u8; IMG_SIZE];
    let mut storage: RawMemoryStorage =
        unsafe { RawMemoryStorage::new(image.as_mut_ptr(), IMG_SIZE).expect("valid storage") };
    ::fatfs::format_volume(&mut storage, ::fatfs::FormatVolumeOptions::new())
        .expect("format should succeed");
    let storage: RawMemoryStorage =
        unsafe { RawMemoryStorage::new(image.as_mut_ptr(), IMG_SIZE).expect("valid storage") };
    let fs = ::fatfs::FileSystem::new(storage, ::fatfs::FsOptions::new()).expect("valid fat");
    let root = fs.root_dir();

    for name in &names {
        // fatfs checks the name of a file before it changes anything to create it.
        let created: bool = root.create_file(name).is_ok();
        assert_eq!(
            is_entry_name(name),
            created,
            "fatfs should create {name:?} only if it is valid"
        );
        if created {
            root.remove(name).expect("remove should succeed");
        }
    }
}
