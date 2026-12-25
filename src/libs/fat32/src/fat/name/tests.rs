// Copyright (c) The Maintainers of Nanvix.
// Licensed under the MIT license.

use super::*;
use ::alloc::{
    format,
    string::String,
    vec::Vec,
};

/// ASCII characters, other than the path separator and the control characters, with which
/// rust-fatfs did not create a file.
const REJECTED_ASCII: &str = "\"*:<>?\\|";

/// Tests that [`is_entry_name()`] accepts the names with which rust-fatfs created a file, and only
/// them: names with every ASCII character but the path separator, names with characters beyond
/// ASCII, in and outside the Basic Multilingual Plane, and names around the longest one that
/// rust-fatfs accepted.
#[test]
fn entry_names_match_fatfs() {
    let mut names: Vec<(String, bool)> = (0..=0x7f_u8)
        .map(char::from)
        .filter(|c: &char| *c != '/')
        .map(|c: char| (c, !c.is_ascii_control() && !REJECTED_ASCII.contains(c)))
        .chain([
            ('\u{80}', true),
            ('é', true),
            ('\u{FFFF}', true),
            ('\u{10000}', false),
            ('😀', false),
        ])
        .map(|(c, valid): (char, bool)| (format!("a{c}b"), valid))
        .collect();
    names.extend([
        ("x".repeat(255), true),
        ("x".repeat(256), false),
        ("é".repeat(127), true),
        ("é".repeat(128), false),
    ]);

    for (name, valid) in &names {
        assert_eq!(is_entry_name(name), *valid, "rust-fatfs created {name:?} only if it is valid");
    }
}
