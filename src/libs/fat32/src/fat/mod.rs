// Copyright (c) The Maintainers of Nanvix.
// Licensed under the MIT license.

//! FAT filesystem backend for guest memory regions.
//!
//! This module provides:
//! - [`RawMemoryStorage`]: Low-level adapter implementing fatfs I/O traits
//!   over raw memory.
//! - [`NanvixTimeProvider`]: TimeProvider backed by the wall clock.
//! - [`Fat`]: High-level FAT filesystem wrapper for guest operations.
//! - [`FatStats`]: Statistics of a FAT filesystem.
//! - [`FatFile`]: File handle for FAT files.
//! - [`ReadOnlyFatFile`]: File handle for the files of read-only FAT filesystems.

//==================================================================================================
// Modules
//==================================================================================================

mod epoch;
mod error;
mod file;
mod filesystem;
mod name;
mod readonly_file;
mod storage;
mod time;

// The native FAT implementation, which reads read-only filesystems, and answers the queries of
// read-write ones, and is to replace rust-fatfs.
//
// TODO (#3406): Modify read-write filesystems with the native FAT implementation too, instead of
// rust-fatfs, and drop these attributes.
#[cfg_attr(not(all(test, feature = "std")), allow(dead_code))]
mod boot_sector;
#[cfg_attr(not(all(test, feature = "std")), allow(dead_code))]
mod dir_entry;
#[cfg_attr(not(all(test, feature = "std")), allow(dead_code))]
mod directory;
#[cfg_attr(not(all(test, feature = "std")), allow(dead_code))]
mod format;
#[cfg_attr(not(all(test, feature = "std")), allow(dead_code))]
mod image;
#[cfg_attr(not(all(test, feature = "std")), allow(dead_code))]
mod node;
#[cfg_attr(not(all(test, feature = "std")), allow(dead_code))]
mod short_name;
#[cfg_attr(not(all(test, feature = "std")), allow(dead_code))]
mod table;
#[cfg(all(test, feature = "std"))]
mod test_images;
#[cfg_attr(not(all(test, feature = "std")), allow(dead_code))]
mod timestamp;
#[cfg_attr(not(all(test, feature = "std")), allow(dead_code))]
mod tree;
#[cfg_attr(not(all(test, feature = "std")), allow(dead_code))]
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

//==================================================================================================
// Type Aliases
//==================================================================================================

/// Type alias for the FAT filesystem with our storage and time provider.
pub(crate) type InternalFatFs =
    ::fatfs::FileSystem<RawMemoryStorage, time::NanvixTimeProvider, ::fatfs::LossyOemCpConverter>;

/// Type alias for a FAT file handle.
pub(crate) type InternalFatFile<'a> =
    ::fatfs::File<'a, RawMemoryStorage, time::NanvixTimeProvider, ::fatfs::LossyOemCpConverter>;
