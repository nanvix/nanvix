// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Statically allocated identifiers for synthetic filesystem metadata.

//==================================================================================================
// Imports
//==================================================================================================

use ::sysapi::sys_types::{
    dev_t,
    ino_t,
};

//==================================================================================================
// Constants
//==================================================================================================

/// Inode identifier of the slave of the first pseudo-terminal pair in the devfs namespace, which
/// the index of a pair offsets, above every fixed devfs inode identifier.
const PTS_INODE_BASE: ino_t = 0x100;

//==================================================================================================
// Enumerations
//==================================================================================================

/// Device identifiers for synthetic filesystems.
#[repr(u64)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FilesystemDeviceId {
    /// The regular VFS file namespace.
    Vfs = 1,
    /// The unnamed-pipe filesystem.
    PipeFs = 2,
    /// The seeded console streams.
    Console = 3,
    /// The synthetic device filesystem.
    DevFs = 4,
    /// The host-backed filesystem.
    HostFs = 5,
    /// The socket filesystem.
    SockFs = 6,
    /// The shared-memory filesystem.
    ShmFs = 7,
}

/// Fixed inode identifiers in the regular VFS namespace.
#[repr(u64)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VfsInodeId {
    /// Fallback inode used when the backing filesystem does not expose one.
    Fallback = 1,
}

/// Fixed inode identifiers in the hostfs namespace.
#[repr(u64)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HostFsInodeId {
    /// Fallback inode used because hostfsd does not expose host inode numbers.
    Fallback = 1,
}

/// Fixed inode identifiers in the devfs namespace.
#[repr(u64)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DevFsInodeId {
    /// The `/dev` directory.
    Directory = 1,
    /// The `/dev/null` device.
    Null = 2,
    /// The `/dev/tty` device.
    Tty = 3,
    /// The `/dev/console` device.
    Console = 4,
    /// The `/dev/stdin` descriptor alias.
    Stdin = 5,
    /// The `/dev/stdout` descriptor alias.
    Stdout = 6,
    /// The `/dev/stderr` descriptor alias.
    Stderr = 7,
    /// The `/dev/ptmx` pseudo-terminal multiplexer.
    Ptmx = 8,
    /// The `/dev/pts` directory of the pseudo-terminal slaves.
    PtsDirectory = 9,
}

/// Fixed inode identifiers in the console-stream namespace.
#[repr(u64)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConsoleInodeId {
    /// Standard input.
    Stdin = 1,
    /// Standard output.
    Stdout = 2,
    /// Standard error.
    Stderr = 3,
}

/// Character-device identifiers in the devfs namespace.
#[repr(u64)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DevFsCharacterDeviceId {
    /// The null device.
    Null = 1,
    /// The controlling-terminal device.
    Tty = 2,
    /// The system console device.
    Console = 3,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl From<FilesystemDeviceId> for dev_t {
    fn from(value: FilesystemDeviceId) -> Self {
        value as Self
    }
}

impl From<VfsInodeId> for ino_t {
    fn from(value: VfsInodeId) -> Self {
        value as Self
    }
}

impl From<HostFsInodeId> for ino_t {
    fn from(value: HostFsInodeId) -> Self {
        value as Self
    }
}

impl From<DevFsInodeId> for ino_t {
    fn from(value: DevFsInodeId) -> Self {
        value as Self
    }
}

impl From<ConsoleInodeId> for ino_t {
    fn from(value: ConsoleInodeId) -> Self {
        value as Self
    }
}

impl From<DevFsCharacterDeviceId> for dev_t {
    fn from(value: DevFsCharacterDeviceId) -> Self {
        value as Self
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Returns the inode identifier of the slave of the pseudo-terminal pair whose index is `index`.
pub fn pts_inode(index: u32) -> ino_t {
    PTS_INODE_BASE + ino_t::from(index)
}

//==================================================================================================
// Tests
//==================================================================================================

#[cfg(test)]
mod tests;
