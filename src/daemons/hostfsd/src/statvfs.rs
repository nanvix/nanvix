// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Statistics of host file systems.

use ::hostfs_api::{
    STATVFS_READ_ONLY,
    StatVfsFilesResponse,
    StatVfsResponse,
};
use std::{
    fs::File,
    io,
    path::Path,
};

/// Statistics of a host file system, as the two responses to a statistics request carry them.
pub(crate) type HostStatVfs = (StatVfsResponse, StatVfsFilesResponse);

/// Converts a host value into a 32-bit field, saturating it if it does not fit.
fn narrow<T: TryInto<u32>>(value: T) -> u32 {
    value.try_into().unwrap_or(u32::MAX)
}

/// Gets the statistics of the file system that holds a path.
#[cfg(unix)]
pub(crate) fn of_path(path: &Path) -> io::Result<HostStatVfs> {
    use std::{
        ffi::CString,
        os::unix::ffi::OsStrExt,
    };
    let path: CString = CString::new(path.as_os_str().as_bytes())?;
    let mut stats: std::mem::MaybeUninit<::libc::statvfs> = std::mem::MaybeUninit::uninit();
    // SAFETY: `path` is null-terminated, and `stats` has room for a `statvfs`.
    if unsafe { ::libc::statvfs(path.as_ptr(), stats.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `statvfs()` succeeded, so it filled `stats`.
    let stats: ::libc::statvfs = unsafe { stats.assume_init() };
    Ok(convert(&stats))
}

/// Gets the statistics of the file system that holds an open file, which `path` named when it was
/// opened.
#[cfg(unix)]
pub(crate) fn of_file(file: &File, _path: &Path) -> io::Result<HostStatVfs> {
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

/// Gets the statistics of the file system that holds a path.
///
/// Windows reports the clusters of the volume, whatever the quota of the caller, and the clusters
/// that the caller may still use. It does not count file nodes, so the file-node counts are zero,
/// as for the FAT volumes of the guest.
#[cfg(windows)]
pub(crate) fn of_path(path: &Path) -> io::Result<HostStatVfs> {
    use std::{
        os::windows::ffi::OsStrExt,
        ptr,
    };
    use windows_sys::{
        Win32::Storage::FileSystem::{
            DISK_SPACE_INFORMATION,
            GetDiskSpaceInformationW,
            GetVolumeInformationW,
            GetVolumePathNameW,
        },
        core::{
            BOOL,
            HRESULT,
        },
    };
    /// Flag of a read-only volume (`FILE_READ_ONLY_VOLUME` of the Windows SDK).
    const FILE_READ_ONLY_VOLUME: u32 = 0x0008_0000;
    let check = |result: BOOL| {
        if result == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    };

    let path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // The root of a volume is no longer than the paths of its files, plus a trailing separator.
    let mut root: Vec<u16> = vec![0; path.len() + 1];
    let root_length: u32 = u32::try_from(root.len()).map_err(io::Error::other)?;
    let mut space: DISK_SPACE_INFORMATION = DISK_SPACE_INFORMATION::default();
    let (mut namemax, mut volume_flags): (u32, u32) = (0, 0);
    // SAFETY: The strings are null-terminated, and every output pointer is valid for writes.
    let result: HRESULT = unsafe {
        check(GetVolumePathNameW(path.as_ptr(), root.as_mut_ptr(), root_length))?;
        check(GetVolumeInformationW(
            root.as_ptr(),
            ptr::null_mut(),
            0,
            ptr::null_mut(),
            &mut namemax,
            &mut volume_flags,
            ptr::null_mut(),
            0,
        ))?;
        GetDiskSpaceInformationW(root.as_ptr(), &mut space)
    };
    if result < 0 {
        let message: String = format!("GetDiskSpaceInformationW() failed (result={result:#x})");
        return Err(io::Error::other(message));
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

/// Gets the statistics of the file system that holds an open file, which `path` named when it was
/// opened.
///
/// Windows has no query of the free space of the volume of a handle, so this queries the path.
#[cfg(windows)]
pub(crate) fn of_file(_file: &File, path: &Path) -> io::Result<HostStatVfs> {
    of_path(path)
}
