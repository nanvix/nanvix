// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Pseudo-terminal devices.
//!
//! Declares the names and the device numbers of the pseudo-terminal multiplexer and of its slaves,
//! which the VFS serves and the C library names. Device numbers follow `makedev()` of
//! `sys/sysmacros.h`, and their major numbers are those of Linux.

//==================================================================================================
// Imports
//==================================================================================================

use crate::sys_types::dev_t;

//==================================================================================================
// Constants
//==================================================================================================

/// Path of the pseudo-terminal multiplexer, whose every open allocates a pair and returns its
/// master.
pub const PTMX_PATH: &str = "/dev/ptmx";

/// Path of the directory that holds the slaves of the pairs.
pub const PTS_PATH: &str = "/dev/pts";

/// Number of bits of the minor number of a device.
const MINOR_BITS: u32 = 8;

/// Mask of the minor number of a device.
const MINOR_MASK: dev_t = 0xff;

/// Device number of the pseudo-terminal multiplexer (major `5`, minor `2`).
pub const PTMX_DEVICE: dev_t = (5 << MINOR_BITS) | 2;

/// Major number of the devices of the slaves.
pub const PTS_MAJOR: dev_t = 136;

/// Number of slave devices, which their minor numbers tell apart.
pub const PTS_DEVICES: u32 = 256;

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Returns the device number of the slave of the pair whose index is `index`.
///
/// The index must be below [`PTS_DEVICES`]; only its low 8 bits are kept otherwise.
pub const fn pts_device(index: u32) -> dev_t {
    (PTS_MAJOR << MINOR_BITS) | (index as dev_t & MINOR_MASK)
}

/// Returns the index of the pair whose slave has the device number `device`, or `None` if `device`
/// is not the device of a slave.
pub const fn pts_index(device: dev_t) -> Option<u32> {
    if device >> MINOR_BITS == PTS_MAJOR {
        Some((device & MINOR_MASK) as u32)
    } else {
        None
    }
}

//==================================================================================================
// Tests
//==================================================================================================

#[cfg(test)]
mod tests;
