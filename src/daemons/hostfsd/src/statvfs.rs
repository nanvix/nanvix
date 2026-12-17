// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Statistics of host file systems.
//!
//! The statistics come from a handle to the object whose file system they describe: the handle of
//! a descriptor, or the one that a confined lookup holds, so the host resolves no path.

use ::hostfs_api::{
    STATVFS_READ_ONLY,
    StatVfsFilesResponse,
    StatVfsResponse,
};
use std::{
    fs::File,
    io,
};

/// Statistics of a host file system, as the two responses to a statistics request carry them.
pub(crate) type HostStatVfs = (StatVfsResponse, StatVfsFilesResponse);

/// Block size that a synthetic directory reports, as the pseudo file systems of Linux do.
const SYNTHETIC_BLOCK_SIZE: u32 = 4096;

/// Maximum filename length that a synthetic directory reports.
const SYNTHETIC_NAME_MAX: u32 = 255;

/// Returns the statistics of a synthetic directory of the namespace: a read-only file system
/// without blocks or file nodes.
pub(crate) fn synthetic() -> HostStatVfs {
    (
        StatVfsResponse {
            status: 0,
            frsize: u64::from(SYNTHETIC_BLOCK_SIZE),
            ..StatVfsResponse::default()
        },
        StatVfsFilesResponse {
            bsize: SYNTHETIC_BLOCK_SIZE,
            namemax: SYNTHETIC_NAME_MAX,
            flags: STATVFS_READ_ONLY,
            ..StatVfsFilesResponse::default()
        },
    )
}

/// Marks `stats` read-only if `read_only` is set: a read-only mount reports its host file system as
/// read-only, whatever the host reports.
pub(crate) fn mark_read_only((blocks, mut files): HostStatVfs, read_only: bool) -> HostStatVfs {
    if read_only {
        files.flags |= STATVFS_READ_ONLY;
    }
    (blocks, files)
}

/// Converts a host value into a 32-bit field, saturating it if it does not fit.
fn narrow<T: TryInto<u32>>(value: T) -> u32 {
    value.try_into().unwrap_or(u32::MAX)
}

/// Gets the statistics of the file system that holds the object that `file` refers to, which may
/// be a path descriptor (Linux supports `fstatvfs()` on those since 3.12).
#[cfg(unix)]
pub(crate) fn of_file(file: &File) -> io::Result<HostStatVfs> {
    use std::os::unix::io::AsRawFd;
    let mut stats: std::mem::MaybeUninit<::libc::statvfs> = std::mem::MaybeUninit::uninit();
    // SAFETY: The descriptor is open, and `stats` has room for a `statvfs`.
    if unsafe { ::libc::fstatvfs(file.as_raw_fd(), stats.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fstatvfs()` succeeded, so it filled `stats`.
    let stats: ::libc::statvfs = unsafe { stats.assume_init() };
    Ok(convert(&stats))
}

/// Converts the statistics that `statvfs()` reports.
#[cfg(unix)]
fn convert(stats: &::libc::statvfs) -> HostStatVfs {
    /// Widens a host count into 64 bits.
    fn widen<T: Into<u64>>(value: T) -> u64 {
        value.into()
    }
    let read_only: bool = stats.f_flag & ::libc::ST_RDONLY != 0;
    (
        StatVfsResponse {
            status: 0,
            frsize: widen(stats.f_frsize),
            blocks: widen(stats.f_blocks),
            bfree: widen(stats.f_bfree),
            bavail: widen(stats.f_bavail),
        },
        StatVfsFilesResponse {
            files: widen(stats.f_files),
            ffree: widen(stats.f_ffree),
            favail: widen(stats.f_favail),
            bsize: narrow(stats.f_bsize),
            namemax: narrow(stats.f_namemax),
            flags: if read_only { STATVFS_READ_ONLY } else { 0 },
        },
    )
}

/// Gets the statistics of the file system that holds the object that `file` refers to.
///
/// Windows reports the clusters of the volume, whatever the quota of the caller, and the clusters
/// that the caller may still use, as `GetDiskSpaceInformationW()` reports them for a path. It does
/// not count file nodes, so the file-node counts are zero, as for the FAT volumes of the guest.
#[cfg(windows)]
pub(crate) fn of_file(file: &File) -> io::Result<HostStatVfs> {
    use std::{
        mem,
        os::windows::io::AsRawHandle,
        ptr,
    };
    use windows_sys::{
        Wdk::{
            Storage::FileSystem::{
                FileFsFullSizeInformationEx,
                NtQueryVolumeInformationFile,
            },
            System::SystemServices::FILE_FS_FULL_SIZE_INFORMATION_EX,
        },
        Win32::{
            Foundation::RtlNtStatusToDosError,
            Storage::FileSystem::GetVolumeInformationByHandleW,
            System::IO::IO_STATUS_BLOCK,
        },
    };
    /// Flag of a read-only volume (`FILE_READ_ONLY_VOLUME` of the Windows SDK).
    const FILE_READ_ONLY_VOLUME: u32 = 0x0008_0000;

    let (mut namemax, mut volume_flags): (u32, u32) = (0, 0);
    // SAFETY: `file` is an open handle, and every output pointer is valid for writes.
    let succeeded: i32 = unsafe {
        GetVolumeInformationByHandleW(
            file.as_raw_handle(),
            ptr::null_mut(),
            0,
            ptr::null_mut(),
            &mut namemax,
            &mut volume_flags,
            ptr::null_mut(),
            0,
        )
    };
    if succeeded == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut space: FILE_FS_FULL_SIZE_INFORMATION_EX = FILE_FS_FULL_SIZE_INFORMATION_EX::default();
    let mut status_block: IO_STATUS_BLOCK = IO_STATUS_BLOCK::default();
    // SAFETY: `file` is an open handle, and `space` is valid for writes of its size.
    let status: i32 = unsafe {
        NtQueryVolumeInformationFile(
            file.as_raw_handle(),
            &mut status_block,
            (&raw mut space).cast(),
            mem::size_of_val(&space) as u32,
            FileFsFullSizeInformationEx,
        )
    };
    if status < 0 {
        // SAFETY: the conversion only reads its argument.
        let error: u32 = unsafe { RtlNtStatusToDosError(status) };
        return Err(io::Error::from_raw_os_error(error as i32));
    }
    let frsize: u64 = u64::from(space.SectorsPerAllocationUnit) * u64::from(space.BytesPerSector);
    if frsize == 0 {
        return Err(io::Error::other("volume reports no cluster size"));
    }
    let read_only: bool = volume_flags & FILE_READ_ONLY_VOLUME != 0;
    Ok((
        StatVfsResponse {
            status: 0,
            frsize,
            blocks: space.ActualTotalAllocationUnits,
            bfree: space.ActualAvailableAllocationUnits,
            // The caller cannot use more than the volume has free.
            bavail: space
                .CallerAvailableAllocationUnits
                .min(space.ActualAvailableAllocationUnits),
        },
        StatVfsFilesResponse {
            bsize: narrow(frsize),
            namemax,
            flags: if read_only { STATVFS_READ_ONLY } else { 0 },
            ..StatVfsFilesResponse::default()
        },
    ))
}
