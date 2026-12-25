// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Low-level FAT32 filesystem library for Nanvix guest applications.
//!
//! This crate provides a `no_std`-compatible FAT32 filesystem implementation
//! that operates on in-memory FAT images. It exposes the raw FAT filesystem
//! operations — file I/O, directory management, and metadata queries — on a
//! single FAT image.
//!
//! Mount management, global state, path normalization, and the POSIX-like
//! high-level API live in the `vfs` crate, which uses this crate as a backend.

#![cfg_attr(not(feature = "std"), no_std)]

//==================================================================================================
// External Crate Imports
//==================================================================================================

extern crate alloc;

// `sys` is only used by `no_std` builds. Mark it as used in `std` builds (host unit tests) to silence
// Cargo's `unused_dependencies` lint.
#[cfg(feature = "std")]
use ::sys as _;

//==================================================================================================
// Modules
//==================================================================================================

pub mod error;
pub mod fat;
mod path;

//==================================================================================================
// Public Re-exports
//==================================================================================================

#[cfg(feature = "std")]
pub use crate::fat::FatImage;
pub use crate::{
    error::Fat32Error,
    fat::{
        format_volume,
        Fat,
        FatDirEntry,
        FatFile,
        FatNode,
        FatStat,
        FatStats,
        RawMemoryStorage,
        ReadOnlyFatFile,
        ReadOnlyMemoryStorage,
        SeekFrom,
        FAT_EPOCH_SECS,
        MAX_FILE_SIZE,
    },
    path::FatResolvedPath,
};
