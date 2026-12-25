// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Short (8.3) names of directory entries.
//!
//! A short name has a base name of up to eight characters and an extension of up to three, each
//! padded with spaces, without the period that separates them in text. Its letters are upper case,
//! and its other characters are digits or among [`SPECIAL`].
//!
//! A file whose long name is not a short name also has a short name, which derives from a basis: the
//! base name and the extension of the long name, which follows its last period unless the period
//! starts the name, in upper case, without spaces and periods, with `_` in place of the characters
//! that a short name cannot hold, and cut to eight and three characters. The short name is the
//! basis if nothing was removed, replaced or cut, and the basis with a numeric tail (`~1`, `~2`, and
//! so on) otherwise, or if another entry of the directory has the basis as its short name.

//==================================================================================================
// Imports
//==================================================================================================

use crate::fat::dir_entry::FREE;
use ::alloc::string::String;

//==================================================================================================
// Constants
//==================================================================================================

/// Number of bytes of a short name.
pub(crate) const NAME_LEN: usize = 11;

/// Number of bytes of the base name of a short name.
const BASE_LEN: usize = 8;

/// Byte that pads the base name and the extension of a short name.
const PAD: u8 = b' ';

/// Flag of an entry that tells that its base name is lower case.
const LOWER_CASE_BASE: u8 = 0x08;

/// Flag of an entry that tells that its extension is lower case.
const LOWER_CASE_EXTENSION: u8 = 0x10;

/// First byte of a short name that starts with [`FREE`], which would mark the entry as free.
const ESCAPED_FREE: u8 = 0x05;

/// Characters other than letters and digits that a short name can hold.
const SPECIAL: &str = "!#$%&'()-@^_`{}~";

/// Character that replaces those that a short name cannot hold.
const REPLACEMENT: u8 = b'_';

/// Largest number of a numeric tail.
const MAX_TAIL: u32 = 999_999;

//==================================================================================================
// Structures
//==================================================================================================

/// Basis of the short name of a long name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Basis {
    /// Base name and extension of the basis, padded with spaces.
    name: [u8; NAME_LEN],
    /// Number of characters of the base name.
    base_len: usize,
    /// Whether the basis is the long name in upper case, so that it needs no numeric tail.
    exact: bool,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl Basis {
    /// Derives the basis of the short name of a long name.
    pub(crate) fn new(long: &str) -> Self {
        let (base, extension): (&str, &str) = match long.rfind('.') {
            Some(dot) if dot > 0 => (&long[..dot], &long[dot + 1..]),
            _ => (long, ""),
        };
        let mut name: [u8; NAME_LEN] = [PAD; NAME_LEN];
        let mut exact: bool = true;
        let base_len: usize = fill(&mut name[..BASE_LEN], base, &mut exact);
        fill(&mut name[BASE_LEN..], extension, &mut exact);
        Self {
            name,
            base_len,
            exact: exact && base_len > 0,
        }
    }

    /// Returns the basis as a short name, which needs no numeric tail if [`Basis::is_exact()`].
    pub(crate) fn name(&self) -> [u8; NAME_LEN] {
        self.name
    }

    /// Returns whether the basis is the long name in upper case, so that it needs no numeric tail
    /// unless another entry has it as its short name.
    pub(crate) fn is_exact(&self) -> bool {
        self.exact
    }

    /// Returns the short name that the basis gives with the numeric tail `~<number>`, which replaces
    /// the end of the base name if it does not fit after it, or `None` if `number` is not from 1 to
    /// 999999.
    pub(crate) fn with_tail(&self, number: u32) -> Option<[u8; NAME_LEN]> {
        if !(1..=MAX_TAIL).contains(&number) {
            return None;
        }
        let tail: String = ::alloc::format!("~{number}");
        let tail: &[u8] = tail.as_bytes();
        let mut name: [u8; NAME_LEN] = self.name;
        let at: usize = self.base_len.min(BASE_LEN - tail.len());
        name[at..at + tail.len()].copy_from_slice(tail);
        name[at + tail.len()..BASE_LEN].fill(PAD);
        Some(name)
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Decodes a short name as text: its base name, and its extension after a period if it has one.
///
/// The base name and the extension are lower case if the `case` flags of the entry say so. A byte
/// outside ASCII decodes as the replacement character (U+FFFD), as the code page of the volume is
/// not known.
pub(crate) fn decode(name: &[u8; NAME_LEN], case: u8) -> String {
    let (base, extension): (&[u8], &[u8]) = name.split_at(BASE_LEN);
    let mut text: String = String::with_capacity(NAME_LEN + 1);
    for (index, &byte) in trim(base).iter().enumerate() {
        let byte: u8 = if index == 0 && byte == ESCAPED_FREE {
            FREE
        } else {
            byte
        };
        text.push(decode_byte(byte, case & LOWER_CASE_BASE != 0));
    }
    let extension: &[u8] = trim(extension);
    if !extension.is_empty() {
        text.push('.');
        for &byte in extension {
            text.push(decode_byte(byte, case & LOWER_CASE_EXTENSION != 0));
        }
    }
    text
}

/// Decodes a byte of a short name.
fn decode_byte(byte: u8, lower_case: bool) -> char {
    match byte {
        _ if !byte.is_ascii() => char::REPLACEMENT_CHARACTER,
        _ if lower_case => char::from(byte.to_ascii_lowercase()),
        _ => char::from(byte),
    }
}

/// Returns a part of a short name without the spaces that pad it.
fn trim(part: &[u8]) -> &[u8] {
    let len: usize = part
        .iter()
        .rposition(|&byte: &u8| byte != PAD)
        .map_or(0, |last: usize| last + 1);
    &part[..len]
}

/// Fills a part of the basis of a short name, which holds spaces, with a part of a long name, and
/// returns the number of characters that it holds then. Clears `exact` if it removes, replaces or
/// cuts a character.
fn fill(part: &mut [u8], text: &str, exact: &mut bool) -> usize {
    let mut len: usize = 0;
    for c in text.chars() {
        if c == ' ' || c == '.' {
            *exact = false;
            continue;
        }
        if len == part.len() {
            *exact = false;
            break;
        }
        part[len] = match u8::try_from(c) {
            Ok(byte) if byte.is_ascii_alphanumeric() || SPECIAL.contains(c) => {
                byte.to_ascii_uppercase()
            },
            _ => {
                *exact = false;
                REPLACEMENT
            },
        };
        len += 1;
    }
    len
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(all(test, feature = "std"))]
#[allow(clippy::expect_used)]
mod tests;
