// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use crate::fat::test_images::{
    format,
    mount,
    OracleFs,
};
use ::fatfs::FormatVolumeOptions;
use ::std::{
    string::String,
    vec::Vec,
};

/// Long names whose short names exercise every rule of the derivation.
const NAMES: [&str; 21] = [
    "foo.",
    ".bashrc",
    "a b.txt",
    "A.B.C",
    "a..b",
    "x.y.",
    "  lead",
    "hello.txt",
    "Long File Name.txt",
    "résumé.txt",
    "a+b",
    "abcdefgh.ijk",
    "abcdefghi",
    "abc.defg",
    "README",
    "Mixed.Txt",
    "...x",
    "a.b ",
    "foo bar",
    "x[1].txt",
    "LONGFI~2.TXT",
];

/// Returns the short name of a long name, in a directory whose entries have the given short names.
fn short_name(long: &str, taken: &[[u8; NAME_LEN]]) -> [u8; NAME_LEN] {
    let basis: Basis = Basis::new(long);
    let exact: Option<[u8; NAME_LEN]> = basis.is_exact().then(|| basis.name());
    exact
        .into_iter()
        .chain((1..).map_while(|number: u32| basis.with_tail(number)))
        .find(|name: &[u8; NAME_LEN]| !taken.contains(name))
        .expect("a short name should be free")
}

/// Tests that the short names of long names are those that rust-fatfs gives them.
///
/// They agree up to the fourth numeric tail of a basis: rust-fatfs then derives the tail from a
/// checksum, as Windows does, while the native implementation keeps counting, as the FAT
/// specification describes. Both give unique short names.
#[test]
fn derives_the_short_names_that_rust_fatfs_gives() {
    let mut image: Vec<u8> = format(1024 * 1024, FormatVolumeOptions::new());
    let fs: OracleFs<'_> = mount(&mut image);
    let mut taken: Vec<[u8; NAME_LEN]> = Vec::new();
    for long in NAMES {
        fs.root_dir().create_file(long).expect("create");
        taken.push(short_name(long, &taken));
    }
    let oracle: Vec<String> = fs
        .root_dir()
        .iter()
        .map(|entry| {
            String::from_utf8_lossy(entry.expect("entry").short_file_name_as_bytes()).into()
        })
        .collect();
    let native: Vec<String> = taken
        .iter()
        .map(|name: &[u8; NAME_LEN]| decode(name, 0))
        .collect();
    assert_eq!(native, oracle);
}

/// Tests that short names decode with their case flags, and with bytes outside ASCII replaced.
#[test]
fn decodes_short_names() {
    let cases: [(&[u8; NAME_LEN], u8, &str); 6] = [
        (b"HELLO   TXT", 0, "HELLO.TXT"),
        (b"HELLO   TXT", 0x18, "hello.txt"),
        (b"README  TXT", 0x08, "readme.TXT"),
        (b"README     ", 0x10, "README"),
        (b"\x05BC     TXT", 0, "\u{FFFD}BC.TXT"),
        (b"R\x82SUM_~1TXT", 0, "R\u{FFFD}SUM_~1.TXT"),
    ];
    for (name, case, text) in cases {
        assert_eq!(decode(name, case), text, "{name:?} with flags {case:#x}");
    }
}

/// Tests that numeric tails replace the end of the base name, and are limited.
#[test]
fn appends_numeric_tails() {
    let basis: Basis = Basis::new("Long File Name.txt");
    assert!(!basis.is_exact());
    assert_eq!(basis.with_tail(12), Some(*b"LONGF~12TXT"));
    assert_eq!(basis.with_tail(999_999), Some(*b"L~999999TXT"));
    assert_eq!(Basis::new("ab.c").with_tail(3), Some(*b"AB~3    C  "));
    assert_eq!(basis.with_tail(0), None);
    assert_eq!(basis.with_tail(1_000_000), None);
}
