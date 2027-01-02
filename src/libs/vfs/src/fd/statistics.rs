// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! File-system statistics of paths and descriptors.

//==================================================================================================
// Imports
//==================================================================================================

use super::{
    alias_lookup_error,
    descriptor_alias,
    entry_arc,
};
use crate::{
    descriptor::VfsFileHandle,
    filesystem::{
        self,
        VfsResolvedPath,
    },
    identifiers::FilesystemDeviceId,
    mount::{
        Mount,
        MountId,
    },
    path::{
        AnchoredPath,
        ResolvedPath,
    },
    process::OpenFile,
    state::{
        self,
        VfsState,
    },
};
use ::alloc::string::String;
use ::fat32::{
    Fat32Error,
    FatStats,
};
use ::sysapi::{
    fcntl::atflags::AT_FDCWD,
    ffi::c_int,
    limits::NAME_MAX,
    sys_statvfs::{
        FileSystemStatistics,
        ST_NOSUID,
        ST_RDONLY,
    },
};

//==================================================================================================
// Constants
//==================================================================================================

/// Block size that a file system without blocks reports, as the pseudo file systems of Linux do.
const SYNTHETIC_BLOCK_SIZE: u64 = 4096;

//==================================================================================================
// Structures
//==================================================================================================

/// The file system that holds the file that a descriptor is open on.
enum DescriptorFileSystem {
    /// A local mount.
    Mount(MountId),
    /// A file system without blocks, named by the device that its files report.
    Synthetic(FilesystemDeviceId),
}

//==================================================================================================
// Public Functions
//==================================================================================================

/// Gets the statistics of the file system that holds a path.
///
/// # Description
///
/// The path must name an existing entry. A path of a local mount reports the statistics of the FAT
/// filesystem of the mount, and a path of devfs those of devfs, which has no blocks. A standard
/// descriptor alias, such as `/dev/stdout`, reports the statistics of the file system that holds
/// the file that the descriptor is open on, as [`vfs_fstatvfs()`] does.
///
/// # Parameters
///
/// - `path`: The path, relative to the working directory of the current process if it is not
///   absolute.
///
/// # Returns
///
/// The statistics of the file system.
///
/// # Errors
///
/// - [`Fat32Error::NotFound`] if the path names no entry, or a descriptor that is not open.
/// - [`Fat32Error::NotADirectory`] if the path ends with a separator and does not name a directory.
/// - [`Fat32Error::NotSupported`] if the path is a standard descriptor alias that names a
///   descriptor of the host filesystem.
/// - Any other error that the resolution of the path reports.
pub fn vfs_statvfs(path: &str) -> Result<FileSystemStatistics, Fat32Error> {
    statvfs_anchored(AnchoredPath::new(AT_FDCWD, String::from(path))?)
}

/// Gets the statistics of the file system that holds an already-resolved path.
///
/// See [`vfs_statvfs()`].
pub fn vfs_statvfs_resolved(path: ResolvedPath) -> Result<FileSystemStatistics, Fat32Error> {
    statvfs_anchored(AnchoredPath::new(AT_FDCWD, path.into_string())?)
}

/// Gets the statistics of the file system that holds the file that a descriptor is open on.
///
/// # Description
///
/// A file or a directory of a local mount reports the statistics of the FAT filesystem of the
/// mount that it is opened from, even if it was removed since, or if another mount covers its path
/// now. A device, a pipe, a socket or a console stream reports those of its file system, which has
/// no blocks.
///
/// # Parameters
///
/// - `fd`: The descriptor.
///
/// # Returns
///
/// The statistics of the file system.
///
/// # Errors
///
/// - [`Fat32Error::InvalidFd`] if `fd` is not an open descriptor of the current process.
/// - [`Fat32Error::NotFound`] if `fd` is open on a directory whose mount was removed.
/// - [`Fat32Error::NotSupported`] if `fd` is open on the host filesystem, whose statistics only the
///   host filesystem daemon has.
pub fn vfs_fstatvfs(fd: c_int) -> Result<FileSystemStatistics, Fat32Error> {
    let file: OpenFile = entry_arc(fd)?;
    open_file_statistics(&file)
}

//==================================================================================================
// Private Functions
//==================================================================================================

/// Gets the statistics of the file system that holds a path whose descriptor provenance has already
/// been captured.
fn statvfs_anchored(path: AnchoredPath) -> Result<FileSystemStatistics, Fat32Error> {
    let path: VfsResolvedPath = VfsResolvedPath::new(path)?;
    if let Some(target) = descriptor_alias(&path) {
        let file: OpenFile = entry_arc(target).map_err(alias_lookup_error)?;
        if path.has_trailing_separator() && !file.lock().handle.is_dir() {
            return Err(Fat32Error::NotADirectory);
        }
        return open_file_statistics(&file);
    }
    if path.device().is_some() {
        // No mount serves a path of devfs, so looking it up takes no lock.
        filesystem::stat(&path)?;
        return Ok(synthetic_statistics(FilesystemDeviceId::DevFs));
    }
    let mount_id: MountId = path.mount_id()?;
    state::with_state(|state: &mut VfsState| {
        filesystem::stat_locked(state, &path)?;
        mount_statistics(state, mount_id)
    })
}

/// Gets the statistics of the file system that holds the file of an open file description.
fn open_file_statistics(file: &OpenFile) -> Result<FileSystemStatistics, Fat32Error> {
    // The lock of the open file description is released before the lock of the VFS state is taken.
    let file_system: DescriptorFileSystem = {
        let entry = file.lock();
        match &entry.handle {
            VfsFileHandle::Fat32(file) => DescriptorFileSystem::Mount(file.mount_id()),
            VfsFileHandle::Fat32ReadOnly(file) => DescriptorFileSystem::Mount(file.mount_id()),
            VfsFileHandle::DirectRead(handle) => {
                DescriptorFileSystem::Mount(handle.mount_id().ok_or(Fat32Error::NotSupported)?)
            },
            VfsFileHandle::Directory(directory) => match directory.mount_id() {
                Some(mount_id) => DescriptorFileSystem::Mount(mount_id),
                // No mount serves a directory of devfs.
                None => DescriptorFileSystem::Synthetic(FilesystemDeviceId::DevFs),
            },
            VfsFileHandle::HostFs(_) => return Err(Fat32Error::NotSupported),
            VfsFileHandle::Null(_) | VfsFileHandle::Terminal(_) | VfsFileHandle::Pty(_) => {
                DescriptorFileSystem::Synthetic(FilesystemDeviceId::DevFs)
            },
            VfsFileHandle::Pipe(_) => DescriptorFileSystem::Synthetic(FilesystemDeviceId::PipeFs),
            VfsFileHandle::Console(_) => {
                DescriptorFileSystem::Synthetic(FilesystemDeviceId::Console)
            },
            VfsFileHandle::Socket(_) => DescriptorFileSystem::Synthetic(FilesystemDeviceId::SockFs),
            VfsFileHandle::SharedMemory(_) => {
                DescriptorFileSystem::Synthetic(FilesystemDeviceId::ShmFs)
            },
        }
    };
    match file_system {
        DescriptorFileSystem::Mount(mount_id) => {
            state::with_state(|state: &mut VfsState| mount_statistics(state, mount_id))
        },
        DescriptorFileSystem::Synthetic(device) => Ok(synthetic_statistics(device)),
    }
}

/// Gets the statistics of a local mount, in the critical section of the caller.
///
/// # Errors
///
/// - [`Fat32Error::NotFound`] if the mount was removed.
/// - Any error that [`Fat::stats()`](::fat32::Fat::stats) returns.
fn mount_statistics(
    state: &mut VfsState,
    mount_id: MountId,
) -> Result<FileSystemStatistics, Fat32Error> {
    let mount: &Mount = state
        .vfs()
        .get_mount_by_id(mount_id)
        .ok_or(Fat32Error::NotFound)?;
    let stats: FatStats = mount.fat().stats()?;
    Ok(fat_statistics(stats, mount.readonly()))
}

/// Converts the statistics of a FAT filesystem.
///
/// A block is a cluster, every free cluster is available, and the file-node counts are zero, as
/// FAT has no file nodes.
fn fat_statistics(stats: FatStats, readonly: bool) -> FileSystemStatistics {
    let cluster_size: u64 = u64::from(stats.cluster_size);
    let free_clusters: u64 = u64::from(stats.free_clusters);
    FileSystemStatistics {
        f_bsize: cluster_size,
        f_frsize: cluster_size,
        f_blocks: u64::from(stats.total_clusters),
        f_bfree: free_clusters,
        f_bavail: free_clusters,
        f_fsid: FilesystemDeviceId::Vfs as u64,
        f_flag: mount_flags(readonly),
        f_namemax: NAME_MAX as u64,
        ..FileSystemStatistics::default()
    }
}

/// Returns the statistics of a file system without blocks or file nodes.
fn synthetic_statistics(device: FilesystemDeviceId) -> FileSystemStatistics {
    FileSystemStatistics {
        f_bsize: SYNTHETIC_BLOCK_SIZE,
        f_frsize: SYNTHETIC_BLOCK_SIZE,
        f_fsid: device as u64,
        f_flag: mount_flags(false),
        f_namemax: NAME_MAX as u64,
        ..FileSystemStatistics::default()
    }
}

/// Returns the mount flags of a file system.
// The casts widen `c_ulong` (u32) on x86 but are identity casts on x86_64 (c_ulong = u64).
#[cfg_attr(target_arch = "x86_64", allow(clippy::unnecessary_cast))]
fn mount_flags(readonly: bool) -> u64 {
    // Nanvix has no set-user-ID or set-group-ID semantics, so every file system ignores the bits.
    let flags: u64 = ST_NOSUID as u64;
    if readonly {
        flags | ST_RDONLY as u64
    } else {
        flags
    }
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests;
