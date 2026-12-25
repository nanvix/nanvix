// Copyright (c) The Maintainers of Nanvix.
// Licensed under the MIT license.

//! Names of directory entries.

//==================================================================================================
// Constants
//==================================================================================================

/// Largest length of the name of a directory entry that fatfs writes, in bytes of UTF-8.
const MAX_ENTRY_NAME_LEN: usize = 255;

/// ASCII characters other than letters and digits that fatfs allows in the name of a directory
/// entry.
const ENTRY_NAME_PUNCTUATION: &str = "$%'-_@~`!(){}. +,;=[]^#&";

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Returns whether fatfs can write a directory entry with the given name.
///
/// # Description
///
/// This makes the check that fatfs makes when it writes a directory entry (`validate_long_name()`
/// in `src/dir.rs` of fatfs): the name must have 1 to [`MAX_ENTRY_NAME_LEN`] bytes, and its
/// characters must be ASCII letters or digits, characters of the Basic Multilingual Plane beyond
/// ASCII, or [`ENTRY_NAME_PUNCTUATION`]. Keep it in step with fatfs: the unit tests check that both
/// accept the same names.
///
/// fatfs makes the check only once it has started to change the filesystem when it renames an entry
/// or creates a directory, so [`Fat::rename()`](super::Fat::rename) and
/// [`Fat::mkdir()`](super::Fat::mkdir) make it first.
///
/// # Parameters
///
/// - `name`: Name of the directory entry, which is a component of a path.
///
/// # Returns
///
/// `true` if fatfs can write a directory entry named `name`, and `false` otherwise.
pub(crate) fn is_entry_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_ENTRY_NAME_LEN
        && name.chars().all(|c: char| {
            c.is_ascii_alphanumeric()
                || ('\u{80}'..='\u{FFFF}').contains(&c)
                || ENTRY_NAME_PUNCTUATION.contains(c)
        })
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(all(test, feature = "std"))]
mod tests;
