// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use crate::{
    fd::{
        set_current_process,
        vfs_close,
        vfs_dup2,
        vfs_mkdir,
        vfs_open,
        vfs_pipe,
        vfs_rmdir,
        vfs_unlink,
        vfs_write,
    },
    process::{
        CURRENT_PID,
        PROCESSES,
    },
    state::{
        create_mount,
        mount_image,
        unmount,
        MIN_FAT_SIZE,
    },
    tests::{
        init_vfs,
        FORK_TEST_GUARD,
    },
};
use ::alloc::{
    boxed::Box,
    vec,
};
use ::core::sync::atomic::Ordering;
use ::sys::pm::ProcessIdentifier;
use ::sysapi::{
    fcntl::{
        file_access_mode::{
            O_RDONLY,
            O_RDWR,
        },
        file_creation_flags::{
            O_CREAT,
            O_DIRECTORY,
        },
    },
    sys_types::c_size_t,
};

//==================================================================================================
// Helpers
//==================================================================================================

/// Mount flags of a writable file system.
// The cast widens `c_ulong` (u32) on x86 but is an identity cast on x86_64 (c_ulong = u64).
#[cfg_attr(target_arch = "x86_64", allow(clippy::unnecessary_cast))]
const WRITABLE: u64 = ST_NOSUID as u64;

/// Mount flags of a read-only file system.
// The cast widens `c_ulong` (u32) on x86 but is an identity cast on x86_64 (c_ulong = u64).
#[cfg_attr(target_arch = "x86_64", allow(clippy::unnecessary_cast))]
const READ_ONLY: u64 = (ST_NOSUID | ST_RDONLY) as u64;

/// Forgets the state of a test process.
fn forget_process(pid: ProcessIdentifier) {
    PROCESSES.lock().remove(&pid);
    CURRENT_PID.store(0, Ordering::Relaxed);
}

/// Writes all of `data` to a descriptor, looping on short writes.
fn write_all(fd: c_int, data: &[u8]) {
    let mut written: usize = 0;
    while written < data.len() {
        let n: c_size_t = vfs_write(fd, &data[written..]).expect("write file");
        assert!(n > 0, "write should make progress");
        written += n as usize;
    }
}

/// Formats a FAT image that holds the non-empty file `data.txt` and the empty file `empty.txt`, and
/// leaks it.
fn leak_image_with_files() -> (*mut u8, usize) {
    let size: usize = MIN_FAT_SIZE;
    let ptr: *mut u8 = Box::leak(vec![0u8; size].into_boxed_slice()).as_mut_ptr();
    // SAFETY: The image is leaked, and nothing else uses it.
    let mut storage: ::fat32::RawMemoryStorage =
        unsafe { ::fat32::RawMemoryStorage::new(ptr, size).expect("valid storage") };
    ::fatfs::format_volume(&mut storage, ::fatfs::FormatVolumeOptions::new())
        .expect("format image");

    // Dropping the filesystem flushes it to the image.
    let fat: ::fat32::Fat = unsafe { ::fat32::Fat::from_memory(ptr, size).expect("valid fat") };
    let path = |name: &str| ::fat32::FatResolvedPath::new(String::from(name)).expect("valid path");
    let mut data = fat
        .create_new(&path("data.txt"), false, true)
        .expect("create data file");
    data.write(b"read-only").expect("write data file");
    fat.create_new(&path("empty.txt"), false, true)
        .expect("create empty file");
    (ptr, size)
}

/// Asserts that statistics describe a FAT filesystem that is mounted with the given flags.
fn assert_fat_statistics(stats: &FileSystemStatistics, flags: u64) {
    assert!(stats.f_frsize > 0, "a block should have a size");
    assert_eq!(stats.f_bsize, stats.f_frsize, "a block should be a cluster");
    assert!(stats.f_blocks > 0, "the filesystem should have blocks");
    assert!(stats.f_bfree <= stats.f_blocks, "free blocks should be blocks");
    assert_eq!(stats.f_bavail, stats.f_bfree, "every free block should be available");
    assert_eq!((stats.f_files, stats.f_ffree, stats.f_favail), (0, 0, 0), "FAT has no file nodes");
    assert_eq!(stats.f_fsid, FilesystemDeviceId::Vfs as u64, "fsid should be that of files");
    assert_eq!(stats.f_flag, flags, "unexpected mount flags");
    assert_eq!(stats.f_namemax, NAME_MAX as u64, "FAT names have up to NAME_MAX characters");
}

/// Asserts that statistics describe a file system without blocks.
fn assert_synthetic_statistics(stats: &FileSystemStatistics, device: FilesystemDeviceId) {
    let expected: FileSystemStatistics = FileSystemStatistics {
        f_bsize: SYNTHETIC_BLOCK_SIZE,
        f_frsize: SYNTHETIC_BLOCK_SIZE,
        f_fsid: device as u64,
        f_flag: WRITABLE,
        f_namemax: NAME_MAX as u64,
        ..FileSystemStatistics::default()
    };
    assert_eq!(*stats, expected, "unexpected statistics of {device:?}");
}

//==================================================================================================
// Unit Tests
//==================================================================================================

/// Tests that a path and the descriptors open on a file or a directory of a mount report the
/// statistics of the mount, which follow the clusters that its files take and give back.
#[test]
fn statvfs_reports_fat_mounts() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7430);
    set_current_process(pid);
    create_mount("/statvfs-rw", MIN_FAT_SIZE).expect("create mount");

    let mount: FileSystemStatistics = vfs_statvfs("/statvfs-rw").expect("statvfs mount");
    assert_fat_statistics(&mount, WRITABLE);

    let fd: c_int = vfs_open("/statvfs-rw/data.bin", O_RDWR | O_CREAT).expect("create file");
    assert_eq!(vfs_fstatvfs(fd), Ok(mount), "an empty file should take no block");
    write_all(fd, &vec![0xa5; 3 * mount.f_frsize as usize]);
    let written: FileSystemStatistics = vfs_fstatvfs(fd).expect("fstatvfs file");
    assert_eq!(written.f_bfree, mount.f_bfree - 3, "data should take three blocks");
    assert_eq!(written.f_blocks, mount.f_blocks, "the blocks should not change");
    assert_eq!(vfs_statvfs("/statvfs-rw/data.bin"), Ok(written), "path and descriptor differ");

    let directory: c_int = vfs_open("/statvfs-rw", O_RDONLY | O_DIRECTORY).expect("open directory");
    assert_eq!(vfs_fstatvfs(directory), Ok(written), "a directory should report its mount");

    vfs_close(fd).expect("close file");
    vfs_unlink("/statvfs-rw/data.bin").expect("unlink file");
    assert_eq!(vfs_statvfs("/statvfs-rw"), Ok(mount), "unlink should give the blocks back");
    assert_eq!(vfs_fstatvfs(directory), Ok(mount), "a directory should report its mount");

    vfs_close(directory).expect("close directory");
    unmount("/statvfs-rw").expect("unmount");
    forget_process(pid);
}

/// Tests that an open directory reports the mount that it is opened from, even once another mount
/// covers its path.
#[test]
fn fstatvfs_reports_mount_of_open_directory() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7435);
    set_current_process(pid);
    create_mount("/statvfs-base", 2 * MIN_FAT_SIZE).expect("create mount");
    vfs_mkdir("/statvfs-base/sub").expect("create directory");
    let base: FileSystemStatistics = vfs_statvfs("/statvfs-base/sub").expect("statvfs directory");
    let directory: c_int =
        vfs_open("/statvfs-base/sub", O_RDONLY | O_DIRECTORY).expect("open directory");

    create_mount("/statvfs-base/sub", MIN_FAT_SIZE).expect("mount over the directory");
    let cover: FileSystemStatistics = vfs_statvfs("/statvfs-base/sub").expect("statvfs cover");
    assert_ne!(cover.f_blocks, base.f_blocks, "the covering mount should be smaller");
    assert_eq!(vfs_fstatvfs(directory), Ok(base), "the directory should report its mount");

    vfs_close(directory).expect("close directory");
    unmount("/statvfs-base/sub").expect("unmount the covering mount");
    vfs_rmdir("/statvfs-base/sub").expect("remove directory");
    unmount("/statvfs-base").expect("unmount");
    forget_process(pid);
}

/// Tests that a read-only mount, and the read-only handles of its files, report it read-only.
#[test]
fn statvfs_reports_read_only_mounts() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7431);
    set_current_process(pid);
    let (ptr, size): (*mut u8, usize) = leak_image_with_files();
    // SAFETY: The image is leaked, and nothing else uses it.
    unsafe { mount_image("/statvfs-ro", ptr, size, true) }.expect("mount read-only image");

    let mount: FileSystemStatistics = vfs_statvfs("/statvfs-ro").expect("statvfs mount");
    assert_fat_statistics(&mount, READ_ONLY);
    assert!(mount.f_bfree < mount.f_blocks, "the data file should take a block");

    // The data file is read in place, and the empty file through a read-only handle.
    for name in ["/statvfs-ro/data.txt", "/statvfs-ro/empty.txt"] {
        let fd: c_int = vfs_open(name, O_RDONLY).expect("open file");
        assert_eq!(vfs_fstatvfs(fd), Ok(mount), "{name} should report its mount");
        assert_eq!(vfs_statvfs(name), Ok(mount), "{name} should report its mount");
        vfs_close(fd).expect("close file");
    }
    forget_process(pid);
}

/// Tests that a path that names no entry, and a descriptor that is not open, have no file system.
#[test]
fn statvfs_rejects_missing_entries() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7432);
    set_current_process(pid);
    create_mount("/statvfs-missing", MIN_FAT_SIZE).expect("create mount");
    let fd: c_int = vfs_open("/statvfs-missing/file", O_RDWR | O_CREAT).expect("create file");
    vfs_close(fd).expect("close file");

    assert_eq!(vfs_statvfs(""), Err(Fat32Error::NotFound));
    assert_eq!(vfs_statvfs("/statvfs-missing/none"), Err(Fat32Error::NotFound));
    assert_eq!(vfs_statvfs("/statvfs-missing/file/"), Err(Fat32Error::NotADirectory));
    assert_eq!(vfs_statvfs("/dev/missing"), Err(Fat32Error::NotFound));
    assert_eq!(vfs_fstatvfs(-1), Err(Fat32Error::InvalidFd));
    assert_eq!(vfs_fstatvfs(fd), Err(Fat32Error::InvalidFd), "a closed descriptor names no file");

    vfs_unlink("/statvfs-missing/file").expect("unlink file");
    unmount("/statvfs-missing").expect("unmount");
    forget_process(pid);
}

/// Tests that devices and pipes report file systems without blocks.
#[test]
fn statvfs_reports_file_systems_without_blocks() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7433);
    set_current_process(pid);

    for path in ["/dev", "/dev/null"] {
        let stats: FileSystemStatistics = vfs_statvfs(path).expect("statvfs device");
        assert_synthetic_statistics(&stats, FilesystemDeviceId::DevFs);
    }
    let null: c_int = vfs_open("/dev/null", O_RDWR).expect("open /dev/null");
    let devices: c_int = vfs_open("/dev", O_RDONLY | O_DIRECTORY).expect("open /dev");
    for fd in [null, devices] {
        let stats: FileSystemStatistics = vfs_fstatvfs(fd).expect("fstatvfs device");
        assert_synthetic_statistics(&stats, FilesystemDeviceId::DevFs);
    }

    let (read_end, write_end): (c_int, c_int) = vfs_pipe().expect("create pipe");
    for fd in [read_end, write_end] {
        let stats: FileSystemStatistics = vfs_fstatvfs(fd).expect("fstatvfs pipe");
        assert_synthetic_statistics(&stats, FilesystemDeviceId::PipeFs);
    }

    for fd in [null, devices, read_end, write_end] {
        vfs_close(fd).expect("close descriptor");
    }
    forget_process(pid);
}

/// Tests that a standard descriptor alias reports the file system of the descriptor that it names.
#[test]
fn statvfs_follows_descriptor_aliases() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7434);
    set_current_process(pid);
    create_mount("/statvfs-alias", MIN_FAT_SIZE).expect("create mount");
    let mount: FileSystemStatistics = vfs_statvfs("/statvfs-alias").expect("statvfs mount");

    let fd: c_int = vfs_open("/statvfs-alias/file", O_RDWR | O_CREAT).expect("create file");
    assert_eq!(vfs_dup2(fd, 1), Ok(1), "redirect the standard output");
    assert_eq!(vfs_statvfs("/dev/stdout"), Ok(mount), "the alias should report the file");
    assert_eq!(vfs_statvfs("/dev/stdout/"), Err(Fat32Error::NotADirectory));
    vfs_close(1).expect("close the standard output");
    assert_eq!(vfs_statvfs("/dev/stdout"), Err(Fat32Error::NotFound), "closed alias");

    vfs_close(fd).expect("close file");
    vfs_unlink("/statvfs-alias/file").expect("unlink file");
    unmount("/statvfs-alias").expect("unmount");
    forget_process(pid);
}

/// Tests that the statistics of a FAT filesystem take the flags of its mount.
#[test]
fn fat_statistics_follow_mount_flags() {
    let stats: FatStats = FatStats {
        cluster_size: 2048,
        total_clusters: 100,
        free_clusters: 40,
    };
    let expected: FileSystemStatistics = FileSystemStatistics {
        f_bsize: 2048,
        f_frsize: 2048,
        f_blocks: 100,
        f_bfree: 40,
        f_bavail: 40,
        f_fsid: FilesystemDeviceId::Vfs as u64,
        f_flag: WRITABLE,
        f_namemax: NAME_MAX as u64,
        ..FileSystemStatistics::default()
    };
    assert_eq!(fat_statistics(stats, false), expected);
    let read_only: FileSystemStatistics = FileSystemStatistics {
        f_flag: READ_ONLY,
        ..expected
    };
    assert_eq!(fat_statistics(stats, true), read_only);
}
