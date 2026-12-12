// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Configuration
//==================================================================================================

#![allow(non_camel_case_types)]

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    ffi::c_ulong,
    sys_types::{
        fsblkcnt_t,
        fsfilcnt_t,
    },
};
use ::core::mem::size_of;

//==================================================================================================
// Constants
//==================================================================================================

/// Indicates a read-only file system.
pub const ST_RDONLY: c_ulong = 1;
/// Indicates that set-user-ID and set-group-ID bits are ignored on execution.
pub const ST_NOSUID: c_ulong = 2;

//==================================================================================================
// Structures
//==================================================================================================

/// File-system information returned by `statvfs()` and `fstatvfs()`.
#[derive(Debug, Clone, Copy, Default)]
#[repr(C)]
pub struct statvfs {
    /// File-system block size.
    pub f_bsize: c_ulong,
    /// Fundamental file-system block size.
    pub f_frsize: c_ulong,
    /// Total number of blocks.
    pub f_blocks: fsblkcnt_t,
    /// Total number of free blocks.
    pub f_bfree: fsblkcnt_t,
    /// Number of free blocks available to unprivileged users.
    pub f_bavail: fsblkcnt_t,
    /// Total number of file nodes.
    pub f_files: fsfilcnt_t,
    /// Total number of free file nodes.
    pub f_ffree: fsfilcnt_t,
    /// Number of free file nodes available to unprivileged users.
    pub f_favail: fsfilcnt_t,
    /// File-system identifier.
    pub f_fsid: c_ulong,
    /// Mount flags.
    pub f_flag: c_ulong,
    /// Maximum filename length.
    pub f_namemax: c_ulong,
}

/// File-system information with 64-bit fields on every target.
///
/// The file systems of Nanvix report their information in this form, so that it reaches the C
/// library unchanged whatever the width of `unsigned long` on the target. The C library converts
/// it into a [`statvfs`]. The fields are those of [`statvfs`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FileSystemStatistics {
    /// File-system block size.
    pub f_bsize: u64,
    /// Fundamental file-system block size.
    pub f_frsize: u64,
    /// Total number of blocks, in units of `f_frsize`.
    pub f_blocks: u64,
    /// Total number of free blocks.
    pub f_bfree: u64,
    /// Number of free blocks available to unprivileged users.
    pub f_bavail: u64,
    /// Total number of file nodes.
    pub f_files: u64,
    /// Total number of free file nodes.
    pub f_ffree: u64,
    /// Number of free file nodes available to unprivileged users.
    pub f_favail: u64,
    /// File-system identifier.
    pub f_fsid: u64,
    /// Mount flags.
    pub f_flag: u64,
    /// Maximum filename length.
    pub f_namemax: u64,
}

impl FileSystemStatistics {
    /// Number of fields.
    const FIELD_COUNT: usize = 11;
    /// Size of the wire format: the fields in declaration order, each a little-endian `u64`.
    pub const SIZE: usize = Self::FIELD_COUNT * size_of::<u64>();

    /// Converts the statistics into their wire format.
    pub fn to_bytes(&self) -> [u8; Self::SIZE] {
        let fields: [u64; Self::FIELD_COUNT] = [
            self.f_bsize,
            self.f_frsize,
            self.f_blocks,
            self.f_bfree,
            self.f_bavail,
            self.f_files,
            self.f_ffree,
            self.f_favail,
            self.f_fsid,
            self.f_flag,
            self.f_namemax,
        ];
        let mut bytes: [u8; Self::SIZE] = [0; Self::SIZE];
        for (chunk, field) in bytes.as_chunks_mut().0.iter_mut().zip(fields) {
            *chunk = field.to_le_bytes();
        }
        bytes
    }

    /// Converts statistics from their wire format.
    pub fn from_bytes(bytes: &[u8; Self::SIZE]) -> Self {
        let fields: &[[u8; size_of::<u64>()]] = bytes.as_chunks().0;
        let field = |index: usize| -> u64 { u64::from_le_bytes(fields[index]) };
        Self {
            f_bsize: field(0),
            f_frsize: field(1),
            f_blocks: field(2),
            f_bfree: field(3),
            f_bavail: field(4),
            f_files: field(5),
            f_ffree: field(6),
            f_favail: field(7),
            f_fsid: field(8),
            f_flag: field(9),
            f_namemax: field(10),
        }
    }

    /// Converts the statistics into a [`statvfs`] of the target.
    ///
    /// # Description
    ///
    /// The fields of a [`statvfs`] have 32 bits on a 32-bit target. If a block count does not fit,
    /// the block sizes double and the block counts halve until it does, which keeps the byte
    /// totals. Any other value that does not fit saturates, as a file-node count does.
    pub fn to_statvfs(&self) -> statvfs {
        // The conversion widens `fsblkcnt_t` (u32) on x86 but is an identity on x86_64 (u64).
        #[cfg_attr(target_arch = "x86_64", allow(clippy::useless_conversion))]
        let stats: Self = self.scale_blocks(u64::from(fsblkcnt_t::MAX));
        let narrow = |value: u64| -> c_ulong { c_ulong::try_from(value).unwrap_or(c_ulong::MAX) };
        statvfs {
            f_bsize: narrow(stats.f_bsize),
            f_frsize: narrow(stats.f_frsize),
            f_blocks: narrow(stats.f_blocks),
            f_bfree: narrow(stats.f_bfree),
            f_bavail: narrow(stats.f_bavail),
            f_files: narrow(stats.f_files),
            f_ffree: narrow(stats.f_ffree),
            f_favail: narrow(stats.f_favail),
            f_fsid: narrow(stats.f_fsid),
            f_flag: narrow(stats.f_flag),
            f_namemax: narrow(stats.f_namemax),
        }
    }

    /// Doubles the block sizes and halves the block counts until the counts are at most `max`, as
    /// long as the fragment size stays at most `max` too.
    fn scale_blocks(&self, max: u64) -> Self {
        let mut stats: Self = *self;
        while stats.f_blocks.max(stats.f_bfree).max(stats.f_bavail) > max
            && stats.f_frsize != 0
            && stats.f_frsize <= max / 2
        {
            stats.f_bsize = stats.f_bsize.saturating_mul(2);
            stats.f_frsize *= 2;
            stats.f_blocks /= 2;
            stats.f_bfree /= 2;
            stats.f_bavail /= 2;
        }
        stats
    }
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(test)]
mod tests;
