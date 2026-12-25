// Copyright (c) The Maintainers of Nanvix.
// Licensed under the MIT license.

//! FAT filesystem backend for guest memory regions.
//!
//! This module provides:
//! - [`RawMemoryStorage`]: Low-level adapter implementing fatfs I/O traits
//!   over raw memory.
//! - [`Fat`]: High-level FAT filesystem wrapper for guest operations.
//! - [`FatStats`]: Statistics of a FAT filesystem.
//! - [`FatFile`]: File handle for FAT files.
//! - [`ReadOnlyFatFile`]: File handle for the files of read-only FAT filesystems.

//==================================================================================================
// Modules
//==================================================================================================

mod epoch;
// TODO (#3406): Remove the glue of rust-fatfs that nothing uses anymore, the time conversions,
// `NanvixTimeProvider` and `map_fatfs_error()`, along with rust-fatfs, and drop these attributes.
#[allow(dead_code)]
mod error;
mod file;
mod filesystem;
mod name;
mod readonly_file;
mod storage;
#[allow(dead_code)]
mod time;

// The native FAT implementation.
mod boot_sector;
mod dir_entry;
mod directory;
// TODO (#3406): Format the volumes of the VFS and of the host tools with this, and drop this
// attribute.
#[cfg_attr(not(all(test, feature = "std")), allow(dead_code))]
mod format;
mod image;
mod node;
mod short_name;
mod table;
#[cfg(all(test, feature = "std"))]
mod test_images;
mod timestamp;
mod tree;
mod volume;

//==================================================================================================
// Public Re-exports
//==================================================================================================

pub use self::{
    file::{
        FatFile,
        SeekFrom,
    },
    filesystem::{
        Fat,
        FatStats,
    },
    readonly_file::ReadOnlyFatFile,
    storage::{
        RawMemoryStorage,
        ReadOnlyMemoryStorage,
    },
    time::FAT_EPOCH_SECS,
};

//==================================================================================================
// Constants
//==================================================================================================

/// Largest size of a file, in bytes.
///
/// The directory entry of a file holds its size in a 32-bit field.
pub const MAX_FILE_SIZE: u64 = u32::MAX as u64;
