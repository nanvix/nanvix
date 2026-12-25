// Copyright (c) The Maintainers of Nanvix.
// Licensed under the MIT license.

//! Names of directory entries.

//==================================================================================================
// Constants
//==================================================================================================

/// Largest length of the name of a directory entry, in bytes of UTF-8.
const MAX_ENTRY_NAME_LEN: usize = 255;

/// ASCII characters other than letters and digits that the name of a directory entry may hold.
const ENTRY_NAME_PUNCTUATION: &str = "$%'-_@~`!(){}. +,;=[]^#&";

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Returns whether a directory entry can have the given name.
///
/// # Description
///
/// The name must have 1 to [`MAX_ENTRY_NAME_LEN`] bytes, and its characters must be ASCII letters or
/// digits, characters of the Basic Multilingual Plane beyond ASCII, or [`ENTRY_NAME_PUNCTUATION`].
/// These are the names that rust-fatfs, which wrote the images of Nanvix before, gave directory
/// entries, so the names of the files of the images that it wrote stay valid: the unit tests check
/// that the same names are accepted.
///
/// # Parameters
///
/// - `name`: Name of the directory entry, which is a component of a path.
///
/// # Returns
///
/// `true` if a directory entry can be named `name`, and `false` otherwise.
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
