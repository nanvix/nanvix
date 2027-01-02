// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use crate::{
    process::CURRENT_PID,
    tests::{
        init_vfs,
        open_file_count,
        state_locks,
        FORK_TEST_GUARD,
    },
};
use ::config::fds::MAX_OPEN_FDS;
use ::sysapi::{
    fcntl::{
        file_access_mode,
        file_descriptor_flags::{
            FD_CLOEXEC,
            FD_CLOFORK,
        },
    },
    sys_resource::{
        rlim_t,
        RLIMIT_CORE,
    },
};

// -- Device namespace tests -------------------------------------------------

#[test]
fn sync_flags_survive_status_updates() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7411);
    set_current_process(pid);
    let flags: c_int = file_access_mode::O_RDWR | file_status_flags::O_SYNC;
    for fd in [
        vfs_open("/dev/null", flags).expect("open null"),
        vfs_alloc_hostfs(77, false, None, flags).expect("allocate host descriptor"),
    ] {
        let duplicate: c_int = vfs_dup(fd).expect("duplicate descriptor");
        vfs_fcntl(fd, file_control_request::F_SETFL, file_status_flags::O_NONBLOCK)
            .expect("set nonblocking");
        assert_eq!(
            vfs_fcntl(duplicate, file_control_request::F_GETFL, 0),
            Ok(flags | file_status_flags::O_NONBLOCK)
        );
        vfs_fcntl(fd, file_control_request::F_SETFL, 0).expect("clear nonblocking");
        assert_eq!(vfs_fcntl(duplicate, file_control_request::F_GETFL, 0), Ok(flags));
        vfs_close(duplicate).expect("close duplicate");
        vfs_close(fd).expect("close descriptor");
    }
    forget_processes(&[pid]);
}

#[test]
fn execute_search_access_modes() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7410);
    set_current_process(pid);
    crate::state::create_mount("/open-modes", crate::state::MIN_FAT_SIZE).expect("create mount");
    let file: c_int =
        vfs_open("/open-modes/file", file_access_mode::O_WRONLY | file_creation_flags::O_CREAT)
            .expect("create file");
    vfs_close(file).expect("close file");
    assert_eq!(
        vfs_open("/open-modes/file", file_access_mode::O_EXEC),
        Err(Fat32Error::PermissionDenied)
    );
    let create_flags: c_int = file_access_mode::O_EXEC | file_creation_flags::O_CREAT;
    let fd: c_int = vfs_open("/open-modes/created", create_flags).expect("create execute-only");
    assert_eq!(vfs_read(fd, &mut [0; 1]), Err(Fat32Error::InvalidFd));
    vfs_close(fd).expect("close created file");
    assert_eq!(vfs_open("/open-modes/created", create_flags), Err(Fat32Error::PermissionDenied));
    assert_eq!(
        vfs_open("/open-modes/created", create_flags | file_creation_flags::O_EXCL),
        Err(Fat32Error::AlreadyExists)
    );
    for fd in [
        vfs_open("/dev", file_access_mode::O_SEARCH).expect("search dev"),
        vfs_open("/open-modes", file_access_mode::O_SEARCH).expect("search mount"),
        vfs_alloc_hostfs(77, true, Some(String::from("/host-search")), file_access_mode::O_SEARCH)
            .expect("search host directory"),
    ] {
        assert_eq!(vfs_fcntl(fd, file_control_request::F_GETFL, 0), Ok(file_access_mode::O_SEARCH));
        vfs_fcntl(fd, file_control_request::F_SETFL, file_status_flags::O_NONBLOCK)
            .expect("set nonblocking");
        let duplicate: c_int = vfs_dup(fd).expect("duplicate search descriptor");
        assert_eq!(
            vfs_fcntl(duplicate, file_control_request::F_GETFL, 0),
            Ok(file_access_mode::O_SEARCH | file_status_flags::O_NONBLOCK)
        );
        assert!(matches!(vfs_getdents(duplicate, 1), Err(Fat32Error::InvalidFd)));
        assert_eq!(vfs_read(duplicate, &mut [0; 1]), Err(Fat32Error::InvalidFd));
        assert_eq!(vfs_pread(duplicate, &mut [0; 1], 0), Err(Fat32Error::InvalidFd));
        assert_eq!(vfs_write(duplicate, b"x"), Err(Fat32Error::InvalidFd));
        // vfsd asks hostfsd for the current path of a hostfs directory.
        match vfs_hostfs_search_directory(fd) {
            Some(remote_fd) => assert_eq!(remote_fd, 77),
            None => vfs_fchdir(fd).expect("search descriptor is usable by fchdir"),
        }
        vfs_close(duplicate).expect("close duplicate");
        vfs_close(fd).expect("close search descriptor");
    }
    assert_eq!(vfs_getcwd().expect("cwd"), "/open-modes");
    vfs_chdir("/").expect("restore cwd");
    crate::state::unmount("/open-modes").expect("unmount");
    forget_processes(&[pid]);
}

/// Tests pathname metadata and enumeration for the synthetic `/dev` directory.
#[test]
fn devfs_directory() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7402);
    set_current_process(pid);

    let mut directory: ::sysapi::sys_stat::stat = ::sysapi::sys_stat::stat::default();
    let mut missing: ::sysapi::sys_stat::stat = ::sysapi::sys_stat::stat::default();
    vfs_stat("/dev", &mut directory).expect("stat /dev");
    assert_eq!(directory.st_mode & file_type::S_IFMT, file_type::S_IFDIR);
    assert_eq!(vfs_stat("/dev/missing", &mut missing), Err(Fat32Error::NotFound));
    assert_eq!(vfs_rmdir("/dev"), Err(Fat32Error::PermissionDenied));
    assert_eq!(vfs_unlink("/dev/missing"), Err(Fat32Error::NotFound));
    assert_eq!(vfs_mkdir("/dev"), Err(Fat32Error::AlreadyExists));
    assert_eq!(
        vfs_open(
            "/dev",
            file_access_mode::O_RDONLY | file_creation_flags::O_CREAT | file_creation_flags::O_EXCL,
        ),
        Err(Fat32Error::AlreadyExists)
    );
    assert_eq!(vfs_open("/dev", file_access_mode::O_WRONLY), Err(Fat32Error::NotAFile));
    assert_eq!(
        vfs_open("/dev", file_access_mode::O_WRONLY | file_creation_flags::O_TRUNC,),
        Err(Fat32Error::NotAFile)
    );
    assert_eq!(vfs_mkdir("/dev/hidden"), Err(Fat32Error::PermissionDenied));
    assert_eq!(vfs_mkdir("/dev/hidden/child"), Err(Fat32Error::NotFound));
    assert_eq!(
        vfs_open("/dev/hidden", file_access_mode::O_WRONLY | file_creation_flags::O_CREAT,),
        Err(Fat32Error::PermissionDenied)
    );
    assert_eq!(
        vfs_open("/dev/hidden/child", file_access_mode::O_WRONLY | file_creation_flags::O_CREAT,),
        Err(Fat32Error::NotFound)
    );
    assert!(crate::file::file_raw_region("/dev/hidden").is_none());
    let dev_path = filesystem::VfsResolvedPath::new(
        AnchoredPath::new(AT_FDCWD, String::from("/dev")).expect("anchor /dev"),
    )
    .expect("resolve /dev");
    assert_eq!(
        filesystem::set_times(&dev_path, Some(FAT_EPOCH_SECS), None),
        Err(Fat32Error::PermissionDenied)
    );
    let times: [timespec; 2] = [
        timespec {
            tv_sec: FAT_EPOCH_SECS,
            tv_nsec: 0,
        },
        timespec {
            tv_sec: FAT_EPOCH_SECS,
            tv_nsec: 0,
        },
    ];
    assert_eq!(
        vfs_utimensat(::sysapi::fcntl::atflags::AT_FDCWD, "/dev", &times, 0),
        Err(Fat32Error::PermissionDenied)
    );
    assert_eq!(vfs_rename("/dev", "/outside-dev"), Err(Fat32Error::PermissionDenied));

    let root: Vec<filesystem::DirEntry> = vfs_readdir("/").expect("read root");
    let dev: Vec<filesystem::DirEntry> = vfs_readdir("/dev").expect("read /dev");
    assert_eq!(root.iter().map(|entry| entry.name()).collect::<Vec<_>>(), ["dev"]);
    assert_eq!(root[0].inode(), directory.st_ino);
    assert_eq!(
        dev.iter().map(|entry| entry.name()).collect::<Vec<_>>(),
        ["null", "tty", "console", "ptmx", "pts", "stdin", "stdout", "stderr"]
    );
    assert!(dev[..4].iter().all(|entry| entry.is_character_device()));
    assert!(dev[4].is_dir());
    assert!(dev[5..].iter().all(|entry| entry.is_descriptor_alias()));

    let fd: c_int = vfs_open("/dev", file_access_mode::O_RDONLY).expect("open /dev");
    let mut opened: ::sysapi::sys_stat::stat = ::sysapi::sys_stat::stat::default();
    vfs_fstat(fd, &mut opened).expect("fstat /dev");
    assert_eq!(opened.st_dev, directory.st_dev);
    assert_eq!(opened.st_ino, directory.st_ino);
    let dents: Vec<::sysapi::dirent::posix_dent> = vfs_getdents(fd, 1).expect("getdents /dev");
    assert_eq!(dents.len(), 1);
    assert_eq!(dents[0].d_type, ::sysapi::dirent::dirent_file_type::DT_CHR);
    assert_eq!(dents[0].d_ino, dev[0].inode());
    let rest: Vec<::sysapi::dirent::posix_dent> =
        vfs_getdents(fd, dev.len()).expect("getdents rest of /dev");
    assert_eq!(rest.len(), dev.len() - 1);
    assert_eq!(rest[3].d_type, ::sysapi::dirent::dirent_file_type::DT_DIR);
    assert!(rest[4..]
        .iter()
        .all(|dent| dent.d_type == ::sysapi::dirent::dirent_file_type::DT_UNKNOWN));
    vfs_close(fd).expect("close /dev");
    forget_processes(&[pid]);
}

/// Tests that seeking a directory to its start rewinds its listing, which then reflects the current
/// entries of the directory, for local and host directories.
#[test]
fn directory_seek_to_start_rewinds_listing() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x742b);
    set_current_process(pid);
    crate::state::create_mount("/rewind", crate::state::MIN_FAT_SIZE).expect("create mount");
    let create = |path: &str| {
        let fd: c_int = vfs_open(path, file_access_mode::O_WRONLY | file_creation_flags::O_CREAT)
            .expect("create file");
        vfs_close(fd).expect("close file");
    };
    let list = |fd: c_int| -> Vec<String> {
        let mut names: Vec<String> = vfs_getdents(fd, 64)
            .expect("getdents")
            .iter()
            .map(|dent| {
                let len: usize = dent
                    .d_name
                    .iter()
                    .position(|&byte| byte == 0)
                    .expect("name end");
                String::from_utf8(dent.d_name[..len].to_vec()).expect("UTF-8 name")
            })
            .collect();
        names.sort();
        names
    };

    create("/rewind/a");
    let fd: c_int = vfs_open("/rewind", file_access_mode::O_RDONLY).expect("open directory");
    assert_eq!(list(fd), ["a"]);
    assert!(list(fd).is_empty(), "the listing should be at its end");

    // Querying the position does not rewind the listing.
    assert_eq!(vfs_lseek(fd, 0, file_seek::SEEK_CUR), Ok(0));
    assert!(list(fd).is_empty(), "a position query should not rewind the listing");

    // Seeking to the start rewinds the listing, which then includes the entry created since.
    create("/rewind/b");
    assert_eq!(vfs_lseek(fd, 0, file_seek::SEEK_SET), Ok(0));
    assert_eq!(list(fd), ["a", "b"]);

    // Duplicates share the listing position.
    let duplicate: c_int = vfs_dup(fd).expect("duplicate directory");
    assert!(list(duplicate).is_empty(), "a duplicate should share the listing position");
    assert_eq!(vfs_lseek(duplicate, 0, file_seek::SEEK_SET), Ok(0));
    assert_eq!(list(fd), ["a", "b"]);
    vfs_close(duplicate).expect("close duplicate");
    vfs_close(fd).expect("close directory");

    // Seeking a host directory to its start resets the listing cursor that vfsd keeps for it.
    let host: c_int =
        vfs_alloc_hostfs(77, true, Some(String::from("/host-rewind")), file_access_mode::O_RDONLY)
            .expect("allocate host directory");
    assert!(vfs_hostfs_set_readdir_offset(host, 3));
    assert_eq!(vfs_lseek(host, 0, file_seek::SEEK_CUR), Ok(0));
    assert_eq!(vfs_hostfs_readdir_offset(host), Some(3));
    assert_eq!(vfs_lseek(host, 0, file_seek::SEEK_SET), Ok(0));
    assert_eq!(vfs_hostfs_readdir_offset(host), Some(0));
    vfs_close(host).expect("close host directory");

    vfs_unlink("/rewind/a").expect("unlink a");
    vfs_unlink("/rewind/b").expect("unlink b");
    crate::state::unmount("/rewind").expect("unmount");
    forget_processes(&[pid]);
}

/// Tests null-device reads, writes, positioned I/O, and seeks.
#[test]
fn null_device_io() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7403);
    set_current_process(pid);

    let fd: c_int = vfs_open("/dev/null", file_access_mode::O_RDWR).expect("open null");
    assert_eq!(vfs_fcntl(fd, file_control_request::F_GETFL, 0), Ok(file_access_mode::O_RDWR));
    assert_eq!(vfs_write(fd, b"discarded"), Ok(9));
    assert_eq!(vfs_write(fd, b"again"), Ok(5));
    assert_eq!(vfs_pwrite(fd, b"positionless", 42), Ok(12));
    let mut data: [u8; 8] = [0; 8];
    assert_eq!(vfs_read(fd, &mut data), Ok(0));
    assert_eq!(vfs_pread(fd, &mut data, 42), Ok(0));
    assert_eq!(vfs_pread(fd, &mut data, -1), Err(Fat32Error::InvalidArgument));
    assert_eq!(vfs_pwrite(fd, b"rejected", -1), Err(Fat32Error::InvalidArgument));
    for whence in [
        file_seek::SEEK_SET,
        file_seek::SEEK_CUR,
        file_seek::SEEK_END,
    ] {
        assert_eq!(vfs_lseek(fd, 17, whence), Ok(0));
    }
    assert_eq!(vfs_lseek(fd, 0, -1), Err(Fat32Error::InvalidArgument));

    vfs_close(fd).expect("close null");
    forget_processes(&[pid]);
}

/// Tests null-device descriptor metadata against pathname metadata.
#[test]
fn null_device_fstat() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7404);
    set_current_process(pid);

    let fd: c_int = vfs_open("/dev/null", file_access_mode::O_RDONLY).expect("open null");
    let mut by_path: ::sysapi::sys_stat::stat = ::sysapi::sys_stat::stat::default();
    let mut by_fd: ::sysapi::sys_stat::stat = ::sysapi::sys_stat::stat::default();
    vfs_stat("/dev/null", &mut by_path).expect("stat null");
    vfs_fstat(fd, &mut by_fd).expect("fstat null");

    assert_eq!(by_fd.st_mode & file_type::S_IFMT, file_type::S_IFCHR);
    assert_eq!(by_fd.st_dev, by_path.st_dev);
    assert_eq!(by_fd.st_ino, by_path.st_ino);
    assert_eq!(by_fd.st_rdev, by_path.st_rdev);
    assert_eq!(by_fd.st_size, 0);
    assert_eq!(by_fd.st_blocks, 0);

    vfs_close(fd).expect("close null");
    forget_processes(&[pid]);
}

/// Tests null-device creation flags and access modes.
#[test]
fn null_device_open_modes() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7405);
    set_current_process(pid);
    let mut data: [u8; 8] = [0; 8];

    let flags: c_int =
        file_access_mode::O_WRONLY | file_creation_flags::O_CREAT | file_creation_flags::O_TRUNC;
    let write_fd: c_int = vfs_open("/dev/null", flags).expect("open null for writing");
    assert_eq!(
        vfs_fcntl(write_fd, file_control_request::F_GETFL, 0),
        Ok(file_access_mode::O_WRONLY)
    );
    assert_eq!(vfs_write(write_fd, b"discarded"), Ok(9));
    assert_eq!(vfs_read(write_fd, &mut data), Err(Fat32Error::InvalidFd));
    vfs_close(write_fd).expect("close write-only null");

    let read_fd: c_int = vfs_open("/dev/null", file_access_mode::O_RDONLY).expect("open null");
    assert_eq!(
        vfs_fcntl(read_fd, file_control_request::F_GETFL, 0),
        Ok(file_access_mode::O_RDONLY)
    );
    assert_eq!(vfs_write(read_fd, b"rejected"), Err(Fat32Error::InvalidFd));
    vfs_close(read_fd).expect("close read-only null");

    let exclusive_flags: c_int =
        file_access_mode::O_WRONLY | file_creation_flags::O_CREAT | file_creation_flags::O_EXCL;
    assert_eq!(vfs_open("/dev/null", exclusive_flags), Err(Fat32Error::AlreadyExists));
    assert_eq!(vfs_open("/dev/null", file_access_mode::O_EXEC), Err(Fat32Error::PermissionDenied));
    forget_processes(&[pid]);
}

/// Tests null-device polling and synchronization.
#[test]
fn null_device_poll_and_sync() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7406);
    set_current_process(pid);

    for mode in [file_access_mode::O_RDONLY, file_access_mode::O_WRONLY] {
        let fd: c_int = vfs_open("/dev/null", mode).expect("open null");
        let events: c_short = POLLIN | POLLOUT | POLLRDNORM | POLLWRNORM;
        assert_eq!(vfs_poll(fd, events), Ok(events));
        assert_eq!(vfs_fsync(fd), Err(Fat32Error::InvalidArgument));
        assert_eq!(vfs_ftruncate(fd, 0), Err(Fat32Error::InvalidArgument));
        vfs_close(fd).expect("close null");
    }
    forget_processes(&[pid]);
}

/// Tests directory requirements when opening the null device.
#[test]
fn null_device_path_errors() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7407);
    set_current_process(pid);

    let directory_flags: c_int = file_access_mode::O_RDONLY | file_creation_flags::O_DIRECTORY;
    assert_eq!(vfs_open("/dev/null", directory_flags), Err(Fat32Error::NotADirectory));
    assert_eq!(vfs_open("/dev/null/", file_access_mode::O_RDONLY), Err(Fat32Error::NotADirectory));
    forget_processes(&[pid]);
}

/// Tests typed FAT consumers through open, stat, cache, and mount-lifetime behavior.
#[test]
fn typed_fat_consumers_preserve_open_semantics() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x740a);
    set_current_process(pid);
    let mount: &str = "/typed-consumers";
    let cache_flush_mount: &str = "/typed-cache-flush";
    crate::state::create_mount(mount, crate::state::MIN_FAT_SIZE).expect("create mount");
    vfs_mkdir("/typed-consumers/dir").expect("create directory");
    let create_flags: c_int = file_access_mode::O_RDWR | file_creation_flags::O_CREAT;
    let file: c_int = vfs_open("/typed-consumers/file", create_flags).expect("create file");
    vfs_close(file).expect("close created file");

    let directory_flags: c_int = file_access_mode::O_RDONLY | file_creation_flags::O_DIRECTORY;
    assert_eq!(
        vfs_open("/typed-consumers/file/", file_access_mode::O_RDONLY),
        Err(Fat32Error::NotADirectory)
    );
    assert_eq!(vfs_open("/typed-consumers/file", directory_flags), Err(Fat32Error::NotADirectory));
    for path in ["/typed-consumers/dir/", "/typed-consumers/dir", mount] {
        let fd: c_int = vfs_open(path, file_access_mode::O_RDONLY).expect("open directory");
        vfs_close(fd).expect("close directory");
    }

    let mut root_stat: ::sysapi::sys_stat::stat = ::sysapi::sys_stat::stat::default();
    vfs_stat(mount, &mut root_stat).expect("stat mount root");
    assert_eq!(root_stat.st_mode & file_type::S_IFMT, file_type::S_IFDIR);

    crate::state::create_mount(cache_flush_mount, crate::state::MIN_FAT_SIZE)
        .expect("create cache-flush mount");
    let first = crate::file::stat("/typed-consumers/file").expect("stat cache miss");
    let after_miss: usize = crate::state::with_state(|state| Ok(state.vfs().resolve_cache_len()))
        .expect("read cache size");
    let second = crate::file::stat("/typed-consumers//./file").expect("stat cache hit");
    let after_hit: usize = crate::state::with_state(|state| Ok(state.vfs().resolve_cache_len()))
        .expect("read cache size");
    assert_eq!(first, second, "cache hit must preserve metadata");
    assert_eq!(after_miss, 1, "first resolution should populate one cache entry");
    assert_eq!(after_hit, after_miss, "equivalent path should reuse the cache entry");

    let file: c_int =
        vfs_open("/typed-consumers/file", file_access_mode::O_RDWR).expect("open tracked FAT file");
    assert_eq!(crate::state::unmount(mount), Err(Fat32Error::FileLocked));
    vfs_close(file).expect("close tracked FAT file");
    crate::state::unmount(mount).expect("unmount closed filesystem");
    crate::state::unmount(cache_flush_mount).expect("unmount cache-flush filesystem");
    forget_processes(&[pid]);
}

/// Tests that adding a mount between the resolution of a path and an operation on the path does
/// not redirect the operation to another mount, although the mount table, which is sorted by prefix
/// length, places the new mount before the one that the path was resolved to.
#[test]
fn resolved_mount_index_survives_insertion() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x740b);
    set_current_process(pid);
    let mount: &str = "/stable-index";
    let longer_mount: &str = "/stable-index-longer";
    crate::state::create_mount(mount, crate::state::MIN_FAT_SIZE).expect("create mount");
    let create_flags: c_int = file_access_mode::O_RDWR | file_creation_flags::O_CREAT;
    let fd: c_int = vfs_open("/stable-index/file", create_flags).expect("create file");
    write_all(fd, b"stable");
    vfs_close(fd).expect("close file");

    let resolved: filesystem::VfsResolvedPath = resolve("/stable-index/file");
    crate::state::create_mount(longer_mount, crate::state::MIN_FAT_SIZE)
        .expect("insert longer mount");
    let metadata: Result<filesystem::Stat, Fat32Error> = filesystem::stat(&resolved);
    let contents: Result<Vec<u8>, Fat32Error> =
        filesystem::open(&resolved, true, false, false, false, false)
            .and_then(|mut file| file.read_to_vec());

    crate::state::unmount(longer_mount).expect("unmount longer filesystem");
    crate::state::unmount(mount).expect("unmount filesystem");
    forget_processes(&[pid]);
    assert_eq!(metadata.map(|info| info.size()), Ok(6), "mount insertion redirected the stat");
    assert_eq!(contents, Ok(b"stable".to_vec()), "mount insertion redirected the open");
}

/// Tests that an operation on a resolved path fails with [`Fat32Error::NotFound`] once the mount
/// that the path was resolved to is unmounted, although another mount that holds the same file
/// takes its place in the mount table, and although a mount is then created again at its path. The
/// root of the mount, which the operations answer for without asking the mount, is not found either.
#[test]
fn resolved_mount_removal_yields_not_found() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7429);
    set_current_process(pid);
    // The mount table keeps the mounts whose prefixes have the same length in the order in which
    // they were added, so the kept mount follows the removed one.
    let removed: (&str, &str) = ("/stale-mount-a", "/stale-mount-a/file");
    let kept: (&str, &str) = ("/stale-mount-b", "/stale-mount-b/file");
    let create_flags: c_int = file_access_mode::O_RDWR | file_creation_flags::O_CREAT;
    let mount_with_file = |(mount, file): (&str, &str)| {
        crate::state::create_mount(mount, crate::state::MIN_FAT_SIZE).expect("create mount");
        let fd: c_int = vfs_open(file, create_flags).expect("create file");
        vfs_close(fd).expect("close file");
    };
    mount_with_file(removed);
    mount_with_file(kept);

    let resolved: filesystem::VfsResolvedPath = resolve(removed.1);
    let resolved_root: filesystem::VfsResolvedPath = resolve(removed.0);
    crate::state::unmount(removed.0).expect("unmount filesystem");
    let after_unmount: Result<filesystem::Stat, Fat32Error> = filesystem::stat(&resolved);
    let root_after_unmount: Result<filesystem::Stat, Fat32Error> = filesystem::stat(&resolved_root);
    mount_with_file(removed);
    let after_remount: Result<filesystem::Stat, Fat32Error> = filesystem::stat(&resolved);
    let open_after_remount: Result<(), Fat32Error> =
        filesystem::open(&resolved, true, false, false, false, false).map(|_| ());
    let root_after_remount: Result<filesystem::Stat, Fat32Error> = filesystem::stat(&resolved_root);
    let root_times_after_remount: Result<(), Fat32Error> =
        filesystem::set_times(&resolved_root, Some(FAT_EPOCH_SECS), None);

    crate::state::unmount(removed.0).expect("unmount filesystem again");
    crate::state::unmount(kept.0).expect("unmount kept filesystem");
    forget_processes(&[pid]);
    assert_eq!(after_unmount, Err(Fat32Error::NotFound), "the next mount served the stat");
    assert_eq!(after_remount, Err(Fat32Error::NotFound), "a new mount served the stat");
    assert_eq!(open_after_remount, Err(Fat32Error::NotFound), "a new mount served the open");
    assert_eq!(root_after_unmount, Err(Fat32Error::NotFound), "the removed root was found");
    assert_eq!(root_after_remount, Err(Fat32Error::NotFound), "a new root served the stat");
    assert_eq!(
        root_times_after_remount,
        Err(Fat32Error::NotFound),
        "a new root served the time update"
    );
}

/// Tests that an open of a path of a local mount takes the VFS lock once, from the resolution of
/// the path to the open of what the path names, whatever handle the open hands out, also when the
/// path is relative, and also when the open fails.
#[test]
fn vfs_open_takes_the_vfs_lock_once() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x742a);
    set_current_process(pid);
    let mount: &str = "/lock-once";
    crate::state::create_mount(mount, crate::state::MIN_FAT_SIZE).expect("create mount");
    vfs_mkdir("/lock-once/dir").expect("create directory");
    mount_image_with_files("/lock-once-ro", true);
    // A relative path is anchored at the working directory before the lock is taken.
    vfs_chdir(mount).expect("change directory");

    let create_flags: c_int = file_access_mode::O_RDWR | file_creation_flags::O_CREAT;
    let read_only: c_int = file_access_mode::O_RDONLY;
    let opens: [(&str, c_int, Result<&str, Fat32Error>); 7] = [
        ("/lock-once/file", create_flags, Ok("Fat32")),
        ("/lock-once/file", read_only, Ok("Fat32")),
        ("file", read_only, Ok("Fat32")),
        ("/lock-once/dir", read_only, Ok("Directory")),
        ("/lock-once-ro/data.txt", read_only, Ok("DirectRead")),
        ("/lock-once-ro/fragmented.bin", read_only, Ok("Fat32ReadOnly")),
        ("/lock-once/missing", read_only, Err(Fat32Error::NotFound)),
    ];
    let mut locks: Vec<(&str, usize)> = Vec::new();
    for (path, flags, expected) in opens {
        let before: usize = state_locks();
        let opened: Result<c_int, Fat32Error> = vfs_open(path, flags);
        locks.push((path, state_locks() - before));
        let kind: Result<&str, Fat32Error> = opened.map(|fd| {
            let kind: &str = handle_kind(fd);
            vfs_close(fd).expect("close descriptor");
            kind
        });
        assert_eq!(kind, expected, "{path} should be opened as expected");
    }

    crate::state::unmount(mount).expect("unmount filesystem");
    forget_processes(&[pid]);
    assert!(
        locks.iter().all(|&(_, count)| count == 1),
        "each open should take the VFS lock once: {locks:?}"
    );
}

/// Tests that unmounting a modified guest mount flushes its FAT filesystem before freeing it.
#[test]
fn unmount_flushes_fat_before_freeing_image() {
    // Host allocators unmap allocations this large when freeing them, so any write to a freed
    // image faults. The size exceeds both the cap on glibc's dynamic mmap threshold (32 MiB)
    // and the Windows heap's threshold for allocating from virtual memory (about 1 MiB).
    const UNMAPPED_IMAGE_SIZE: usize = 64 * 1024 * 1024;

    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x740d);
    set_current_process(pid);
    let mount: &str = "/unmount-flush";
    crate::state::create_mount(mount, UNMAPPED_IMAGE_SIZE).expect("create mount");

    // Modifying the filesystem marks it dirty, so unmounting it writes back to the image.
    vfs_mkdir("/unmount-flush/dir").expect("create directory");
    crate::state::unmount(mount).expect("unmount modified filesystem");
    forget_processes(&[pid]);
}

/// Formats a FAT image that holds the file `data.txt`, with the contents `permanent`, and leaks it.
///
/// The image of a permanent mount must outlive the program, as the mount is never removed.
fn leak_image_with_data_file() -> (*mut u8, usize) {
    let size: usize = crate::state::MIN_FAT_SIZE;
    let ptr: *mut u8 = Box::leak(alloc::vec![0u8; size].into_boxed_slice()).as_mut_ptr();
    // SAFETY: The image is leaked, and nothing else accesses it meanwhile.
    ::fat32::format_volume(unsafe { core::slice::from_raw_parts_mut(ptr, size) })
        .expect("format image");

    let fat: ::fat32::Fat = unsafe { ::fat32::Fat::from_memory(ptr, size).expect("valid fat") };
    let path: ::fat32::FatResolvedPath =
        ::fat32::FatResolvedPath::new(String::from("data.txt")).expect("valid path");
    let mut file = fat
        .create_new(&path, false, true)
        .expect("create data file");
    file.write(b"permanent").expect("write data file");
    (ptr, size)
}

/// Tests that the open files of a mount that can be unmounted are counted, so that it cannot be
/// unmounted while they are open, while the open files of a permanent mount are not counted.
#[test]
fn open_files_are_counted_only_on_removable_mounts() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7420);
    set_current_process(pid);
    let removable: &str = "/count-removable";
    let permanent_rw: &str = "/count-permanent-rw";
    let permanent_ro: &str = "/count-permanent-ro";

    crate::state::create_mount(removable, crate::state::MIN_FAT_SIZE).expect("create mount");
    let create_flags: c_int = file_access_mode::O_RDWR | file_creation_flags::O_CREAT;
    let fd: c_int = vfs_open("/count-removable/file", create_flags).expect("open file");
    assert_eq!(open_file_count(removable), 1);
    vfs_close(fd).expect("close file");
    assert_eq!(open_file_count(removable), 0);
    crate::state::unmount(removable).expect("unmount filesystem");

    let (ptr, size): (*mut u8, usize) = leak_image_with_data_file();
    // SAFETY: The image is leaked, and nothing else uses it.
    unsafe { crate::state::mount_image(permanent_rw, ptr, size, false) }
        .expect("mount read-write image");
    let fd: c_int = vfs_open("/count-permanent-rw/data.txt", file_access_mode::O_RDWR)
        .expect("open file of read-write mount");
    assert_eq!(open_file_count(permanent_rw), 0);
    let mut data: [u8; 9] = [0; 9];
    assert_eq!(vfs_read(fd, &mut data), Ok(9));
    assert_eq!(&data, b"permanent");
    vfs_close(fd).expect("close file");

    let (ptr, size): (*mut u8, usize) = leak_image_with_data_file();
    // SAFETY: The image is leaked, and nothing else uses it.
    unsafe { crate::state::mount_image(permanent_ro, ptr, size, true) }
        .expect("mount read-only image");
    let mut file: filesystem::File = filesystem::open_anchored(
        AnchoredPath::new(AT_FDCWD, String::from("/count-permanent-ro/data.txt"))
            .expect("anchor path"),
    )
    .expect("open file of read-only mount");
    assert_eq!(open_file_count(permanent_ro), 0);
    assert_eq!(file.read_to_vec().expect("read file"), b"permanent");
    drop(file);

    for mount in [permanent_rw, permanent_ro] {
        assert_eq!(crate::state::unmount(mount), Err(Fat32Error::PermissionDenied));
        let removal =
            crate::state::with_state(|state| state.vfs_mut().remove_mount(mount).map(drop));
        assert_eq!(removal, Err(Fat32Error::PermissionDenied), "{mount} must not be removable");
    }
    forget_processes(&[pid]);
}

/// Tests that a mount that can be unmounted is not unmounted while a descriptor that only reads one
/// of its files is open, so that the descriptor never reads the image of the mount once it is
/// freed, even though the file could be read in place.
#[test]
fn read_only_descriptors_keep_removable_mounts_mounted() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7428);
    set_current_process(pid);
    let mount: &str = "/count-reader";
    let path: &str = "/count-reader/data.txt";
    crate::state::create_mount(mount, crate::state::MIN_FAT_SIZE).expect("create mount");
    let create_flags: c_int = file_access_mode::O_WRONLY | file_creation_flags::O_CREAT;
    let fd: c_int = vfs_open(path, create_flags).expect("create file");
    write_all(fd, b"removable");
    vfs_close(fd).expect("close file");
    assert!(is_contiguous(path), "file should be contiguous");

    let fd: c_int = vfs_open(path, file_access_mode::O_RDONLY).expect("open file for reading");
    assert_eq!(crate::state::unmount(mount), Err(Fat32Error::FileLocked));
    assert_eq!(read_to_end(fd), b"removable", "descriptor should still read the file");
    vfs_close(fd).expect("close file");

    // Nothing would keep the mount mounted for whoever reads the data of the file in place.
    assert_eq!(crate::file::file_raw_region(path), None, "file should not be read in place");
    crate::state::unmount(mount).expect("unmount filesystem");
    forget_processes(&[pid]);
}

/// Size of a cluster of the FAT images that the tests format.
const CLUSTER_SIZE: usize = 2048;

/// Returns the contents of the file `fragmented.bin` of the images of [`leak_image_with_files()`].
fn fragmented_contents() -> Vec<u8> {
    (0..2 * CLUSTER_SIZE + 7).map(|i| (i % 251) as u8).collect()
}

/// Writes all of `data` to a FAT file, looping on short writes.
fn write_fat_file(file: &mut ::fat32::FatFile<'_>, data: &[u8]) {
    let mut written: usize = 0;
    while written < data.len() {
        let n: usize = file.write(&data[written..]).expect("write file");
        assert!(n > 0, "write should make progress");
        written += n;
    }
}

/// Formats a FAT image that holds the files that the read-only handle tests open, and leaks it.
///
/// Besides `data.txt`, see [`leak_image_with_data_file()`], the image holds the empty file
/// `empty.txt`, and the file `fragmented.bin`, whose clusters are not adjacent. Neither of them can
/// be read in place.
fn leak_image_with_files() -> (*mut u8, usize) {
    let (ptr, size): (*mut u8, usize) = leak_image_with_data_file();

    // Dropping the filesystem flushes it to the image.
    let fat: ::fat32::Fat = unsafe { ::fat32::Fat::from_memory(ptr, size).expect("valid fat") };
    let path = |name: &str| ::fat32::FatResolvedPath::new(String::from(name)).expect("valid path");
    fat.create_new(&path("empty.txt"), false, true)
        .expect("create empty file");
    let mut fragmented = fat
        .create_new(&path("fragmented.bin"), false, true)
        .expect("create fragmented file");
    let mut other = fat
        .create_new(&path("other.bin"), false, true)
        .expect("create other file");

    // Interleave the clusters of two files, so that the first one is not contiguous.
    let data: Vec<u8> = fragmented_contents();
    write_fat_file(&mut fragmented, &data[..CLUSTER_SIZE]);
    write_fat_file(&mut other, b"interleaved");
    write_fat_file(&mut fragmented, &data[CLUSTER_SIZE..]);
    (ptr, size)
}

/// Mounts the image of [`leak_image_with_files()`] as a permanent mount.
fn mount_image_with_files(mount: &str, readonly: bool) {
    let (ptr, size): (*mut u8, usize) = leak_image_with_files();
    // SAFETY: The image is leaked, and nothing else uses it.
    unsafe { crate::state::mount_image(mount, ptr, size, readonly) }.expect("mount image");
}

/// Resolves an absolute path, for the tests that open a file without a descriptor.
fn resolve(path: &str) -> filesystem::VfsResolvedPath {
    filesystem::VfsResolvedPath::new(
        AnchoredPath::new(AT_FDCWD, String::from(path)).expect("anchor path"),
    )
    .expect("resolve path")
}

/// Returns the name of the kind of handle that a descriptor holds.
fn handle_kind(fd: c_int) -> &'static str {
    let file: OpenFile = entry_arc(fd).expect("the slot should exist");
    let guard = file.lock();
    match &guard.handle {
        VfsFileHandle::Fat32(_) => "Fat32",
        VfsFileHandle::Fat32ReadOnly(_) => "Fat32ReadOnly",
        VfsFileHandle::DirectRead(_) => "DirectRead",
        VfsFileHandle::Directory(_) => "Directory",
        _ => "other",
    }
}

/// Returns whether the data of a file is stored contiguously in the image of its mount, as reading
/// the file in place requires, whether or not its mount serves it in place.
fn is_contiguous(path: &str) -> bool {
    crate::state::with_state(|state| {
        let (mount_id, fat_path): (crate::mount::MountId, ::fat32::FatResolvedPath) =
            state.vfs_mut().resolve_normalized(path)?;
        let mount: &crate::mount::Mount = state
            .vfs()
            .get_mount_by_id(mount_id)
            .ok_or(Fat32Error::NotFound)?;
        Ok(mount.fat().file_raw_region(&fat_path).is_some())
    })
    .expect("look up file")
}

/// Tests that a file is opened without a handle that can write, and without being counted as open,
/// if it is a file of a permanent mount of a read-only filesystem, and only then.
#[test]
fn open_readonly_serves_only_permanent_read_only_mounts() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7421);
    set_current_process(pid);
    let read_only: &str = "/readonly-open-ro";
    mount_image_with_files(read_only, true);
    mount_image_with_files("/readonly-open-rw", false);
    crate::state::create_mount("/readonly-open-removable", crate::state::MIN_FAT_SIZE)
        .expect("create mount");
    let create_flags: c_int = file_access_mode::O_RDWR | file_creation_flags::O_CREAT;
    let fd: c_int = vfs_open("/readonly-open-removable/file", create_flags).expect("create file");
    vfs_close(fd).expect("close file");

    // Whatever the file holds, it is served, and it is not counted as open.
    let open = |path: &str| {
        let path: filesystem::VfsResolvedPath = resolve(path);
        crate::state::with_state(|state| Ok(filesystem::open_readonly_locked(state, &path)))
            .expect("lock VFS state")
    };
    let mut data: filesystem::ReadOnlyFile =
        open("/readonly-open-ro/data.txt").expect("open data file");
    let mut empty: filesystem::ReadOnlyFile =
        open("/readonly-open-ro/empty.txt").expect("open empty file");
    let mut fragmented: filesystem::ReadOnlyFile =
        open("/readonly-open-ro/fragmented.bin").expect("open fragmented file");
    assert_eq!(open_file_count(read_only), 0);

    let contents: Vec<u8> = fragmented_contents();
    assert_eq!(data.size(), Ok(9));
    assert_eq!(empty.size(), Ok(0));
    assert_eq!(fragmented.size(), Ok(contents.len() as u64));
    let mut buf: [u8; 16] = [0; 16];
    assert_eq!(data.read(&mut buf), Ok(9));
    assert_eq!(&buf[..9], b"permanent");
    assert_eq!(empty.read(&mut buf), Ok(0));
    assert_eq!(fragmented.seek(file_seek::SEEK_SET, 100), Ok(100));
    assert_eq!(fragmented.read(&mut buf), Ok(16));
    assert_eq!(buf[..], contents[100..116]);

    // As the handle of a descriptor, it cannot write, and it seeks as the file does.
    let mut handle: VfsFileHandle = VfsFileHandle::Fat32ReadOnly(data);
    assert!(handle.is_read_only());
    assert_eq!(handle.write(b"x"), Err(Fat32Error::ReadOnly));
    assert_eq!(handle.seek(100, file_seek::SEEK_SET), Ok(9), "a seek past the end stops there");
    assert_eq!(handle.read(&mut buf), Ok(0));
    assert_eq!(handle.seek(-1, file_seek::SEEK_SET), Err(Fat32Error::InvalidArgument));
    assert_eq!(handle.seek(0, 99), Err(Fat32Error::InvalidArgument));
    assert_eq!(handle.size(), Ok(9));

    // No other path is served: it is not a file, or its mount is not a permanent read-only one.
    for path in [
        "/readonly-open-ro/missing.txt",
        "/readonly-open-ro",
        "/readonly-open-rw/data.txt",
        "/readonly-open-removable/file",
        "/dev/null",
    ] {
        assert!(open(path).is_none(), "{path} must not be served");
    }
    forget_processes(&[pid]);
}

/// Tests that a file that is opened only for reading is read in place, or gets a handle that cannot
/// write and that is not counted as open, only if it is a file of a permanent mount of a read-only
/// filesystem. Every other file gets a handle of its node.
#[test]
fn read_only_opens_pick_the_handle_by_mount() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7422);
    set_current_process(pid);
    mount_image_with_files("/pick-ro", true);
    mount_image_with_files("/pick-rw", false);
    crate::state::create_mount("/pick-removable", crate::state::MIN_FAT_SIZE)
        .expect("create mount");
    let create_flags: c_int = file_access_mode::O_RDWR | file_creation_flags::O_CREAT;
    let fd: c_int = vfs_open("/pick-removable/empty.txt", create_flags).expect("create file");
    vfs_close(fd).expect("close file");
    assert!(
        crate::file::file_raw_region("/pick-ro/fragmented.bin").is_none(),
        "file should not be contiguous"
    );

    let cases: [(&str, &str); 7] = [
        ("/pick-ro/data.txt", "DirectRead"),
        ("/pick-ro/empty.txt", "Fat32ReadOnly"),
        ("/pick-ro/fragmented.bin", "Fat32ReadOnly"),
        ("/pick-rw/data.txt", "Fat32"),
        ("/pick-rw/empty.txt", "Fat32"),
        ("/pick-rw/fragmented.bin", "Fat32"),
        ("/pick-removable/empty.txt", "Fat32"),
    ];
    for (path, kind) in cases {
        let fd: c_int = vfs_open(path, file_access_mode::O_RDONLY).expect("open file");
        assert_eq!(handle_kind(fd), kind, "{path}");
        vfs_close(fd).expect("close file");
    }

    // A flag that creates or truncates the file is not met by a handle that cannot write.
    assert_eq!(
        vfs_open("/pick-ro/empty.txt", file_access_mode::O_RDONLY | file_creation_flags::O_CREAT),
        Err(Fat32Error::ReadOnly)
    );
    assert_eq!(
        vfs_open("/pick-ro/empty.txt", file_access_mode::O_RDONLY | file_creation_flags::O_TRUNC),
        Err(Fat32Error::InvalidArgument)
    );
    forget_processes(&[pid]);
}

/// Tests that a descriptor with a handle that can only read reads, seeks, and reports the size of
/// its file as any other descriptor does, and that nothing that would change the file succeeds,
/// wherever it would write: the descriptor is only open for reading, so its writes fail with
/// `EBADF`.
#[test]
fn read_only_handle_reads_and_rejects_writes() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7423);
    set_current_process(pid);
    let mount: &str = "/readonly-io";
    mount_image_with_files(mount, true);
    let data: Vec<u8> = fragmented_contents();
    let len: off_t = data.len() as off_t;

    let fd: c_int =
        vfs_open("/readonly-io/fragmented.bin", file_access_mode::O_RDONLY).expect("open file");
    assert_eq!(handle_kind(fd), "Fat32ReadOnly");
    assert_eq!(read_to_end(fd), data, "reads should return the file contents in order");
    let mut buf: [u8; 16] = [0; 16];
    assert_eq!(vfs_read(fd, &mut buf), Ok(0), "read at the end should return 0");
    assert_eq!(vfs_lseek(fd, 100, file_seek::SEEK_SET), Ok(100));
    assert_eq!(vfs_read(fd, &mut buf), Ok(16));
    assert_eq!(buf[..], data[100..116]);
    assert_eq!(vfs_lseek(fd, -16, file_seek::SEEK_CUR), Ok(100));
    assert_eq!(vfs_pread(fd, &mut buf, CLUSTER_SIZE as off_t), Ok(16));
    assert_eq!(buf[..], data[CLUSTER_SIZE..CLUSTER_SIZE + 16]);
    assert_eq!(vfs_lseek(fd, -1, file_seek::SEEK_SET), Err(Fat32Error::InvalidSeek));
    assert_eq!(vfs_lseek(fd, 0, 99), Err(Fat32Error::InvalidArgument));
    let mut metadata: ::sysapi::sys_stat::stat = ::sysapi::sys_stat::stat::default();
    vfs_fstat(fd, &mut metadata).expect("fstat file");
    assert_eq!(metadata.st_size, len, "fstat should report the file size");
    assert_eq!(vfs_poll(fd, POLLIN), Ok(POLLIN));
    assert_eq!(vfs_resolve(fd), Some((VfsRoute::Vfs, fd)));

    // Nothing that would change the file succeeds, even if it starts past the end of the file.
    for pos in [0, 100, len + 10] {
        assert_eq!(vfs_lseek(fd, pos, file_seek::SEEK_SET), Ok(pos));
        assert_eq!(vfs_write(fd, b"x"), Err(Fat32Error::InvalidFd), "write at {pos}");
        assert_eq!(vfs_pwrite(fd, b"x", pos), Err(Fat32Error::InvalidFd), "pwrite at {pos}");
    }
    assert_eq!(vfs_ftruncate(fd, 0), Err(Fat32Error::ReadOnly));
    assert_eq!(vfs_ftruncate(fd, len + 100), Err(Fat32Error::ReadOnly));
    assert_eq!(vfs_fallocate(fd, 0, len), Ok(()), "the file already is large enough");
    assert_eq!(vfs_fallocate(fd, 0, len + 1), Err(Fat32Error::ReadOnly));
    assert_eq!(vfs_fsync(fd), Ok(()));

    // The file is as it was, and was not counted as open.
    assert_eq!(vfs_lseek(fd, 0, file_seek::SEEK_SET), Ok(0));
    assert_eq!(read_to_end(fd), data, "the file should be unchanged");
    assert_eq!(open_file_count(mount), 0);
    vfs_close(fd).expect("close file");

    // A file that is read in place has no way of writing either, wherever it would write.
    let fd: c_int =
        vfs_open("/readonly-io/data.txt", file_access_mode::O_RDONLY).expect("open data file");
    assert_eq!(handle_kind(fd), "DirectRead");
    assert_eq!(vfs_write(fd, b"x"), Err(Fat32Error::InvalidFd));
    assert_eq!(vfs_pwrite(fd, b"x", 1000), Err(Fat32Error::InvalidFd));
    vfs_close(fd).expect("close data file");
    forget_processes(&[pid]);
}

/// Hostfs cwd bookkeeping preserves spelling; local chdir retains its normalization policy.
#[test]
fn hostfs_cwd_preserves_path_spelling() {
    use crate::path::vfs_resolve_path;

    const HOST_CWD: &str = "/mnt/link//.././";

    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid = ProcessIdentifier::from(0x740c);
    set_current_process(pid);
    let path = vfs_resolve_path(-99, HOST_CWD).expect("absolute hostfs path");
    vfs_set_cwd(path);
    assert_eq!(vfs_getcwd().expect("hostfs cwd"), HOST_CWD);
    assert_eq!(
        vfs_resolve_path(AT_FDCWD, "marker")
            .expect("cwd-relative path")
            .as_str(),
        "/mnt/link//.././marker",
    );

    vfs_chdir("/dev//./").expect("change to local directory");
    assert_eq!(vfs_getcwd().expect("local cwd"), "/dev");
    forget_processes(&[pid]);
}

/// Tests local `*at` resolution and its required error cases.
#[test]
fn at_paths_resolve_directory_descriptors() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7408);
    set_current_process(pid);
    let mount: &str = "/typed-at";
    crate::state::create_mount(mount, crate::state::MIN_FAT_SIZE).expect("create mount");
    vfs_mkdir("/typed-at/base").expect("create base directory");

    let directory_flags: c_int = file_access_mode::O_RDONLY | file_creation_flags::O_DIRECTORY;
    let directory: c_int = vfs_open("/typed-at/base", directory_flags).expect("open base");
    let bad_dirfd: c_int = -99;
    assert_eq!(vfs_accessat(bad_dirfd, "missing"), Err(Fat32Error::InvalidFd));
    vfs_mkdirat(bad_dirfd, "/typed-at/absolute").expect("absolute path ignores bad dirfd");
    assert_eq!(vfs_mkdirat(directory, ""), Err(Fat32Error::NotFound));
    vfs_mkdirat(directory, "child").expect("create relative directory");

    let create_flags: c_int = file_access_mode::O_RDWR | file_creation_flags::O_CREAT;
    let file: c_int = vfs_openat(directory, "file", create_flags).expect("create relative file");
    assert_eq!(
        vfs_openat(file, "nested", file_access_mode::O_RDONLY),
        Err(Fat32Error::NotADirectory)
    );

    let mut metadata: ::sysapi::sys_stat::stat = ::sysapi::sys_stat::stat::default();
    vfs_fstatat(directory, "file", &mut metadata).expect("stat relative file");
    assert_eq!(metadata.st_mode & file_type::S_IFMT, file_type::S_IFREG);
    vfs_accessat(directory, "file").expect("access relative file");
    vfs_fchmodat(directory, "file", 0, 0).expect("validate chmod target");
    vfs_fchownat(directory, "file", 0, 0, 0).expect("validate chown target");
    let times: [timespec; 2] = [
        timespec {
            tv_sec: FAT_EPOCH_SECS,
            tv_nsec: 0,
        },
        timespec {
            tv_sec: FAT_EPOCH_SECS,
            tv_nsec: UTIME_OMIT,
        },
    ];
    vfs_utimensat(directory, "file", &times, 0).expect("set relative timestamps");

    vfs_close(file).expect("close relative file");
    vfs_unlinkat(directory, "file", 0).expect("unlink relative file");
    vfs_unlinkat(directory, "child", ::sysapi::fcntl::atflags::AT_REMOVEDIR)
        .expect("remove relative directory");
    vfs_rmdir("/typed-at/absolute").expect("remove absolute directory");
    vfs_close(directory).expect("close base directory");
    vfs_rmdir("/typed-at/base").expect("remove base directory");
    crate::state::unmount(mount).expect("unmount filesystem");
    forget_processes(&[pid]);
}

/// Tests that `renameat()` resolves its two directory descriptors independently.
#[test]
fn renameat_uses_separate_anchors() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7409);
    set_current_process(pid);
    let mount: &str = "/typed-renameat";
    crate::state::create_mount(mount, crate::state::MIN_FAT_SIZE).expect("create mount");
    vfs_mkdir("/typed-renameat/source").expect("create source directory");
    vfs_mkdir("/typed-renameat/destination").expect("create destination directory");

    let directory_flags: c_int = file_access_mode::O_RDONLY | file_creation_flags::O_DIRECTORY;
    let source: c_int =
        vfs_open("/typed-renameat/source", directory_flags).expect("open source directory");
    let destination: c_int = vfs_open("/typed-renameat/destination", directory_flags)
        .expect("open destination directory");
    let create_flags: c_int = file_access_mode::O_RDWR | file_creation_flags::O_CREAT;
    let file: c_int = vfs_openat(source, "file", create_flags).expect("create source file");
    vfs_close(file).expect("close source file");

    vfs_renameat(source, "file", destination, "renamed").expect("rename between anchors");
    assert_eq!(vfs_accessat(source, "file"), Err(Fat32Error::NotFound));
    vfs_accessat(destination, "renamed").expect("renamed file exists");

    vfs_unlinkat(destination, "renamed", 0).expect("unlink renamed file");
    vfs_close(source).expect("close source directory");
    vfs_close(destination).expect("close destination directory");
    vfs_rmdir("/typed-renameat/source").expect("remove source directory");
    vfs_rmdir("/typed-renameat/destination").expect("remove destination directory");
    crate::state::unmount(mount).expect("unmount filesystem");
    forget_processes(&[pid]);
}

/// Tests that a rename between two spellings of the name of one entry, in another case of ASCII
/// letters or by its short (8.3) name, succeeds and does nothing, as POSIX requires of a rename
/// between two names of one file: a file keeps its name and its data, and so does a directory,
/// empty or not, also named with a trailing slash, which fails the rename of a file.
#[test]
fn renames_between_spellings_of_an_entry_do_nothing() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7441);
    set_current_process(pid);
    let mount: &str = "/same-entry";
    crate::state::create_mount(mount, crate::state::MIN_FAT_SIZE).expect("create mount");
    let flags: c_int = file_access_mode::O_RDWR | file_creation_flags::O_CREAT;
    let file: c_int = vfs_open("/same-entry/Long File Name.txt", flags).expect("create file");
    write_all(file, b"data");
    vfs_close(file).expect("close file");
    vfs_mkdir("/same-entry/empty").expect("create empty directory");
    vfs_mkdir("/same-entry/full").expect("create directory");
    vfs_close(vfs_open("/same-entry/full/file", flags).expect("create file")).expect("close file");

    for (old, new) in [
        ("/same-entry/Long File Name.txt", "/same-entry/LONG FILE NAME.TXT"),
        ("/same-entry/LONGFI~1.TXT", "/same-entry/long file name.txt"),
        ("/same-entry/Long File Name.txt", "/same-entry/longfi~1.txt"),
        ("/same-entry/empty", "/same-entry/EMPTY/"),
        ("/same-entry/FULL", "/same-entry/full"),
    ] {
        assert_eq!(vfs_rename(old, new), Ok(()), "rename {old} to {new}");
    }
    // A trailing slash requires a directory.
    let renamed: Result<(), Fat32Error> =
        vfs_rename("/same-entry/Long File Name.txt", "/same-entry/LONGFI~1.TXT/");
    assert_eq!(renamed, Err(Fat32Error::NotADirectory));
    let mut names: Vec<String> = vfs_readdir(mount)
        .expect("list the mount")
        .iter()
        .map(|entry| String::from(entry.name()))
        .collect();
    names.sort();
    assert_eq!(names, ["Long File Name.txt", "empty", "full"], "the entries keep their names");
    let file: c_int = vfs_open("/same-entry/Long File Name.txt", flags).expect("open file");
    assert_eq!(read_to_end(file), b"data", "the file keeps its data");
    vfs_close(file).expect("close file");
    assert_eq!(vfs_readdir("/same-entry/full").map(|entries| entries.len()), Ok(1));
    crate::state::unmount(mount).expect("unmount filesystem");
    forget_processes(&[pid]);
}

/// Tests that a trailing slash, which requires a directory, fails the unlink of a file, and its
/// rename from or to a name with one, with `ENOTDIR`, and leaves the files as they were, unless the
/// destination is a directory, which a file cannot replace, or a directory of its path is missing,
/// while a directory still renames to a name with a trailing slash.
#[test]
fn trailing_slashes_require_directories() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7442);
    set_current_process(pid);
    let mount: &str = "/trailing";
    crate::state::create_mount(mount, crate::state::MIN_FAT_SIZE).expect("create mount");
    let flags: c_int = file_access_mode::O_RDWR | file_creation_flags::O_CREAT;
    for path in ["/trailing/file", "/trailing/other"] {
        let fd: c_int = vfs_open(path, flags).expect("create file");
        write_all(fd, path.as_bytes());
        vfs_close(fd).expect("close file");
    }
    vfs_mkdir("/trailing/dir").expect("create directory");

    for (old, new, error) in [
        ("/trailing/file", "/trailing/missing/", Fat32Error::NotADirectory),
        ("/trailing/file", "/trailing/other/", Fat32Error::NotADirectory),
        ("/trailing/file/", "/trailing/missing", Fat32Error::NotADirectory),
        ("/trailing/file", "/trailing/dir/", Fat32Error::NotAFile),
        ("/trailing/file", "/trailing/nodir/missing/", Fat32Error::NotFound),
    ] {
        assert_eq!(vfs_rename(old, new), Err(error), "rename {old} to {new}");
    }
    assert_eq!(vfs_unlink("/trailing/file/"), Err(Fat32Error::NotADirectory));
    assert_eq!(vfs_unlinkat(AT_FDCWD, "/trailing/file/", 0), Err(Fat32Error::NotADirectory));
    assert_eq!(vfs_unlink("/trailing/missing/"), Err(Fat32Error::NotFound));
    assert_eq!(vfs_unlink("/trailing/dir/"), Err(Fat32Error::NotAFile));
    for path in ["/trailing/file", "/trailing/other"] {
        let fd: c_int = vfs_open(path, file_access_mode::O_RDONLY).expect("open file");
        assert_eq!(read_to_end(fd), path.as_bytes(), "{path} keeps its data");
        vfs_close(fd).expect("close file");
    }
    assert_eq!(crate::file::stat("/trailing/missing"), Err(Fat32Error::NotFound));
    vfs_rename("/trailing/dir", "/trailing/moved/").expect("rename the directory");
    assert_eq!(crate::file::stat("/trailing/moved").map(|stat| stat.is_dir()), Ok(true));
    crate::state::unmount(mount).expect("unmount filesystem");
    forget_processes(&[pid]);
}

/// Writes all of `data` to a descriptor, looping on short writes.
fn write_all(fd: c_int, data: &[u8]) {
    let mut written: usize = 0;
    while written < data.len() {
        let n: c_size_t = vfs_write(fd, &data[written..]).expect("write should succeed");
        assert!(n > 0, "write should make progress");
        written += n as usize;
    }
}

/// Reads a descriptor in small chunks until the end of the file.
fn read_to_end(fd: c_int) -> Vec<u8> {
    let mut data: Vec<u8> = Vec::new();
    let mut buf: [u8; 300] = [0u8; 300];
    loop {
        let n: c_size_t = vfs_read(fd, &mut buf).expect("read should succeed");
        if n == 0 {
            return data;
        }
        data.extend_from_slice(&buf[..n as usize]);
    }
}

/// Tests reading a fragmented FAT file through a read-only descriptor, which reads the file
/// through its cluster chain instead of in place.
#[test]
fn fat_descriptor_reads_fragmented_file() {
    // Ends at a cluster boundary, so that the next write to the file allocates a new cluster.
    const HEAD_SIZE: usize = 2048;
    const TAIL_SIZE: usize = 2048 + 7;

    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x740e);
    set_current_process(pid);
    let mount: &str = "/fragmented-read";
    crate::state::create_mount(mount, crate::state::MIN_FAT_SIZE).expect("create mount");

    // Interleave the clusters of two files, so that the first one is not contiguous.
    let data: Vec<u8> = (0..HEAD_SIZE + TAIL_SIZE)
        .map(|i| (i % 251) as u8)
        .collect();
    let create_flags: c_int = file_access_mode::O_WRONLY | file_creation_flags::O_CREAT;
    let file: c_int = vfs_open("/fragmented-read/file", create_flags).expect("create file");
    let other: c_int = vfs_open("/fragmented-read/other", create_flags).expect("create other file");
    write_all(file, &data[..HEAD_SIZE]);
    write_all(other, b"interleaved");
    write_all(file, &data[HEAD_SIZE..]);
    vfs_close(other).expect("close other file");
    vfs_close(file).expect("close file");
    assert!(!is_contiguous("/fragmented-read/file"), "file should not be contiguous");

    let fd: c_int =
        vfs_open("/fragmented-read/file", file_access_mode::O_RDONLY).expect("open file");
    assert_eq!(read_to_end(fd), data, "reads should return the file contents in order");
    let mut buf: [u8; 16] = [0u8; 16];
    assert_eq!(vfs_read(fd, &mut buf), Ok(0), "read at the end should return 0");
    assert_eq!(vfs_lseek(fd, 0, file_seek::SEEK_END), Ok(data.len() as off_t));
    assert_eq!(vfs_pread(fd, &mut buf, HEAD_SIZE as off_t), Ok(16));
    assert_eq!(buf[..], data[HEAD_SIZE..HEAD_SIZE + 16], "pread should read at the offset");
    let mut metadata: ::sysapi::sys_stat::stat = ::sysapi::sys_stat::stat::default();
    vfs_fstat(fd, &mut metadata).expect("fstat file");
    assert_eq!(metadata.st_size, data.len() as off_t, "fstat should report the file size");
    vfs_close(fd).expect("close file");

    crate::state::unmount(mount).expect("unmount filesystem");
    forget_processes(&[pid]);
}

/// Tests that a positional read fills its buffer across the clusters of a fragmented FAT file,
/// through a read-only and a read-write descriptor, and returns fewer bytes only at the end of the
/// file. vfsd serves `read()` with positional reads, and a reply shorter than its buffer ends the
/// `read()`.
#[test]
fn fat_pread_fills_buffer_across_clusters() {
    // Ends at a cluster boundary, so that the next write to the file allocates a new cluster.
    const HEAD_SIZE: usize = 2048;
    const TAIL_SIZE: usize = 2048 + 7;

    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x742c);
    set_current_process(pid);
    let mount: &str = "/fragmented-pread";
    crate::state::create_mount(mount, crate::state::MIN_FAT_SIZE).expect("create mount");

    // Interleave the clusters of two files, so that the first one is not contiguous.
    let data: Vec<u8> = (0..HEAD_SIZE + TAIL_SIZE)
        .map(|i| (i % 251) as u8)
        .collect();
    let create_flags: c_int = file_access_mode::O_WRONLY | file_creation_flags::O_CREAT;
    let file: c_int = vfs_open("/fragmented-pread/file", create_flags).expect("create file");
    let other: c_int =
        vfs_open("/fragmented-pread/other", create_flags).expect("create other file");
    write_all(file, &data[..HEAD_SIZE]);
    write_all(other, b"interleaved");
    write_all(file, &data[HEAD_SIZE..]);
    vfs_close(other).expect("close other file");
    vfs_close(file).expect("close file");
    assert!(!is_contiguous("/fragmented-pread/file"), "file should not be contiguous");

    for flags in [file_access_mode::O_RDONLY, file_access_mode::O_RDWR] {
        let fd: c_int = vfs_open("/fragmented-pread/file", flags).expect("open file");
        let mut buf: Vec<u8> = vec![0u8; data.len() + 100];
        assert_eq!(
            vfs_pread(fd, &mut buf, 0),
            Ok(data.len() as c_size_t),
            "pread should read up to the end of the file (flags={flags:#x})"
        );
        assert_eq!(buf[..data.len()], data[..], "pread should read the file (flags={flags:#x})");

        // Start inside a cluster, and cross the gap between the two fragments of the file.
        let start: usize = HEAD_SIZE - 100;
        assert_eq!(
            vfs_pread(fd, &mut buf[..1000], start as off_t),
            Ok(1000),
            "pread should fill the buffer (flags={flags:#x})"
        );
        assert_eq!(buf[..1000], data[start..start + 1000], "pread should read at the offset");
        assert_eq!(
            vfs_lseek(fd, 0, file_seek::SEEK_CUR),
            Ok(0),
            "pread should not move the file position (flags={flags:#x})"
        );
        vfs_close(fd).expect("close file");
    }

    crate::state::unmount(mount).expect("unmount filesystem");
    forget_processes(&[pid]);
}

/// Tests that the size of a FAT file seen through a descriptor follows writes and truncations.
#[test]
fn fat_descriptor_size_follows_writes() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x740f);
    set_current_process(pid);
    let mount: &str = "/size-follows-writes";
    crate::state::create_mount(mount, crate::state::MIN_FAT_SIZE).expect("create mount");

    let create_flags: c_int = file_access_mode::O_RDWR | file_creation_flags::O_CREAT;
    let fd: c_int = vfs_open("/size-follows-writes/file", create_flags).expect("create file");
    let mut buf: [u8; 16] = [0u8; 16];
    assert_eq!(vfs_read(fd, &mut buf), Ok(0), "new file should be empty");
    assert_eq!(vfs_write(fd, b"12345"), Ok(5));
    assert_eq!(vfs_lseek(fd, 0, file_seek::SEEK_END), Ok(5), "write should grow the file");
    assert_eq!(vfs_pwrite(fd, b"*", 9), Ok(1));
    let mut metadata: ::sysapi::sys_stat::stat = ::sysapi::sys_stat::stat::default();
    vfs_fstat(fd, &mut metadata).expect("fstat file");
    assert_eq!(metadata.st_size, 10, "pwrite past the end should grow the file");
    assert_eq!(vfs_pread(fd, &mut buf, 0), Ok(10));
    assert_eq!(&buf[..10], b"12345\0\0\0\0*", "pwrite should fill the gap with zeros");

    vfs_ftruncate(fd, 3).expect("shrink file");
    assert_eq!(vfs_lseek(fd, 0, file_seek::SEEK_END), Ok(3), "ftruncate should shrink the file");
    assert_eq!(vfs_pread(fd, &mut buf, 3), Ok(0), "read at the end should return 0");
    vfs_ftruncate(fd, 6).expect("extend file");
    assert_eq!(vfs_lseek(fd, 0, file_seek::SEEK_SET), Ok(0));
    assert_eq!(vfs_read(fd, &mut buf), Ok(6), "ftruncate should extend the file");
    assert_eq!(&buf[..6], b"123\0\0\0", "ftruncate should extend the file with zeros");
    assert_eq!(vfs_read(fd, &mut buf), Ok(0), "read at the end should return 0");

    vfs_close(fd).expect("close file");
    crate::state::unmount(mount).expect("unmount filesystem");
    forget_processes(&[pid]);
}

/// Tests that a seek past the largest file position fails with [`Fat32Error::ValueOverflow`] and
/// leaves the position unchanged, on files, directories, and host directories.
#[test]
fn lseek_rejects_overflowing_positions() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x742d);
    set_current_process(pid);
    let mount: &str = "/seek-overflow";
    crate::state::create_mount(mount, crate::state::MIN_FAT_SIZE).expect("create mount");

    let create_flags: c_int = file_access_mode::O_RDWR | file_creation_flags::O_CREAT;
    let file: c_int = vfs_open("/seek-overflow/file", create_flags).expect("create file");
    assert_eq!(vfs_write(file, b"data"), Ok(4));
    let directory: c_int = vfs_open(mount, file_access_mode::O_RDONLY).expect("open directory");
    let host: c_int =
        vfs_alloc_hostfs(77, true, Some(String::from("/host-seek")), file_access_mode::O_RDONLY)
            .expect("allocate host directory");

    for fd in [file, directory, host] {
        assert_eq!(vfs_lseek(fd, off_t::MAX, file_seek::SEEK_SET), Ok(off_t::MAX));
        assert_eq!(vfs_lseek(fd, 1, file_seek::SEEK_CUR), Err(Fat32Error::ValueOverflow));
        assert_eq!(
            vfs_lseek(fd, 0, file_seek::SEEK_CUR),
            Ok(off_t::MAX),
            "position should be unchanged"
        );
    }

    // From the end of the file, 4 bytes in, an offset fits only up to `off_t::MAX - 4`.
    assert_eq!(vfs_lseek(file, 0, file_seek::SEEK_SET), Ok(0));
    assert_eq!(vfs_lseek(file, off_t::MAX, file_seek::SEEK_END), Err(Fat32Error::ValueOverflow));
    assert_eq!(vfs_lseek(file, 0, file_seek::SEEK_CUR), Ok(0), "position should be unchanged");
    assert_eq!(vfs_lseek(file, off_t::MAX - 4, file_seek::SEEK_END), Ok(off_t::MAX));

    for fd in [host, directory, file] {
        vfs_close(fd).expect("close descriptor");
    }
    vfs_unlink("/seek-overflow/file").expect("unlink file");
    crate::state::unmount(mount).expect("unmount filesystem");
    forget_processes(&[pid]);
}

/// Tests that `posix_fallocate()` fails a range with a negative offset or a length that is not
/// positive with [`Fat32Error::InvalidArgument`], and one that ends past the largest size of a file
/// with [`Fat32Error::FileTooLarge`], and that it leaves the file and its position unchanged, on
/// every kind of handle of a FAT file. The range of a request on a host file is checked too.
#[test]
fn fallocate_rejects_invalid_ranges() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x742e);
    set_current_process(pid);
    let mount: &str = "/fallocate-ranges";
    crate::state::create_mount(mount, crate::state::MIN_FAT_SIZE).expect("create mount");
    mount_image_with_files("/fallocate-ranges-ro", true);

    let create_flags: c_int = file_access_mode::O_RDWR | file_creation_flags::O_CREAT;
    let file: c_int = vfs_open("/fallocate-ranges/file", create_flags).expect("create file");
    assert_eq!(vfs_write(file, b"data"), Ok(4));
    let read_only: c_int =
        vfs_open("/fallocate-ranges-ro/fragmented.bin", file_access_mode::O_RDONLY)
            .expect("open fragmented file");
    let direct: c_int = vfs_open("/fallocate-ranges-ro/data.txt", file_access_mode::O_RDONLY)
        .expect("open data file");

    // A FAT file holds at most `u32::MAX` bytes.
    let max_size: off_t = off_t::from(u32::MAX);
    for (fd, kind) in [
        (file, "Fat32"),
        (read_only, "Fat32ReadOnly"),
        (direct, "DirectRead"),
    ] {
        assert_eq!(handle_kind(fd), kind);
        let mut before: ::sysapi::sys_stat::stat = ::sysapi::sys_stat::stat::default();
        vfs_fstat(fd, &mut before).expect("fstat file");
        assert_eq!(vfs_lseek(fd, 1, file_seek::SEEK_SET), Ok(1));
        for (offset, len, error) in [
            (-1, 1, Fat32Error::InvalidArgument),
            (0, 0, Fat32Error::InvalidArgument),
            (0, -1, Fat32Error::InvalidArgument),
            (off_t::MAX, 1, Fat32Error::FileTooLarge),
            (0, max_size + 1, Fat32Error::FileTooLarge),
            (1, max_size, Fat32Error::FileTooLarge),
        ] {
            assert_eq!(
                vfs_fallocate(fd, offset, len),
                Err(error),
                "fallocate({offset}, {len}) of a {kind} handle"
            );
        }
        let mut after: ::sysapi::sys_stat::stat = ::sysapi::sys_stat::stat::default();
        vfs_fstat(fd, &mut after).expect("fstat file");
        assert_eq!(after.st_size, before.st_size, "size should be unchanged ({kind})");
        assert_eq!(
            vfs_lseek(fd, 0, file_seek::SEEK_CUR),
            Ok(1),
            "position should be unchanged ({kind})"
        );
    }
    // A range that ends at the largest size of a file is not too large.
    assert_eq!(vfs_fallocate(read_only, 0, max_size), Err(Fat32Error::ReadOnly));

    // vfsd does not forward requests on host files, but checks their ranges all the same.
    let host: c_int =
        vfs_alloc_hostfs(77, false, None, file_access_mode::O_RDWR).expect("allocate host file");
    assert_eq!(vfs_fallocate(host, -1, 1), Err(Fat32Error::InvalidArgument));
    assert_eq!(vfs_fallocate(host, off_t::MAX, 1), Err(Fat32Error::FileTooLarge));
    assert_eq!(vfs_fallocate(host, 0, max_size + 1), Err(Fat32Error::NotSupported));

    for fd in [host, direct, read_only, file] {
        vfs_close(fd).expect("close descriptor");
    }
    vfs_unlink("/fallocate-ranges/file").expect("unlink file");
    crate::state::unmount(mount).expect("unmount filesystem");
    forget_processes(&[pid]);
}

/// Tests that `ftruncate()` fails a negative length with [`Fat32Error::InvalidArgument`], and a
/// length past the largest size of a file with [`Fat32Error::FileTooLarge`], and that it leaves the
/// file, its position, and its volume unchanged, on every kind of handle of a FAT file.
#[test]
fn ftruncate_rejects_invalid_lengths() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x742f);
    set_current_process(pid);
    let mount: &str = "/ftruncate-lengths";
    crate::state::create_mount(mount, crate::state::MIN_FAT_SIZE).expect("create mount");
    mount_image_with_files("/ftruncate-lengths-ro", true);

    let create_flags: c_int = file_access_mode::O_RDWR | file_creation_flags::O_CREAT;
    let file: c_int = vfs_open("/ftruncate-lengths/file", create_flags).expect("create file");
    assert_eq!(vfs_write(file, b"data"), Ok(4));
    let read_only: c_int =
        vfs_open("/ftruncate-lengths-ro/fragmented.bin", file_access_mode::O_RDONLY)
            .expect("open fragmented file");
    let direct: c_int = vfs_open("/ftruncate-lengths-ro/data.txt", file_access_mode::O_RDONLY)
        .expect("open data file");

    // A FAT file holds at most `u32::MAX` bytes.
    let max_size: off_t = off_t::from(u32::MAX);
    for (fd, kind) in [
        (file, "Fat32"),
        (read_only, "Fat32ReadOnly"),
        (direct, "DirectRead"),
    ] {
        assert_eq!(handle_kind(fd), kind);
        let mut before: ::sysapi::sys_stat::stat = ::sysapi::sys_stat::stat::default();
        vfs_fstat(fd, &mut before).expect("fstat file");
        assert_eq!(vfs_lseek(fd, 1, file_seek::SEEK_SET), Ok(1));
        for (length, error) in [
            (-1, Fat32Error::InvalidArgument),
            (max_size + 1, Fat32Error::FileTooLarge),
        ] {
            assert_eq!(
                vfs_ftruncate(fd, length),
                Err(error),
                "ftruncate({length}) of a {kind} handle"
            );
        }
        let mut after: ::sysapi::sys_stat::stat = ::sysapi::sys_stat::stat::default();
        vfs_fstat(fd, &mut after).expect("fstat file");
        assert_eq!(after.st_size, before.st_size, "size should be unchanged ({kind})");
        assert_eq!(
            vfs_lseek(fd, 0, file_seek::SEEK_CUR),
            Ok(1),
            "position should be unchanged ({kind})"
        );
    }
    // A length of the largest size of a file is not too large.
    assert_eq!(vfs_ftruncate(read_only, max_size), Err(Fat32Error::ReadOnly));

    // The volume still has room for another file.
    let other: c_int = vfs_open("/ftruncate-lengths/other", create_flags).expect("create other");
    write_all(other, &[1u8; 4096]);

    for fd in [other, direct, read_only, file] {
        vfs_close(fd).expect("close descriptor");
    }
    vfs_unlink("/ftruncate-lengths/other").expect("unlink other file");
    vfs_unlink("/ftruncate-lengths/file").expect("unlink file");
    crate::state::unmount(mount).expect("unmount filesystem");
    forget_processes(&[pid]);
}

/// Tests that data written through a FAT descriptor is visible to `stat()` and to descriptors
/// opened afterwards, while the writing descriptor is still open.
#[test]
fn fat_descriptor_writes_visible_to_new_descriptors() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7410);
    set_current_process(pid);
    let mount: &str = "/write-visibility";
    crate::state::create_mount(mount, crate::state::MIN_FAT_SIZE).expect("create mount");

    // Create the file like a temporary file is created, and keep it open.
    let path: &str = "/write-visibility/file.env";
    let create_flags: c_int =
        file_access_mode::O_RDWR | file_creation_flags::O_CREAT | file_creation_flags::O_EXCL;
    let writer: c_int = vfs_open(path, create_flags).expect("create file");
    let mut expected: Vec<u8> = Vec::new();
    for data in [&b"KEY=value\n"[..], &b"OTHER=value\n"[..]] {
        write_all(writer, data);
        expected.extend_from_slice(data);

        // A read-only descriptor reads a contiguous file in place, and a read-write descriptor
        // reads it through its cluster chain.
        for flags in [file_access_mode::O_RDONLY, file_access_mode::O_RDWR] {
            let reader: c_int = vfs_open(path, flags).expect("open file for reading");
            assert_eq!(read_to_end(reader), expected, "reader should see the writes");
            vfs_close(reader).expect("close reader");
        }
        let mut metadata: ::sysapi::sys_stat::stat = ::sysapi::sys_stat::stat::default();
        vfs_stat(path, &mut metadata).expect("stat file");
        assert_eq!(metadata.st_size, expected.len() as off_t, "stat should see the writes");
    }

    vfs_close(writer).expect("close writer");
    vfs_unlink(path).expect("unlink file");
    crate::state::unmount(mount).expect("unmount filesystem");
    forget_processes(&[pid]);
}

/// Tests that truncating a FAT file through a descriptor is visible to `stat()` and to descriptors
/// opened afterwards, while the truncating descriptor is still open.
#[test]
fn fat_descriptor_truncation_visible_to_new_descriptors() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7412);
    set_current_process(pid);
    let mount: &str = "/truncation-visibility";
    crate::state::create_mount(mount, crate::state::MIN_FAT_SIZE).expect("create mount");

    let path: &str = "/truncation-visibility/file";
    let create_flags: c_int = file_access_mode::O_WRONLY | file_creation_flags::O_CREAT;
    let fd: c_int = vfs_open(path, create_flags).expect("create file");
    write_all(fd, b"initial content");
    vfs_close(fd).expect("close file");

    // Truncate the file when opening it, and keep it open.
    let writer: c_int = vfs_open(path, create_flags | file_creation_flags::O_TRUNC)
        .expect("open file with O_TRUNC");
    let reader: c_int = vfs_open(path, file_access_mode::O_RDONLY).expect("open file for reading");
    assert_eq!(read_to_end(reader), b"", "reader should see the truncation on open");
    vfs_close(reader).expect("close reader");
    let mut metadata: ::sysapi::sys_stat::stat = ::sysapi::sys_stat::stat::default();
    vfs_stat(path, &mut metadata).expect("stat file");
    assert_eq!(metadata.st_size, 0, "stat should see the truncation on open");

    write_all(writer, b"hello world");
    vfs_ftruncate(writer, 5).expect("shrink file");
    let reader: c_int = vfs_open(path, file_access_mode::O_RDONLY).expect("open file for reading");
    assert_eq!(read_to_end(reader), b"hello", "reader should see the truncation");
    vfs_close(reader).expect("close reader");
    vfs_stat(path, &mut metadata).expect("stat file");
    assert_eq!(metadata.st_size, 5, "stat should see the truncation");

    vfs_close(writer).expect("close writer");
    vfs_unlink(path).expect("unlink file");
    crate::state::unmount(mount).expect("unmount filesystem");
    forget_processes(&[pid]);
}

/// Tests that `stat()` follows the creation and the removal of paths, and the writes to files,
/// although a mount answers repeated queries, including for paths that do not exist, from its cache.
#[test]
fn stat_follows_creation_and_removal() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7416);
    set_current_process(pid);
    let mount: &str = "/stat-creation";
    crate::state::create_mount(mount, crate::state::MIN_FAT_SIZE).expect("create mount");

    let file: &str = "/stat-creation/file";
    let dir: &str = "/stat-creation/dir";
    for path in [file, dir] {
        for _ in 0..2 {
            assert_eq!(
                crate::file::stat(path),
                Err(Fat32Error::NotFound),
                "path should be missing"
            );
        }
    }

    // Create the file and keep it open, so that its data is written through its descriptor.
    let create_flags: c_int = file_access_mode::O_RDWR | file_creation_flags::O_CREAT;
    let fd: c_int = vfs_open(file, create_flags).expect("create file");
    let created: filesystem::Stat = crate::file::stat(file).expect("stat created file");
    assert_eq!(created.size(), 0, "created file should be empty");
    assert!(!created.is_dir(), "created file should not be a directory");
    write_all(fd, b"hello");
    assert_eq!(
        crate::file::stat(file).expect("stat written file").size(),
        5,
        "stat should see the write"
    );
    vfs_close(fd).expect("close file");

    vfs_mkdir(dir).expect("create directory");
    assert!(
        crate::file::stat(dir)
            .expect("stat created directory")
            .is_dir(),
        "created directory should be found"
    );

    vfs_unlink(file).expect("unlink file");
    vfs_rmdir(dir).expect("remove directory");
    for path in [file, dir] {
        assert_eq!(crate::file::stat(path), Err(Fat32Error::NotFound), "path should be gone");
    }

    crate::state::unmount(mount).expect("unmount filesystem");
    forget_processes(&[pid]);
}

/// Tests that `stat()` follows renames, including the move of the paths below a renamed directory,
/// and the change of the times of a file, although a mount answers repeated queries from its cache.
#[test]
fn stat_follows_rename_and_times() {
    // A timestamp within the FAT range (2024-06-15T12:30:00Z).
    const TIME: i64 = 1_718_454_600;

    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7417);
    set_current_process(pid);
    let mount: &str = "/stat-rename";
    crate::state::create_mount(mount, crate::state::MIN_FAT_SIZE).expect("create mount");

    vfs_mkdir("/stat-rename/dir").expect("create directory");
    let create_flags: c_int = file_access_mode::O_WRONLY | file_creation_flags::O_CREAT;
    let fd: c_int = vfs_open("/stat-rename/dir/file", create_flags).expect("create file");
    write_all(fd, b"hello");
    vfs_close(fd).expect("close file");

    // Query every path involved, so that the mount remembers its metadata, or that it is missing.
    let old_file: filesystem::Stat = crate::file::stat("/stat-rename/dir/file").expect("stat file");
    assert_eq!(old_file.size(), 5, "file should have been written");
    for path in ["/stat-rename/moved", "/stat-rename/moved/file"] {
        assert_eq!(crate::file::stat(path), Err(Fat32Error::NotFound), "path should be missing");
    }
    // A trailing separator must still be rejected on a file whose metadata is cached.
    assert_eq!(crate::file::stat("/stat-rename/dir/file/"), Err(Fat32Error::NotADirectory));

    vfs_rename("/stat-rename/dir", "/stat-rename/moved").expect("rename directory");
    assert_eq!(crate::file::stat("/stat-rename/dir"), Err(Fat32Error::NotFound));
    assert_eq!(crate::file::stat("/stat-rename/dir/file"), Err(Fat32Error::NotFound));
    assert!(crate::file::stat("/stat-rename/moved")
        .expect("stat directory")
        .is_dir());
    assert_eq!(
        crate::file::stat("/stat-rename/moved/file")
            .expect("stat moved file")
            .size(),
        5,
        "file should have moved with its directory"
    );

    vfs_rename("/stat-rename/moved/file", "/stat-rename/file").expect("rename file");
    assert_eq!(crate::file::stat("/stat-rename/moved/file"), Err(Fat32Error::NotFound));
    let renamed: filesystem::Stat = crate::file::stat("/stat-rename/file").expect("stat file");
    assert_eq!(renamed.size(), 5, "renamed file should keep its data");
    assert_ne!(renamed.mtime(), TIME, "file should not already have the time to set");

    let times: [timespec; 2] = [
        timespec {
            tv_sec: TIME,
            tv_nsec: 0,
        },
        timespec {
            tv_sec: TIME,
            tv_nsec: 0,
        },
    ];
    vfs_utimensat(::sysapi::fcntl::atflags::AT_FDCWD, "/stat-rename/file", &times, 0)
        .expect("set timestamps");
    assert_eq!(
        crate::file::stat("/stat-rename/file")
            .expect("stat file")
            .mtime(),
        TIME,
        "stat should see the new modification time"
    );

    vfs_unlink("/stat-rename/file").expect("unlink file");
    vfs_rmdir("/stat-rename/moved").expect("remove directory");
    crate::state::unmount(mount).expect("unmount filesystem");
    forget_processes(&[pid]);
}

/// Tests that the modification time of a directory follows the changes of its entries, as its path
/// and a descriptor of it report, but not a rename between two names of one entry, nor, in the root
/// of a mount, the hidden entry that keeps the data of an open file once the file is unlinked or
/// replaced.
#[test]
fn directory_times_follow_their_entries() {
    // A timestamp within the FAT range (2024-06-15T12:30:00Z), which the clock of the tests, which
    // reads the FAT epoch, never gives.
    const TIME: i64 = 1_718_454_600;

    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7443);
    set_current_process(pid);
    let mount: &str = "/entry-times";
    crate::state::create_mount(mount, crate::state::MIN_FAT_SIZE).expect("create mount");
    vfs_mkdir("/entry-times/a").expect("create directory");
    vfs_mkdir("/entry-times/b").expect("create directory");
    let directories: [(&str, c_int); 3] = [mount, "/entry-times/a", "/entry-times/b"]
        .map(|path| (path, vfs_open(path, file_access_mode::O_RDONLY).expect("open directory")));
    // Sets the times of the directories, makes a change, and tells which of them it modified.
    let modified_by = |change: &dyn Fn() -> Result<(), Fat32Error>| -> [bool; 3] {
        for (path, _) in directories {
            crate::state::with_state(|state| {
                let (mount_id, path): (MountId, ::fat32::FatResolvedPath) =
                    state.vfs_mut().resolve_normalized(path)?;
                let mount = state.vfs().get_mount_by_id(mount_id);
                let fat: &::fat32::Fat = mount.ok_or(Fat32Error::NotFound)?.fat();
                fat.set_times(&path, None, Some(TIME))
            })
            .expect("set the times of a directory");
        }
        change().expect("change the entries");
        directories.map(|(path, fd)| {
            let mut by_path: ::sysapi::sys_stat::stat = ::sysapi::sys_stat::stat::default();
            vfs_stat(path, &mut by_path).expect("stat directory");
            let mut by_fd: ::sysapi::sys_stat::stat = ::sysapi::sys_stat::stat::default();
            vfs_fstat(fd, &mut by_fd).expect("fstat directory");
            assert_eq!(by_path.st_mtim.tv_sec, by_fd.st_mtim.tv_sec, "{path} has one time");
            by_path.st_mtim.tv_sec != TIME
        })
    };

    let flags: c_int = file_access_mode::O_RDWR | file_creation_flags::O_CREAT;
    let create = |path: &str| vfs_open(path, flags).and_then(vfs_close);
    assert_eq!(modified_by(&|| create("/entry-times/a/file")), [false, true, false], "create");
    assert_eq!(modified_by(&|| create("/entry-times/a/file")), [false; 3], "open what exists");
    assert_eq!(
        modified_by(&|| vfs_rename("/entry-times/a/file", "/entry-times/a/FILE")),
        [false; 3],
        "rename between two names of one entry"
    );
    assert_eq!(
        modified_by(&|| vfs_rename("/entry-times/a/file", "/entry-times/b/file")),
        [false, true, true],
        "move"
    );
    assert_eq!(modified_by(&|| vfs_mkdir("/entry-times/dir")), [true, false, false], "mkdir");
    assert_eq!(modified_by(&|| vfs_rmdir("/entry-times/dir")), [true, false, false], "rmdir");

    // The root holds the hidden entry of an unlinked file until its last descriptor is closed.
    create("/entry-times/file").expect("create file");
    for (path, modified) in [
        ("/entry-times/b/file", [false, false, true]),
        ("/entry-times/file", [true, false, false]),
    ] {
        let fd: c_int = vfs_open(path, flags).expect("open file");
        assert_eq!(modified_by(&|| vfs_unlink(path)), modified, "unlink {path} while it is open");
        assert_eq!(modified_by(&|| vfs_close(fd)), [false; 3], "close {path}");
    }
    create("/entry-times/a/source").expect("create file");
    let replaced: c_int = vfs_open("/entry-times/b/target", flags).expect("open file");
    assert_eq!(
        modified_by(&|| vfs_rename("/entry-times/a/source", "/entry-times/b/target")),
        [false, true, true],
        "replace an open file"
    );
    assert_eq!(modified_by(&|| vfs_close(replaced)), [false; 3], "close the replaced file");

    for (_, fd) in directories {
        vfs_close(fd).expect("close directory");
    }
    crate::state::unmount(mount).expect("unmount filesystem");
    forget_processes(&[pid]);
}

/// Tests that `utimensat()` sets the times of directories, also of a nested one and of the root of
/// a mount, and those of a file, at the resolutions of FAT, and keeps the one that it is told to
/// omit, and that their paths and descriptors then report the modification time as the time of the
/// last status change, which FAT does not keep.
#[test]
fn utimensat_sets_the_times_of_directories() {
    // 2003-01-05T23:19:43Z, in an odd second, which FAT does not keep in modification times.
    const TIME: i64 = 1_041_808_783;
    const SECS_PER_DAY: i64 = 86_400;
    const DAY: i64 = TIME - TIME % SECS_PER_DAY;
    const OMIT: timespec = timespec {
        tv_sec: 0,
        tv_nsec: UTIME_OMIT,
    };

    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7445);
    set_current_process(pid);
    let mount: &str = "/dir-times";
    crate::state::create_mount(mount, crate::state::MIN_FAT_SIZE).expect("create mount");
    vfs_mkdir("/dir-times/a").expect("create directory");
    vfs_mkdir("/dir-times/a/b").expect("create nested directory");
    let flags: c_int = file_access_mode::O_RDWR | file_creation_flags::O_CREAT;
    vfs_close(vfs_open("/dir-times/a/file", flags).expect("create file")).expect("close file");
    let at = |tv_sec: i64| timespec { tv_sec, tv_nsec: 0 };
    let set = |path: &str, times: [timespec; 2]| vfs_utimensat(AT_FDCWD, path, &times, 0);
    // The times of the last access, modification and status change, by path and by descriptor.
    let times = |path: &str| -> [i64; 3] {
        let mut by_path: ::sysapi::sys_stat::stat = ::sysapi::sys_stat::stat::default();
        vfs_stat(path, &mut by_path).expect("stat");
        let fd: c_int = vfs_open(path, file_access_mode::O_RDONLY).expect("open");
        let mut by_fd: ::sysapi::sys_stat::stat = ::sysapi::sys_stat::stat::default();
        vfs_fstat(fd, &mut by_fd).expect("fstat");
        vfs_close(fd).expect("close");
        let [by_path, by_fd]: [[i64; 3]; 2] = [by_path, by_fd]
            .map(|info| [info.st_atim, info.st_mtim, info.st_ctim].map(|time| time.tv_sec));
        assert_eq!(by_path, by_fd, "{path} has the same times by path and by descriptor");
        by_path
    };

    for path in [mount, "/dir-times/a", "/dir-times/a/b", "/dir-times/a/file"] {
        set(path, [at(TIME), at(TIME)]).expect("set both times");
        assert_eq!(times(path), [DAY, TIME - 1, TIME - 1], "both times of {path}");
        set(path, [at(TIME + SECS_PER_DAY), OMIT]).expect("set the access time");
        assert_eq!(times(path), [DAY + SECS_PER_DAY, TIME - 1, TIME - 1], "access to {path}");
        set(path, [OMIT, at(TIME + 1)]).expect("set the modification time");
        assert_eq!(times(path), [DAY + SECS_PER_DAY, TIME + 1, TIME + 1], "modification of {path}");
    }
    set("/dir-times/a/file", [OMIT, at(TIME + 3)]).expect("set the time of an entry");
    assert_eq!(times("/dir-times/a")[1], TIME + 1, "the directory keeps its time");
    crate::state::unmount(mount).expect("unmount filesystem");

    mount_image_with_files("/dir-times-ro", true);
    assert_eq!(
        set("/dir-times-ro", [at(TIME), at(TIME)]),
        Err(Fat32Error::ReadOnly),
        "root of a read-only mount"
    );
    forget_processes(&[pid]);
}

/// Tests that the files of a mount report inode numbers that tell them apart and follow them, the
/// same through `stat()`, `fstat()` and the entries of their directory, and that `fstat()` reports
/// the times of an open file, whatever has become of its path.
#[test]
fn files_report_inode_numbers_and_times() {
    // A timestamp within the FAT range (2024-06-15T12:30:00Z).
    const TIME: i64 = 1_718_454_600;

    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7440);
    set_current_process(pid);
    let mount: &str = "/inodes";
    crate::state::create_mount(mount, crate::state::MIN_FAT_SIZE).expect("create mount");
    let stat = |path: &str| -> ::sysapi::sys_stat::stat {
        let mut buf: ::sysapi::sys_stat::stat = ::sysapi::sys_stat::stat::default();
        vfs_stat(path, &mut buf).expect("stat");
        buf
    };

    vfs_mkdir("/inodes/dir").expect("create directory");
    let create_flags: c_int = file_access_mode::O_RDWR | file_creation_flags::O_CREAT;
    let fd: c_int = vfs_open("/inodes/a", create_flags).expect("create file");
    vfs_close(vfs_open("/inodes/b", create_flags).expect("create file")).expect("close file");
    let (a, b, dir): (u64, u64, u64) =
        (stat("/inodes/a").st_ino, stat("/inodes/b").st_ino, stat("/inodes/dir").st_ino);
    assert!(a != b && a != dir && b != dir, "files should have their own numbers");
    let entries: Vec<filesystem::DirEntry> = vfs_readdir("/inodes").expect("read directory");
    let numbers: Vec<(&str, u64)> = entries.iter().map(|e| (e.name(), e.inode())).collect();
    assert_eq!(numbers, [("dir", dir), ("a", a), ("b", b)], "entries should report the numbers");

    vfs_rename("/inodes/a", "/inodes/dir/moved").expect("rename file");
    let times: [timespec; 2] = [
        timespec {
            tv_sec: TIME,
            tv_nsec: 0,
        },
        timespec {
            tv_sec: TIME,
            tv_nsec: 0,
        },
    ];
    vfs_utimensat(::sysapi::fcntl::atflags::AT_FDCWD, "/inodes/dir/moved", &times, 0)
        .expect("set timestamps");
    let mut opened: ::sysapi::sys_stat::stat = ::sysapi::sys_stat::stat::default();
    vfs_fstat(fd, &mut opened).expect("fstat");
    assert_eq!(opened.st_ino, a, "a renamed file should keep its number");
    assert_eq!(opened.st_mtim.tv_sec, TIME, "fstat should report the times of the file");
    assert_eq!(stat("/inodes/dir/moved").st_ino, a, "stat should report the same number");
    vfs_close(fd).expect("close file");

    let dir_fd: c_int = vfs_open("/inodes/dir", file_access_mode::O_RDONLY).expect("open dir");
    vfs_fstat(dir_fd, &mut opened).expect("fstat directory");
    assert_eq!(opened.st_ino, dir, "a directory should report its number");
    vfs_close(dir_fd).expect("close directory");

    vfs_unlink("/inodes/dir/moved").expect("unlink file");
    vfs_unlink("/inodes/b").expect("unlink file");
    vfs_rmdir("/inodes/dir").expect("remove directory");
    crate::state::unmount(mount).expect("unmount filesystem");
    forget_processes(&[pid]);
}

/// Tests that the descriptors of a permanent mount that can be written follow their files and
/// directories: a file opened only for reading reports the size and times that other descriptors
/// give it, and keeps its data once it is removed, and a directory reports its own metadata
/// whatever becomes of its path, and its number once it is removed.
#[test]
fn descriptors_follow_their_files_on_writable_mounts() {
    // A timestamp within the FAT range (2024-06-15T12:30:00Z).
    const TIME: i64 = 1_718_454_600;

    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7441);
    set_current_process(pid);
    mount_image_with_files("/follow-rw", false);
    let fstat = |fd: c_int| -> ::sysapi::sys_stat::stat {
        let mut buf: ::sysapi::sys_stat::stat = ::sysapi::sys_stat::stat::default();
        vfs_fstat(fd, &mut buf).expect("fstat");
        buf
    };

    let reader: c_int =
        vfs_open("/follow-rw/data.txt", file_access_mode::O_RDONLY).expect("open file");
    assert_eq!(handle_kind(reader), "Fat32");
    let writer: c_int =
        vfs_open("/follow-rw/data.txt", file_access_mode::O_WRONLY).expect("open file for writing");
    assert_eq!(vfs_lseek(writer, 0, file_seek::SEEK_END), Ok(9));
    write_all(writer, b" data");
    vfs_close(writer).expect("close file");
    let times: [timespec; 2] = [
        timespec {
            tv_sec: TIME,
            tv_nsec: 0,
        },
        timespec {
            tv_sec: TIME,
            tv_nsec: 0,
        },
    ];
    vfs_utimensat(::sysapi::fcntl::atflags::AT_FDCWD, "/follow-rw/data.txt", &times, 0)
        .expect("set timestamps");
    let info: ::sysapi::sys_stat::stat = fstat(reader);
    assert_eq!((info.st_size, info.st_mtim.tv_sec), (14, TIME), "fstat should follow the file");
    vfs_unlink("/follow-rw/data.txt").expect("unlink file");
    assert_eq!(read_to_end(reader), b"permanent data", "a removed file should keep its data");
    vfs_close(reader).expect("close file");

    vfs_mkdir("/follow-rw/d").expect("create directory");
    let dir_fd: c_int = vfs_open("/follow-rw/d", file_access_mode::O_RDONLY).expect("open dir");
    let number: u64 = fstat(dir_fd).st_ino;
    vfs_rename("/follow-rw/d", "/follow-rw/e").expect("rename directory");
    let create_flags: c_int = file_access_mode::O_RDWR | file_creation_flags::O_CREAT;
    vfs_close(vfs_open("/follow-rw/d", create_flags).expect("create file")).expect("close file");
    let identity = |fd: c_int| -> (u64, u32) {
        let info: ::sysapi::sys_stat::stat = fstat(fd);
        (info.st_ino, info.st_mode & file_type::S_IFMT)
    };
    let directory: (u64, u32) = (number, file_type::S_IFDIR);
    assert_eq!(identity(dir_fd), directory, "a renamed directory should report itself");
    vfs_rmdir("/follow-rw/e").expect("remove directory");
    assert_eq!(identity(dir_fd), directory, "a removed directory should keep its number");
    vfs_close(dir_fd).expect("close directory");
    vfs_unlink("/follow-rw/d").expect("unlink file");
    forget_processes(&[pid]);
}

/// Tests that the data of files that can be read in place follows renames, removals and the creation
/// of another file at the path of a removed one, although a mount answers repeated queries from its
/// cache, and that the files of a filesystem that can be written are read through their nodes.
#[test]
fn direct_reads_follow_renames_and_removal() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7418);
    set_current_process(pid);
    // Only the files of a permanent mount are read in place.
    let mount: &str = "/direct-follow";
    mount_image_with_files(mount, false);

    let first: &str = "/direct-follow/first";
    let moved: &str = "/direct-follow/moved";
    let create_flags: c_int = file_access_mode::O_WRONLY | file_creation_flags::O_CREAT;
    let fd: c_int = vfs_open(first, create_flags).expect("create file");
    write_all(fd, b"first contents");
    vfs_close(fd).expect("close file");

    // Query every path involved, so that the mount remembers where the data is, or that there is
    // none, and read the file in place.
    let region: (*const u8, usize) =
        crate::file::file_raw_region(first).expect("file should be read in place");
    assert_eq!(region.1, 14, "region should span the file");
    assert_eq!(crate::file::file_raw_region(first), Some(region), "queries should agree");
    assert_eq!(crate::file::file_raw_region(moved), None, "missing path should have no data");
    let fd: c_int = vfs_open(first, file_access_mode::O_RDONLY).expect("open file for reading");
    assert_eq!(handle_kind(fd), "Fat32");
    assert_eq!(read_to_end(fd), b"first contents");
    vfs_close(fd).expect("close file");

    vfs_rename(first, moved).expect("rename file");
    assert_eq!(crate::file::file_raw_region(first), None, "old name should have no data");
    assert_eq!(vfs_open(first, file_access_mode::O_RDONLY), Err(Fat32Error::NotFound));
    assert_eq!(
        crate::file::file_raw_region(moved),
        Some(region),
        "new name should have the data of the file, which did not move"
    );
    let fd: c_int = vfs_open(moved, file_access_mode::O_RDONLY).expect("open renamed file");
    assert_eq!(handle_kind(fd), "Fat32");
    assert_eq!(read_to_end(fd), b"first contents");
    vfs_close(fd).expect("close file");

    vfs_unlink(moved).expect("unlink file");
    assert_eq!(crate::file::file_raw_region(moved), None, "removed file should have no data");
    assert_eq!(vfs_open(moved, file_access_mode::O_RDONLY), Err(Fat32Error::NotFound));

    // A new file takes the clusters that the removed one freed, so its region can start where the
    // region of the removed file did, and then only its size tells the two apart.
    let fd: c_int = vfs_open(moved, create_flags).expect("create file");
    write_all(fd, b"second");
    vfs_close(fd).expect("close file");
    assert_eq!(
        crate::file::file_raw_region(moved).map(|(_, len)| len),
        Some(6),
        "new file should have its own data"
    );
    let fd: c_int = vfs_open(moved, file_access_mode::O_RDONLY).expect("open new file");
    assert_eq!(handle_kind(fd), "Fat32");
    assert_eq!(read_to_end(fd), b"second");
    vfs_close(fd).expect("close file");

    vfs_unlink(moved).expect("unlink file");
    forget_processes(&[pid]);
}

/// Tests that opening a path below a file fails until the file is replaced by a directory, and
/// fails again once the directory is replaced by a file, although a mount answers repeated lookups
/// of the ancestors of a path from its cache.
#[test]
fn open_follows_ancestor_changes() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7419);
    set_current_process(pid);
    let mount: &str = "/ancestor-follow";
    crate::state::create_mount(mount, crate::state::MIN_FAT_SIZE).expect("create mount");

    let node: &str = "/ancestor-follow/node";
    let child: &str = "/ancestor-follow/node/child";
    let create_flags: c_int = file_access_mode::O_RDWR | file_creation_flags::O_CREAT;

    let fd: c_int = vfs_open(node, create_flags).expect("create file");
    vfs_close(fd).expect("close file");
    for _ in 0..2 {
        assert_eq!(
            vfs_open(child, create_flags),
            Err(Fat32Error::NotADirectory),
            "a file should not hold paths"
        );
    }

    // The file turns into a directory.
    vfs_unlink(node).expect("unlink file");
    vfs_mkdir(node).expect("create directory");
    let fd: c_int = vfs_open(child, create_flags).expect("create file in directory");
    vfs_close(fd).expect("close file");

    // The directory turns into a file again.
    vfs_unlink(child).expect("unlink file in directory");
    vfs_rmdir(node).expect("remove directory");
    let fd: c_int = vfs_open(node, create_flags).expect("create file");
    vfs_close(fd).expect("close file");
    assert_eq!(
        vfs_open(child, create_flags),
        Err(Fat32Error::NotADirectory),
        "a file should not hold paths"
    );

    vfs_unlink(node).expect("unlink file");
    crate::state::unmount(mount).expect("unmount filesystem");
    forget_processes(&[pid]);
}

/// Tests that an open that requires a directory, or that executes a file, reports why the path
/// cannot be opened instead of creating it, and that an exclusive creation fails once it exists.
#[test]
fn open_reports_lookup_errors_without_creating() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7424);
    set_current_process(pid);
    let mount: &str = "/open-lookup";
    crate::state::create_mount(mount, crate::state::MIN_FAT_SIZE).expect("create mount");

    let file: &str = "/open-lookup/file";
    let file_slash: &str = "/open-lookup/file/";
    let create_flags: c_int = file_access_mode::O_RDWR | file_creation_flags::O_CREAT;
    let directory_flags: c_int = file_access_mode::O_RDONLY | file_creation_flags::O_DIRECTORY;
    let directory_cases: [(&str, c_int); 4] = [
        (file, directory_flags),
        (file, create_flags | file_creation_flags::O_DIRECTORY),
        (file_slash, file_access_mode::O_RDONLY),
        (file_slash, create_flags),
    ];
    for (path, flags) in directory_cases {
        assert_eq!(vfs_open(path, flags), Err(Fat32Error::NotFound), "{path} with {flags:#x}");
    }
    assert_eq!(vfs_open(file, file_access_mode::O_EXEC), Err(Fat32Error::NotFound));
    assert_eq!(crate::file::stat(file), Err(Fat32Error::NotFound), "nothing should be created");
    for (path, flags) in [
        ("/dev/missing", file_access_mode::O_RDONLY),
        ("/dev/missing", create_flags | file_creation_flags::O_DIRECTORY),
        ("/dev/missing/", create_flags),
    ] {
        assert_eq!(vfs_open(path, flags), Err(Fat32Error::NotFound), "{path} with {flags:#x}");
    }

    let exclusive_flags: c_int = create_flags | file_creation_flags::O_EXCL;
    let fd: c_int = vfs_open(file, exclusive_flags).expect("create file");
    vfs_close(fd).expect("close file");
    for (path, flags) in directory_cases {
        assert_eq!(vfs_open(path, flags), Err(Fat32Error::NotADirectory), "{path} with {flags:#x}");
    }
    assert_eq!(vfs_open(file, exclusive_flags), Err(Fat32Error::AlreadyExists));

    vfs_unlink(file).expect("unlink file");
    crate::state::unmount(mount).expect("unmount filesystem");
    forget_processes(&[pid]);
}

/// Tests that the VFS handles the paths of the device namespace, and the paths of local mounts that
/// exist or whose parent, as spelled up to the last slash, exists, and no other path.
#[test]
fn is_vfs_path_follows_local_entries() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7425);
    set_current_process(pid);
    let mount: &str = "/vfs-path";
    crate::state::create_mount(mount, crate::state::MIN_FAT_SIZE).expect("create mount");
    vfs_mkdir("/vfs-path/dir").expect("create directory");

    for path in [
        "/dev/null",
        "/dev/missing/child",
        "/vfs-path",
        "/vfs-path/dir",
        "/vfs-path/dir/",
        "/vfs-path/dir/new",
        "/vfs-path/new",
    ] {
        assert!(is_vfs_path(path), "{path} should be handled by the VFS");
    }
    for path in [
        "",
        "/vfs-path/new/",
        "/vfs-path/missing/new",
        "/no-such-mount/new",
    ] {
        assert!(!is_vfs_path(path), "{path} should not be handled by the VFS");
    }

    // A relative path without a slash has the working directory as its parent. A top-level path has
    // the root as its parent, which is not an entry, as no file system is mounted at `/`.
    vfs_chdir("/vfs-path/dir").expect("change to directory");
    assert!(is_vfs_path("new"), "new should be handled by the VFS");
    assert!(!is_vfs_path("/new"), "/new should not be handled by the VFS");
    assert!(!is_vfs_path("missing/new"), "missing/new should not be handled by the VFS");
    vfs_chdir("/").expect("restore cwd");

    vfs_rmdir("/vfs-path/dir").expect("remove directory");
    crate::state::unmount(mount).expect("unmount filesystem");
    forget_processes(&[pid]);
}

/// Tests opened terminal devices independently of the standard descriptor slots.
#[test]
fn terminal_device_open_modes() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = root_process_identifier();
    vfs_seed_root_console(pid);
    set_current_process(pid);

    let redirected: c_int = vfs_alloc_hostfs(10, false, None, file_access_mode::O_RDONLY)
        .expect("open redirected file");
    for fd in [STDIN_FILENO, STDOUT_FILENO, STDERR_FILENO] {
        vfs_dup2(redirected, fd).expect("redirect standard descriptor");
    }
    vfs_close(redirected).expect("close redirected file");
    for fd in [STDIN_FILENO, STDOUT_FILENO, STDERR_FILENO] {
        assert_eq!(vfs_resolve(fd), Some((VfsRoute::Vfs, fd)));
    }

    assert_eq!(vfs_open("/dev/tty", file_access_mode::O_EXEC), Err(Fat32Error::PermissionDenied));
    assert_eq!(
        vfs_open("/dev/console", file_access_mode::O_EXEC),
        Err(Fat32Error::PermissionDenied)
    );
    let console_write_flags: c_int =
        file_access_mode::O_WRONLY | file_creation_flags::O_CREAT | file_creation_flags::O_TRUNC;
    let directory: c_int = vfs_open("/dev/", file_access_mode::O_RDONLY).expect("open /dev/");
    for flags in [file_access_mode::O_RDONLY, console_write_flags] {
        assert_eq!(vfs_open("/dev/console/", flags), Err(Fat32Error::NotADirectory));
        assert_eq!(vfs_openat(directory, "console/", flags), Err(Fat32Error::NotADirectory));
    }
    vfs_close(directory).expect("close /dev/");

    let tty_read: c_int = vfs_open("/dev/tty", file_access_mode::O_RDONLY).expect("open tty");
    let console_write: c_int = vfs_open("/dev/console", console_write_flags).expect("open console");
    let tty_readwrite: c_int =
        vfs_open("/dev/tty", file_access_mode::O_RDWR).expect("open read-write tty");

    for fd in [tty_read, console_write, tty_readwrite] {
        assert_eq!(vfs_resolve(fd), Some((VfsRoute::Terminal, fd)));
    }
    assert_eq!(vfs_terminal_access(tty_read), Ok((true, false)));
    assert_eq!(vfs_terminal_access(console_write), Ok((false, true)));
    assert_eq!(vfs_terminal_access(tty_readwrite), Ok((true, true)));

    let resized: Winsize = Winsize {
        ws_row: 40,
        ws_col: 100,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    vfs_tty_set_winsize(tty_read, resized).expect("set tty winsize");
    assert_eq!(vfs_tty_get_winsize(console_write), Ok(resized));

    let child: ProcessIdentifier = ProcessIdentifier::from(0x7408);
    vfs_fork_clone(pid, child).expect("fork terminal descriptors");
    set_current_process(child);
    assert_eq!(vfs_terminal_access(tty_readwrite), Ok((true, true)));
    assert_eq!(vfs_tty_get_winsize(console_write), Ok(resized));
    vfs_detach_controlling_terminal(child);
    let exclusive_tty: c_int =
        file_access_mode::O_RDONLY | file_creation_flags::O_CREAT | file_creation_flags::O_EXCL;
    assert_eq!(vfs_open("/dev/tty", exclusive_tty), Err(Fat32Error::AlreadyExists));
    assert_eq!(vfs_open("/dev/tty", file_access_mode::O_RDONLY), Err(Fat32Error::NoDevice));
    let detached_console: c_int =
        vfs_open("/dev/console", file_access_mode::O_RDONLY).expect("open system console");
    vfs_close(detached_console).expect("close system console");
    set_current_process(pid);

    let mut tty_path: ::sysapi::sys_stat::stat = ::sysapi::sys_stat::stat::default();
    let mut tty_fd: ::sysapi::sys_stat::stat = ::sysapi::sys_stat::stat::default();
    let mut console_path: ::sysapi::sys_stat::stat = ::sysapi::sys_stat::stat::default();
    let mut console_fd: ::sysapi::sys_stat::stat = ::sysapi::sys_stat::stat::default();
    vfs_stat("/dev/tty", &mut tty_path).expect("stat tty");
    vfs_fstat(tty_read, &mut tty_fd).expect("fstat tty");
    vfs_stat("/dev/console", &mut console_path).expect("stat console");
    vfs_fstat(console_write, &mut console_fd).expect("fstat console");
    assert_eq!(tty_fd.st_ino, tty_path.st_ino);
    assert_eq!(console_fd.st_ino, console_path.st_ino);
    assert_ne!(tty_fd.st_ino, console_fd.st_ino);

    let exclusive_flags: c_int =
        file_access_mode::O_WRONLY | file_creation_flags::O_CREAT | file_creation_flags::O_EXCL;
    assert_eq!(vfs_open("/dev/tty", exclusive_flags), Err(Fat32Error::AlreadyExists));

    for fd in [tty_read, console_write, tty_readwrite] {
        vfs_close(fd).expect("close terminal");
    }
    forget_processes(&[pid, child]);
}

/// Tests the error that each device reports for an open that both executes it and creates it
/// exclusively: a terminal reports that it exists, while the null device reports that it cannot be
/// executed.
#[test]
fn device_exclusive_execute_open_errors() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7427);
    set_current_process(pid);

    let flags: c_int =
        file_access_mode::O_EXEC | file_creation_flags::O_CREAT | file_creation_flags::O_EXCL;
    for (path, error) in [
        ("/dev/tty", Fat32Error::AlreadyExists),
        ("/dev/console", Fat32Error::AlreadyExists),
        ("/dev/null", Fat32Error::PermissionDenied),
    ] {
        assert_eq!(vfs_open(path, flags), Err(error), "{path}");
    }
    forget_processes(&[pid]);
}

// -- Pseudo-terminal tests ----------------------------------------------------

/// Returns the path of the slave of the pair of the master `master`.
fn slave_path(master: c_int) -> String {
    let index: u32 = vfs_pty_index(master).expect("pair index");
    alloc::format!("/dev/pts/{index}")
}

/// Opens a pair through `/dev/ptmx`, unlocks it, and opens its slave, both read-write.
fn open_pty_pair() -> (c_int, c_int) {
    let master: c_int = vfs_open("/dev/ptmx", file_access_mode::O_RDWR).expect("open ptmx");
    vfs_pty_set_locked(master, false).expect("unlock slave");
    let slave: c_int = vfs_open(&slave_path(master), file_access_mode::O_RDWR).expect("open slave");
    (master, slave)
}

/// Reads what a read of the pseudo-terminal `fd` returns now, as vfsd does.
fn pty_read(fd: c_int) -> Result<Vec<u8>, Fat32Error> {
    let mut buf: [u8; 64] = [0; 64];
    match vfs_pipe_peek(fd, &mut buf)? {
        PipeReadOutcome::Read(n) => {
            assert_eq!(vfs_pipe_consume(fd, n), Ok(n));
            Ok(buf[..n].to_vec())
        },
        PipeReadOutcome::Eof => Ok(Vec::new()),
        PipeReadOutcome::WouldBlock => Err(Fat32Error::FileLocked),
    }
}

/// Tests that `/dev/ptmx` allocates a pair whose slave appears in `/dev/pts` once unlocked, and
/// that both ends are pseudo-terminal descriptors that carry data both ways.
#[test]
fn pty_pairs_open_and_carry_data() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7601);
    set_current_process(pid);

    let master: c_int = vfs_open("/dev/ptmx", file_access_mode::O_RDWR).expect("open ptmx");
    let path: String = slave_path(master);
    let index: String = String::from(&path["/dev/pts/".len()..]);
    let listed: Vec<filesystem::DirEntry> = vfs_readdir("/dev/pts").expect("read /dev/pts");
    assert!(listed
        .iter()
        .any(|entry| entry.name() == index && entry.is_character_device()));
    assert_eq!(vfs_open(&path, file_access_mode::O_RDWR), Err(Fat32Error::IoError), "locked");
    vfs_pty_set_locked(master, false).expect("unlock slave");
    let slave: c_int = vfs_open(&path, file_access_mode::O_RDWR).expect("open slave");

    for fd in [master, slave] {
        assert_eq!(vfs_resolve(fd), Some((VfsRoute::Pty, fd)));
        assert_eq!(vfs_terminal_access(fd), Err(TtyError::NotTty), "not the console");
        assert!(vfs_tty_get_termios(fd).is_ok());
    }
    assert_eq!(vfs_pty_index(slave), Err(TtyError::NotTty), "only a master has a pair index");
    let (master_read, master_write): (u64, u64) = vfs_pty_channels(master).expect("channels");
    assert_eq!(vfs_pty_channels(slave), Some((master_write, master_read)));

    assert_eq!(vfs_pipe_write(master, b"ping\n"), Ok(PipeWriteOutcome::Wrote(5)));
    assert_eq!(pty_read(slave), Ok(b"ping\n".to_vec()));
    assert_eq!(pty_read(master), Ok(b"ping\r\n".to_vec()), "the input is echoed");
    assert_eq!(vfs_pipe_write(slave, b"pong\n"), Ok(PipeWriteOutcome::Wrote(5)));
    assert_eq!(vfs_poll(master, POLLIN), Ok(POLLIN));
    assert_eq!(pty_read(master), Ok(b"pong\r\n".to_vec()));
    assert_eq!(vfs_poll(master, POLLIN), Ok(0));

    let mut by_path: ::sysapi::sys_stat::stat = ::sysapi::sys_stat::stat::default();
    let mut by_fd: ::sysapi::sys_stat::stat = ::sysapi::sys_stat::stat::default();
    vfs_stat(&path, &mut by_path).expect("stat slave");
    vfs_fstat(slave, &mut by_fd).expect("fstat slave");
    assert_eq!(by_fd.st_mode & file_type::S_IFMT, file_type::S_IFCHR);
    assert_eq!(
        (by_fd.st_dev, by_fd.st_ino, by_fd.st_rdev),
        (by_path.st_dev, by_path.st_ino, by_path.st_rdev)
    );
    vfs_fstat(master, &mut by_fd).expect("fstat master");
    vfs_stat("/dev/ptmx", &mut by_path).expect("stat ptmx");
    assert_eq!(by_fd.st_rdev, ::sysapi::pty::PTMX_DEVICE);
    assert_eq!(by_fd.st_ino, by_path.st_ino);

    vfs_close(master).expect("close master");
    assert_eq!(vfs_stat(&path, &mut by_path), Err(Fat32Error::NotFound), "the slave is gone");
    assert_eq!(pty_read(slave), Ok(Vec::new()), "the slave is hung up");
    assert_eq!(vfs_pipe_write(slave, b"x"), Err(Fat32Error::IoError));
    vfs_close(slave).expect("close slave");
    forget_processes(&[pid]);
}

/// Tests that opening an end of a pseudo-terminal pair without a free descriptor fails and leaves
/// the pair as it was: a slave that could not open does not hang its master up.
#[test]
fn pty_open_without_free_descriptor_leaves_the_pair() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7605);
    set_current_process(pid);
    let master: c_int = vfs_open("/dev/ptmx", file_access_mode::O_RDWR).expect("open ptmx");
    vfs_pty_set_locked(master, false).expect("unlock slave");
    let path: String = slave_path(master);
    set_open_files_limits(master + 1, MAX_OPEN_FDS).expect("lower the limit");
    while vfs_dup(master).is_ok() {}

    let full: Result<c_int, Fat32Error> = Err(Fat32Error::TooManyOpenFiles);
    assert_eq!(vfs_open(&path, file_access_mode::O_RDWR), full, "no slave descriptor");
    assert_eq!(vfs_open("/dev/ptmx", file_access_mode::O_RDWR), full, "no master descriptor");
    assert_eq!(vfs_poll(master, POLLIN), Ok(0), "the master is not hung up");
    forget_processes(&[pid]);
}

/// Tests that each pair has its own terminal attributes and window size, which its two ends share,
/// apart from those of the console and of the other pairs.
#[test]
fn pty_terminal_state_is_per_pair() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = root_process_identifier();
    vfs_seed_root_console(pid);
    set_current_process(pid);

    let (master, slave) = open_pty_pair();
    let (other_master, other_slave) = open_pty_pair();
    let console: Winsize = vfs_tty_get_winsize(STDIN_FILENO).expect("console winsize");
    assert_eq!(vfs_tty_get_winsize(slave), Ok(Winsize::default()));
    let resized: Winsize = Winsize {
        ws_row: 25,
        ws_col: 80,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    vfs_tty_set_winsize(master, resized).expect("resize through the master");
    assert_eq!(vfs_tty_get_winsize(slave), Ok(resized));
    assert_eq!(vfs_tty_get_winsize(other_slave), Ok(Winsize::default()));
    assert_eq!(vfs_tty_get_winsize(STDIN_FILENO), Ok(console));

    let mut raw: Termios = vfs_tty_get_termios(slave).expect("slave termios");
    raw.c_lflag &= !::sysapi::termios::ICANON;
    vfs_tty_set_termios(slave, raw).expect("raw slave");
    assert_eq!(vfs_tty_get_termios(master), Ok(raw));
    assert_ne!(vfs_tty_get_termios(other_master), Ok(raw));
    assert_ne!(vfs_tty_get_termios(STDIN_FILENO), Ok(raw));

    for fd in [master, slave, other_master, other_slave] {
        vfs_close(fd).expect("close pseudo-terminal");
    }
    forget_processes(&[pid]);
}

/// Tests the errors of the paths of the pseudo-terminals.
#[test]
fn pty_path_errors() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7602);
    set_current_process(pid);

    let exclusive: c_int =
        file_access_mode::O_RDWR | file_creation_flags::O_CREAT | file_creation_flags::O_EXCL;
    assert_eq!(vfs_open("/dev/ptmx", exclusive), Err(Fat32Error::AlreadyExists));
    assert_eq!(vfs_open("/dev/ptmx", file_access_mode::O_EXEC), Err(Fat32Error::PermissionDenied));
    assert_eq!(vfs_open("/dev/ptmx/", file_access_mode::O_RDWR), Err(Fat32Error::NotADirectory));
    assert_eq!(vfs_open("/dev/pts", file_access_mode::O_WRONLY), Err(Fat32Error::NotAFile));
    assert_eq!(vfs_mkdir("/dev/pts"), Err(Fat32Error::AlreadyExists));
    assert_eq!(vfs_unlink("/dev/ptmx"), Err(Fat32Error::PermissionDenied));
    for path in ["/dev/pts/63", "/dev/pts/01", "/dev/pts/x", "/dev/pts/63/x"] {
        assert_eq!(vfs_open(path, file_access_mode::O_RDWR), Err(Fat32Error::NotFound), "{path}");
    }

    let (master, slave) = open_pty_pair();
    let path: String = slave_path(master);
    let mut stat: ::sysapi::sys_stat::stat = ::sysapi::sys_stat::stat::default();
    assert_eq!(vfs_stat(&alloc::format!("{path}/x"), &mut stat), Err(Fat32Error::NotADirectory));
    assert_eq!(vfs_fsync(slave), Err(Fat32Error::InvalidArgument));
    assert_eq!(vfs_pty_set_locked(slave, true), Err(TtyError::NotTty));
    vfs_close(slave).expect("close slave");
    vfs_close(master).expect("close master");
    forget_processes(&[pid]);
}

/// Tests that the exit of the process that holds the last descriptor of an end of a pair reports a
/// channel of the pair, and that the pair is reclaimed once both ends are closed.
#[test]
fn pty_process_exit_reports_channels() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let parent: ProcessIdentifier = ProcessIdentifier::from(0x7603);
    let child: ProcessIdentifier = ProcessIdentifier::from(0x7604);
    set_current_process(parent);

    let (master, slave) = open_pty_pair();
    let (master_read, _): (u64, u64) = vfs_pty_channels(master).expect("channels");
    let path: String = slave_path(master);
    vfs_fork_clone(parent, child).expect("fork pair");
    vfs_close(master).expect("close the master of the parent");
    let shared: ProcessExitReclaim = vfs_process_exit(parent);
    assert!(shared.pty_channels.is_empty(), "the child still holds both ends");

    let reclaim: ProcessExitReclaim = vfs_process_exit(child);
    assert_eq!(reclaim.pty_channels.len(), 2);
    assert!(reclaim.pty_channels.contains(&master_read));
    set_current_process(parent);
    let mut stat: ::sysapi::sys_stat::stat = ::sysapi::sys_stat::stat::default();
    assert_eq!(vfs_stat(&path, &mut stat), Err(Fat32Error::NotFound));
    assert_eq!(vfs_close(slave), Err(Fat32Error::InvalidFd), "the parent exited");
    forget_processes(&[parent, child]);
}

// -- DirectReadHandle tests --------------------------------------------------

/// Tests reading from a direct read handle.
#[test]
fn direct_read_basic() {
    let data: [u8; 5] = [1, 2, 3, 4, 5];
    // SAFETY: `data` outlives the handle, and nothing writes to it.
    let mut handle: DirectReadHandle = unsafe { DirectReadHandle::new(data.as_ptr(), data.len()) };
    let mut buf: [u8; 3] = [0; 3];

    let n: usize = handle.read(&mut buf);
    assert_eq!(n, 3, "should read 3 bytes");
    assert_eq!(buf, [1, 2, 3], "first 3 bytes");
}

/// Tests reading until EOF.
#[test]
fn direct_read_to_eof() {
    let data: [u8; 3] = [10, 20, 30];
    // SAFETY: `data` outlives the handle, and nothing writes to it.
    let mut handle: DirectReadHandle = unsafe { DirectReadHandle::new(data.as_ptr(), data.len()) };
    let mut buf: [u8; 10] = [0; 10];

    let n: usize = handle.read(&mut buf);
    assert_eq!(n, 3, "should read all 3 bytes");
    assert_eq!(&buf[..3], &[10, 20, 30]);

    let n2: usize = handle.read(&mut buf);
    assert_eq!(n2, 0, "should return 0 at EOF");
}

/// Tests reading with empty buffer.
#[test]
fn direct_read_empty_buffer() {
    let data: [u8; 3] = [1, 2, 3];
    // SAFETY: `data` outlives the handle, and nothing writes to it.
    let mut handle: DirectReadHandle = unsafe { DirectReadHandle::new(data.as_ptr(), data.len()) };
    let mut buf: [u8; 0] = [];

    let n: usize = handle.read(&mut buf);
    assert_eq!(n, 0, "empty buffer should read 0 bytes");
}

/// Tests SEEK_SET on a direct read handle.
#[test]
fn direct_seek_set() {
    let data: [u8; 5] = [1, 2, 3, 4, 5];
    // SAFETY: `data` outlives the handle, and nothing writes to it.
    let mut handle: DirectReadHandle = unsafe { DirectReadHandle::new(data.as_ptr(), data.len()) };

    // Read 2 bytes to advance position.
    let mut buf: [u8; 2] = [0; 2];
    handle.read(&mut buf);

    // Seek back to start.
    let pos: off_t = handle
        .seek(0, file_seek::SEEK_SET)
        .expect("SEEK_SET should succeed");
    assert_eq!(pos, 0, "position should be 0");

    // Read again.
    let n: usize = handle.read(&mut buf);
    assert_eq!(n, 2, "should read 2 bytes after seek");
    assert_eq!(buf, [1, 2], "should re-read first 2 bytes");
}

/// Tests SEEK_CUR on a direct read handle.
#[test]
fn direct_seek_cur() {
    let data: [u8; 5] = [1, 2, 3, 4, 5];
    // SAFETY: `data` outlives the handle, and nothing writes to it.
    let mut handle: DirectReadHandle = unsafe { DirectReadHandle::new(data.as_ptr(), data.len()) };

    // Read 2 bytes to advance position.
    let mut buf: [u8; 2] = [0; 2];
    handle.read(&mut buf);

    // Seek forward by 1 (relative).
    let pos: off_t = handle
        .seek(1, file_seek::SEEK_CUR)
        .expect("SEEK_CUR should succeed");
    assert_eq!(pos, 3, "position should be 3");

    // Read next byte.
    let mut one: [u8; 1] = [0];
    let n: usize = handle.read(&mut one);
    assert_eq!(n, 1);
    assert_eq!(one[0], 4, "should be the 4th byte");
}

/// Tests SEEK_END on a direct read handle.
#[test]
fn direct_seek_end() {
    let data: [u8; 5] = [1, 2, 3, 4, 5];
    // SAFETY: `data` outlives the handle, and nothing writes to it.
    let mut handle: DirectReadHandle = unsafe { DirectReadHandle::new(data.as_ptr(), data.len()) };

    let pos: off_t = handle
        .seek(0, file_seek::SEEK_END)
        .expect("SEEK_END should succeed");
    assert_eq!(pos, 5, "position should be at end");

    let pos2: off_t = handle
        .seek(-2, file_seek::SEEK_END)
        .expect("SEEK_END(-2) should succeed");
    assert_eq!(pos2, 3, "position should be 3");
}

/// Tests that seeking to a negative position fails.
#[test]
fn direct_seek_negative_fails() {
    let data: [u8; 5] = [1, 2, 3, 4, 5];
    // SAFETY: `data` outlives the handle, and nothing writes to it.
    let mut handle: DirectReadHandle = unsafe { DirectReadHandle::new(data.as_ptr(), data.len()) };

    let result = handle.seek(-1, file_seek::SEEK_SET);
    assert!(result.is_err(), "negative SEEK_SET should fail");
}

/// Tests that seeking past end fails.
#[test]
fn direct_seek_past_end_fails() {
    let data: [u8; 5] = [1, 2, 3, 4, 5];
    // SAFETY: `data` outlives the handle, and nothing writes to it.
    let mut handle: DirectReadHandle = unsafe { DirectReadHandle::new(data.as_ptr(), data.len()) };

    let result = handle.seek(6, file_seek::SEEK_SET);
    assert!(result.is_err(), "seeking past end should fail");
}

/// Tests that an invalid whence value fails.
#[test]
fn direct_seek_invalid_whence() {
    let data: [u8; 5] = [1, 2, 3, 4, 5];
    // SAFETY: `data` outlives the handle, and nothing writes to it.
    let mut handle: DirectReadHandle = unsafe { DirectReadHandle::new(data.as_ptr(), data.len()) };

    let result = handle.seek(0, 99);
    assert!(result.is_err(), "invalid whence should fail");
}

/// Tests the size accessor.
#[test]
fn direct_read_size() {
    let data: [u8; 42] = [0; 42];
    // SAFETY: `data` outlives the handle, and nothing writes to it.
    let handle: DirectReadHandle = unsafe { DirectReadHandle::new(data.as_ptr(), data.len()) };
    assert_eq!(handle.size(), 42, "size should match data length");
}

// -- VfsFileHandle::DirectRead dispatch tests --------------------------------

/// Tests VfsFileHandle::DirectRead read dispatch.
#[test]
fn vfs_handle_direct_read() {
    let data: [u8; 4] = [0xAA, 0xBB, 0xCC, 0xDD];
    // SAFETY: `data` outlives the handle, and nothing writes to it.
    let mut handle: VfsFileHandle =
        VfsFileHandle::DirectRead(unsafe { DirectReadHandle::new(data.as_ptr(), data.len()) });

    let mut buf: [u8; 4] = [0; 4];
    let n: usize = handle.read(&mut buf).expect("read should succeed");
    assert_eq!(n, 4);
    assert_eq!(buf, data);
}

/// Tests VfsFileHandle::DirectRead write fails (read-only).
#[test]
fn vfs_handle_direct_write_fails() {
    let data: [u8; 4] = [0; 4];
    // SAFETY: `data` outlives the handle, and nothing writes to it.
    let mut handle: VfsFileHandle =
        VfsFileHandle::DirectRead(unsafe { DirectReadHandle::new(data.as_ptr(), data.len()) });

    let result = handle.write(&[1, 2, 3]);
    assert!(result.is_err(), "writing to DirectRead should fail");
}

/// Tests VfsFileHandle::DirectRead seek dispatch.
#[test]
fn vfs_handle_direct_seek() {
    let data: [u8; 10] = [0; 10];
    // SAFETY: `data` outlives the handle, and nothing writes to it.
    let mut handle: VfsFileHandle =
        VfsFileHandle::DirectRead(unsafe { DirectReadHandle::new(data.as_ptr(), data.len()) });

    let pos: off_t = handle
        .seek(5, file_seek::SEEK_SET)
        .expect("seek should succeed");
    assert_eq!(pos, 5);
}

/// Tests VfsFileHandle::DirectRead size dispatch.
#[test]
fn vfs_handle_direct_size() {
    let data: [u8; 100] = [0; 100];
    // SAFETY: `data` outlives the handle, and nothing writes to it.
    let mut handle: VfsFileHandle =
        VfsFileHandle::DirectRead(unsafe { DirectReadHandle::new(data.as_ptr(), data.len()) });

    let size: u64 = handle.size().expect("size should succeed");
    assert_eq!(size, 100);
}

// -- flat allocation & resolution tests --------------------------------------

/// Tests that allocation is flat and lowest-free: descriptors are handed out from `0` upward and
/// a freed number is reused before any higher one. Every object draws from one flat range, so an
/// allocated descriptor is simply the smallest free number.
#[test]
fn alloc_is_lowest_free() {
    let _guard = FORK_TEST_GUARD.lock();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7401);
    set_current_process(pid);

    // A fresh process with no console seeded allocates from 0 upward.
    let a: c_int = vfs_alloc_hostfs(10, false, None, file_access_mode::O_RDONLY).expect("alloc a");
    let b: c_int = vfs_alloc_hostfs(11, false, None, file_access_mode::O_RDONLY).expect("alloc b");
    let c: c_int = vfs_alloc_hostfs(12, false, None, file_access_mode::O_RDONLY).expect("alloc c");
    assert_eq!((a, b, c), (0, 1, 2), "flat allocation hands out the lowest free numbers");
    assert!(
        [a, b, c].iter().all(|fd| (0..MAX_OPEN_FDS).contains(fd)),
        "an allocated descriptor must fall within the flat namespace"
    );

    // Freeing the middle descriptor makes it the lowest free, so the next alloc reuses it.
    vfs_close(b).expect("close b");
    let d: c_int = vfs_alloc_hostfs(13, false, None, file_access_mode::O_RDONLY).expect("alloc d");
    assert_eq!(d, b, "a freed number is reused before any higher one");

    forget_processes(&[pid]);
}

/// Tests that the first `open` in a process whose console slots are seeded returns `3`, because
/// `0`/`1`/`2` are occupied by the standard streams — the POSIX lowest-free expectation.
#[test]
fn first_open_after_console_seed_returns_three() {
    let _guard = FORK_TEST_GUARD.lock();
    let root: ProcessIdentifier = root_process_identifier();

    vfs_seed_root_console(root);
    set_current_process(root);
    let fd: c_int =
        vfs_alloc_hostfs(20, false, None, file_access_mode::O_RDONLY).expect("alloc after seed");
    assert_eq!(fd, 3, "console occupies 0/1/2, so the first open returns 3");

    // Closing stdin frees slot 0, which the lowest-free allocator then reuses ahead of 4.
    vfs_close(STDIN_FILENO).expect("close stdin");
    let reused: c_int = vfs_alloc_hostfs(21, false, None, file_access_mode::O_RDONLY)
        .expect("alloc after closing stdin");
    assert_eq!(reused, STDIN_FILENO, "closing stdin makes 0 the lowest free number");

    forget_processes(&[root]);
}

/// Tests that [`vfs_resolve`] answers a descriptor's backend from its slot handle: a console
/// token reports its stream number, a socket token its networkd descriptor, and every
/// vfsd-served handle the raw descriptor. An absent descriptor resolves to `None`.
#[test]
fn vfs_resolve_reports_backend_by_handle() {
    let _guard = FORK_TEST_GUARD.lock();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7411);
    set_current_process(pid);

    let console_fd: c_int =
        alloc_fd(VfsFileHandle::Console(ConsoleHandle::new(ConsoleStream::Stdout)))
            .expect("console alloc");
    let socket_fd: c_int =
        alloc_fd(VfsFileHandle::Socket(SocketHandle::new(77))).expect("socket alloc");
    let file_fd: c_int =
        vfs_alloc_hostfs(30, false, None, file_access_mode::O_RDONLY).expect("hostfs alloc");

    // The console token's backend is its stream number (stdout = 1), not its slot number.
    assert_eq!(
        vfs_resolve(console_fd),
        Some((VfsRoute::Console, STDOUT_FILENO)),
        "a console token resolves to its stream number"
    );
    assert_eq!(
        vfs_resolve(socket_fd),
        Some((VfsRoute::Socket, 77)),
        "a socket token resolves to its networkd descriptor"
    );
    assert_eq!(
        vfs_resolve(file_fd),
        Some((VfsRoute::Vfs, file_fd)),
        "a vfsd-served handle resolves to its raw descriptor"
    );
    assert_eq!(vfs_resolve(4096), None, "an absent descriptor resolves to None");

    forget_processes(&[pid]);
}

/// Tests that a host-backed descriptor records the access mode and `O_NONBLOCK` it was opened
/// with, while creation flags are not retained as status flags.
#[test]
fn hostfs_descriptor_records_open_status_flags() {
    let _guard = FORK_TEST_GUARD.lock();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7413);
    set_current_process(pid);

    let flags: c_int = file_access_mode::O_WRONLY
        | file_creation_flags::O_CREAT
        | file_creation_flags::O_TRUNC
        | file_status_flags::O_NONBLOCK;
    let fd: c_int = vfs_alloc_hostfs(90, false, None, flags).expect("hostfs alloc");
    let duplicate: c_int = vfs_dup(fd).expect("dup hostfs descriptor");
    let expected: c_int = file_access_mode::O_WRONLY | file_status_flags::O_NONBLOCK;
    assert_eq!(vfs_fcntl(fd, file_control_request::F_GETFL, 0), Ok(expected));
    assert_eq!(vfs_fcntl(duplicate, file_control_request::F_GETFL, 0), Ok(expected));

    forget_processes(&[pid]);
}

/// Tests that a host-backed descriptor records `O_APPEND`, which vfsd consults to send its writes
/// without an offset for hostfsd to append them, that its duplicates share it, and that `F_SETFL`
/// sets and clears it.
#[test]
fn hostfs_descriptor_records_append() {
    let _guard = FORK_TEST_GUARD.lock();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7436);
    set_current_process(pid);

    let flags: c_int = file_access_mode::O_RDWR | file_status_flags::O_APPEND;
    let fd: c_int = vfs_alloc_hostfs(91, false, None, flags).expect("hostfs alloc");
    let duplicate: c_int = vfs_dup(fd).expect("dup hostfs descriptor");
    assert_eq!(vfs_get_status_flags(duplicate), flags);
    vfs_fcntl(fd, file_control_request::F_SETFL, file_status_flags::O_NONBLOCK).expect("F_SETFL");
    let expected: c_int = file_access_mode::O_RDWR | file_status_flags::O_NONBLOCK;
    assert_eq!(vfs_fcntl(duplicate, file_control_request::F_GETFL, 0), Ok(expected));
    vfs_fcntl(fd, file_control_request::F_SETFL, file_status_flags::O_APPEND).expect("F_SETFL");
    assert_eq!(vfs_fcntl(duplicate, file_control_request::F_GETFL, 0), Ok(flags));

    forget_processes(&[pid]);
}

/// Tests that each `write()` through a descriptor of a local file whose open file description has
/// `O_APPEND` appends, whatever its offset, also through a duplicate, starting after the bytes that
/// the file held when it was opened, and leaves the offset at the end of the file, while `pwrite()`
/// writes at its offset and leaves the file offset unchanged.
#[test]
fn append_writes_at_end_of_file() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7437);
    set_current_process(pid);
    let mount: &str = "/append";
    crate::state::create_mount(mount, crate::state::MIN_FAT_SIZE).expect("create mount");

    let creation: c_int = file_access_mode::O_WRONLY | file_creation_flags::O_CREAT;
    let fd: c_int = vfs_open("/append/log", creation).expect("create the file");
    assert_eq!(vfs_write(fd, b"abcd"), Ok(4));
    vfs_close(fd).expect("close the file");

    // The first write appends after the bytes of the file, rather than at offset 0.
    let flags: c_int = file_access_mode::O_RDWR | file_status_flags::O_APPEND;
    let fd: c_int = vfs_open("/append/log", flags).expect("open the file to append");
    assert_eq!(vfs_write(fd, b"ef"), Ok(2));
    assert_eq!(vfs_lseek(fd, 0, file_seek::SEEK_CUR), Ok(6), "offset after the first append");
    assert_eq!(vfs_fcntl(fd, file_control_request::F_GETFL, 0), Ok(flags));

    // A duplicate shares the open file description, and appends wherever the offset is.
    let duplicate: c_int = vfs_dup(fd).expect("dup the descriptor");
    assert_eq!(vfs_lseek(duplicate, 0, file_seek::SEEK_SET), Ok(0));
    assert_eq!(vfs_write(duplicate, b"g"), Ok(1));
    assert_eq!(vfs_lseek(fd, 0, file_seek::SEEK_CUR), Ok(7), "the duplicate appended");

    // A positional write lands at its offset, and the next write still appends.
    assert_eq!(vfs_lseek(fd, 0, file_seek::SEEK_SET), Ok(0));
    assert_eq!(vfs_pwrite(fd, b"X", 1), Ok(1));
    assert_eq!(vfs_lseek(fd, 0, file_seek::SEEK_CUR), Ok(0), "pwrite() keeps the offset");
    assert_eq!(vfs_write(duplicate, b"h"), Ok(1));
    let mut contents: [u8; 16] = [0; 16];
    assert_eq!(vfs_pread(fd, &mut contents, 0), Ok(8));
    assert_eq!(&contents[..8], b"aXcdefgh");

    for fd in [duplicate, fd] {
        vfs_close(fd).expect("close descriptor");
    }
    crate::state::unmount(mount).expect("unmount filesystem");
    forget_processes(&[pid]);
}

/// Tests that `F_SETFL` sets and clears `O_APPEND` on the open file description of a local file,
/// which `F_GETFL` then reports, and that writes append only while it is set.
#[test]
fn setfl_sets_and_clears_append() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7438);
    set_current_process(pid);
    let mount: &str = "/setfl-append";
    crate::state::create_mount(mount, crate::state::MIN_FAT_SIZE).expect("create mount");

    let flags: c_int = file_access_mode::O_RDWR | file_creation_flags::O_CREAT;
    let fd: c_int = vfs_open("/setfl-append/file", flags).expect("create the file");
    let duplicate: c_int = vfs_dup(fd).expect("dup the descriptor");
    assert_eq!(vfs_write(fd, b"ab"), Ok(2));
    vfs_fcntl(fd, file_control_request::F_SETFL, file_status_flags::O_APPEND).expect("set");
    let appending: c_int = file_access_mode::O_RDWR | file_status_flags::O_APPEND;
    assert_eq!(vfs_fcntl(duplicate, file_control_request::F_GETFL, 0), Ok(appending));
    assert_eq!(vfs_lseek(fd, 0, file_seek::SEEK_SET), Ok(0));
    assert_eq!(vfs_write(duplicate, b"c"), Ok(1));
    assert_eq!(vfs_lseek(fd, 0, file_seek::SEEK_CUR), Ok(3), "the write appended");

    vfs_fcntl(duplicate, file_control_request::F_SETFL, 0).expect("clear");
    assert_eq!(vfs_fcntl(fd, file_control_request::F_GETFL, 0), Ok(file_access_mode::O_RDWR));
    assert_eq!(vfs_lseek(fd, 0, file_seek::SEEK_SET), Ok(0));
    assert_eq!(vfs_write(fd, b"X"), Ok(1));
    let mut contents: [u8; 8] = [0; 8];
    assert_eq!(vfs_pread(fd, &mut contents, 0), Ok(3));
    assert_eq!(&contents[..3], b"Xbc", "the write after F_SETFL(0) lands at the offset");

    for fd in [duplicate, fd] {
        vfs_close(fd).expect("close descriptor");
    }
    crate::state::unmount(mount).expect("unmount filesystem");
    forget_processes(&[pid]);
}

/// Tests that a write through a descriptor whose open file description has `O_APPEND`, but that is
/// not open for writing, fails with `EBADF` and leaves the offset of the description where it was,
/// also through a duplicate, so that both still read the file from there.
#[test]
fn failed_append_keeps_offset() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x743c);
    set_current_process(pid);
    let mount: &str = "/append-failure";
    crate::state::create_mount(mount, crate::state::MIN_FAT_SIZE).expect("create mount");

    let creation: c_int = file_access_mode::O_WRONLY | file_creation_flags::O_CREAT;
    let fd: c_int = vfs_open("/append-failure/file", creation).expect("create the file");
    assert_eq!(vfs_write(fd, b"abcd"), Ok(4));
    vfs_close(fd).expect("close the file");

    let flags: c_int = file_access_mode::O_RDONLY | file_status_flags::O_APPEND;
    let fd: c_int = vfs_open("/append-failure/file", flags).expect("open the file to read");
    let duplicate: c_int = vfs_dup(fd).expect("dup the descriptor");
    assert_eq!(vfs_write(fd, b"x"), Err(Fat32Error::InvalidFd), "not open for writing");
    assert_eq!(vfs_lseek(duplicate, 0, file_seek::SEEK_CUR), Ok(0), "offset after a failed write");
    let mut contents: [u8; 8] = [0; 8];
    assert_eq!(vfs_read(duplicate, &mut contents[..2]), Ok(2));
    assert_eq!(vfs_write(duplicate, b"x"), Err(Fat32Error::InvalidFd), "nor is the duplicate");
    assert_eq!(vfs_lseek(fd, 0, file_seek::SEEK_CUR), Ok(2), "offset after another failed write");
    assert_eq!(vfs_read(fd, &mut contents[2..]), Ok(2));
    assert_eq!(&contents[..4], b"abcd", "the file should be unchanged");

    for fd in [duplicate, fd] {
        vfs_close(fd).expect("close descriptor");
    }
    crate::state::unmount(mount).expect("unmount filesystem");
    forget_processes(&[pid]);
}

/// Tests that `read()` and `pread()` through a descriptor of a local file that is not open for
/// reading, and `write()` and `pwrite()` through one that is not open for writing, fail with
/// `EBADF` ([`Fat32Error::InvalidFd`]) wherever they start, also at and past the end of the file,
/// and also through a duplicate, and leave the file and the offset of the description as they were.
#[test]
fn io_not_permitted_by_access_mode_fails() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x743d);
    set_current_process(pid);
    let mount: &str = "/access-mode";
    crate::state::create_mount(mount, crate::state::MIN_FAT_SIZE).expect("create mount");
    let path: &str = "/access-mode/file";

    let creation: c_int = file_access_mode::O_WRONLY | file_creation_flags::O_CREAT;
    let fd: c_int = vfs_open(path, creation).expect("create the file");
    assert_eq!(vfs_write(fd, b"abcd"), Ok(4));
    vfs_close(fd).expect("close the file");

    let mut buf: [u8; 8] = [0; 8];
    let writer: c_int = vfs_open(path, file_access_mode::O_WRONLY).expect("open to write");
    let reader: c_int = vfs_open(path, file_access_mode::O_RDONLY).expect("open to read");
    let writer_duplicate: c_int = vfs_dup(writer).expect("dup the writer");
    let reader_duplicate: c_int = vfs_dup(reader).expect("dup the reader");
    for pos in [0, 2, 4, 10] {
        for fd in [writer, writer_duplicate] {
            assert_eq!(vfs_lseek(fd, pos, file_seek::SEEK_SET), Ok(pos));
            assert_eq!(vfs_read(fd, &mut buf), Err(Fat32Error::InvalidFd), "read at {pos}");
            assert_eq!(vfs_pread(fd, &mut buf, pos), Err(Fat32Error::InvalidFd), "pread at {pos}");
            assert_eq!(vfs_lseek(fd, 0, file_seek::SEEK_CUR), Ok(pos), "offset after reads");
        }
        for fd in [reader, reader_duplicate] {
            assert_eq!(vfs_lseek(fd, pos, file_seek::SEEK_SET), Ok(pos));
            assert_eq!(vfs_write(fd, b"x"), Err(Fat32Error::InvalidFd), "write at {pos}");
            assert_eq!(vfs_pwrite(fd, b"x", pos), Err(Fat32Error::InvalidFd), "pwrite at {pos}");
            assert_eq!(vfs_lseek(fd, 0, file_seek::SEEK_CUR), Ok(pos), "offset after writes");
        }
    }
    assert_eq!(vfs_pread(reader, &mut buf, 0), Ok(4));
    assert_eq!(&buf[..4], b"abcd", "the file should be unchanged");

    for fd in [writer_duplicate, reader_duplicate, writer, reader] {
        vfs_close(fd).expect("close descriptor");
    }
    crate::state::unmount(mount).expect("unmount filesystem");
    forget_processes(&[pid]);
}

/// Tests that descriptors opened separately on one local file, also by names that differ in case or
/// by its short (8.3) name, share it: each sees what the others write, a descriptor opened
/// afterwards reads it all, and an open with `O_TRUNC` truncates the file for all of them. A
/// descriptor opened for reading still cannot write, names that differ in the case of other than
/// ASCII letters name other files, and descriptors opened separately with `O_APPEND` append after
/// each other's bytes.
#[test]
fn separate_opens_share_the_file() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7439);
    set_current_process(pid);
    let mount: &str = "/shared-open";
    crate::state::create_mount(mount, crate::state::MIN_FAT_SIZE).expect("create mount");

    let flags: c_int = file_access_mode::O_RDWR | file_creation_flags::O_CREAT;
    let first: c_int = vfs_open("/shared-open/Long File Name.txt", flags).expect("open the file");
    let second: c_int = vfs_open("/shared-open/longfi~1.txt", flags).expect("open its short name");
    assert_eq!(vfs_write(first, b"ab"), Ok(2));
    assert_eq!(vfs_pwrite(second, b"cd", 2), Ok(2));
    let mut contents: [u8; 8] = [0; 8];
    assert_eq!(vfs_pread(first, &mut contents, 0), Ok(4));
    assert_eq!(&contents[..4], b"abcd", "the first descriptor sees the bytes of the second");

    let reader: c_int = vfs_open("/shared-open/LONG FILE NAME.TXT", file_access_mode::O_RDONLY)
        .expect("open to read");
    assert_eq!(vfs_read(reader, &mut contents), Ok(4));
    assert_eq!(&contents[..4], b"abcd", "a later descriptor reads all the bytes");
    assert_eq!(vfs_write(reader, b"x"), Err(Fat32Error::InvalidFd));

    let truncating: c_int = file_access_mode::O_WRONLY | file_creation_flags::O_TRUNC;
    let third: c_int =
        vfs_open("/shared-open/Long File Name.txt", truncating).expect("open to truncate");
    assert_eq!(vfs_lseek(first, 0, file_seek::SEEK_END), Ok(0), "the file is empty for all");

    let lower: c_int = vfs_open("/shared-open/\u{e9}", flags).expect("open the lower-case name");
    let upper: c_int = vfs_open("/shared-open/\u{c9}", flags).expect("open the upper-case name");
    assert_eq!(vfs_write(lower, b"x"), Ok(1));
    assert_eq!(vfs_lseek(upper, 0, file_seek::SEEK_END), Ok(0), "the names name other files");

    // Descriptors opened separately with `O_APPEND` append after each other's bytes.
    let append: c_int = flags | file_status_flags::O_APPEND;
    let fourth: c_int = vfs_open("/shared-open/log", append).expect("open the log");
    let fifth: c_int = vfs_open("/shared-open/log", append).expect("open the log again");
    assert_eq!(vfs_write(fourth, b"ab"), Ok(2));
    assert_eq!(vfs_write(fifth, b"cd"), Ok(2));
    assert_eq!(vfs_write(fourth, b"ef"), Ok(2));
    assert_eq!(vfs_lseek(fourth, 0, file_seek::SEEK_CUR), Ok(6), "offset of the last append");
    assert_eq!(vfs_lseek(fifth, 0, file_seek::SEEK_CUR), Ok(4), "offset of its own append");
    assert_eq!(vfs_pread(fifth, &mut contents, 0), Ok(6));
    assert_eq!(&contents[..6], b"abcdef");
    let mut log: crate::File = crate::file::open("/shared-open/log").expect("open the log to read");
    assert_eq!(log.seek(file_seek::SEEK_SET, 4), Ok(4));
    vfs_ftruncate(fourth, 2).expect("shrink the log");
    assert_eq!(log.read(&mut contents), Ok(0), "nothing is read past the end");
    assert_eq!(log.seek(file_seek::SEEK_CUR, -3), Ok(1), "a relative seek starts at the handle");
    drop(log);
    // Times set on an open file stay once a descriptor of the file grows it.
    let day: i64 = 19_675 * 86_400;
    filesystem::set_times(&resolve("/shared-open/log"), Some(day), None).expect("set the times");
    assert_eq!(vfs_write(fourth, b"gh"), Ok(2));
    assert_eq!(crate::file::stat("/shared-open/log").map(|stat| stat.atime()), Ok(day));

    for fd in [fifth, fourth, upper, lower, third, reader, second, first] {
        vfs_close(fd).expect("close descriptor");
    }
    crate::state::unmount(mount).expect("unmount filesystem");
    forget_processes(&[pid]);
}

/// Tests that an open file keeps its data for its descriptors, which keep writing it, when it is
/// renamed, when its directory is renamed, also by short (8.3) names, when it is unlinked, and when
/// another file replaces it, that an unlinked file is not listed, and that it is removed once it is
/// closed, while its unlink, or its rename into a full root, fails before it moves the file.
#[test]
fn open_files_follow_renames_and_unlinks() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x743b);
    set_current_process(pid);
    let mount: &str = "/open-moves";
    crate::state::create_mount(mount, crate::state::MIN_FAT_SIZE).expect("create mount");
    vfs_mkdir("/open-moves/Long Directory").expect("create directory");

    let flags: c_int = file_access_mode::O_RDWR | file_creation_flags::O_CREAT;
    let fd: c_int = vfs_open("/open-moves/Long Directory/file", flags).expect("open the file");
    assert_eq!(vfs_write(fd, b"ab"), Ok(2));
    vfs_rename("/open-moves/LONGDI~1/file", "/open-moves/Long Directory/moved")
        .expect("rename the file");
    assert_eq!(vfs_write(fd, b"cd"), Ok(2));
    vfs_rename("/open-moves/LONGDI~1", "/open-moves/renamed").expect("rename the directory");
    vfs_unlink("/open-moves/renamed/moved").expect("unlink the file");
    assert_eq!(crate::file::stat("/open-moves/renamed/moved"), Err(Fat32Error::NotFound));
    assert_eq!(vfs_write(fd, b"ef"), Ok(2));
    let mut contents: [u8; 8] = [0; 8];
    assert_eq!(vfs_pread(fd, &mut contents, 0), Ok(6));
    assert_eq!(&contents[..6], b"abcdef", "the unlinked file keeps its data");

    // A file that replaces an open one leaves the data of the open one to its descriptors.
    let target: c_int = vfs_open("/open-moves/target", flags).expect("open the target");
    assert_eq!(vfs_write(target, b"old"), Ok(3));
    let source: c_int = vfs_open("/open-moves/source", flags).expect("create the source");
    assert_eq!(vfs_write(source, b"new"), Ok(3));
    vfs_rename("/open-moves/source", "/open-moves/target").expect("replace the target");
    assert_eq!(vfs_pread(target, &mut contents, 0), Ok(3));
    assert_eq!(&contents[..3], b"old", "the replaced file keeps its data");
    let mut names: Vec<String> = vfs_readdir(mount)
        .expect("list the mount")
        .iter()
        .map(|entry| String::from(entry.name()))
        .collect();
    names.sort();
    assert_eq!(names, ["renamed", "target"], "unlinked files are not listed");

    // Their hidden entries are the table's alone, while a file of a user named alike is listed.
    let fat_root = || -> Vec<String> {
        crate::state::with_state(|state| {
            let mount = state.vfs().mounts().find(|entry| entry.path() == mount);
            let root: ::fat32::FatResolvedPath = ::fat32::FatResolvedPath::new(String::new())?;
            let entries = mount.ok_or(Fat32Error::NotFound)?.fat().read_dir(&root)?;
            Ok(entries.into_iter().map(|entry| entry.name).collect())
        })
        .expect("list the root of the mount")
    };
    let hidden: Option<String> = fat_root()
        .into_iter()
        .find(|name| name.starts_with(".nanvix-"));
    let hidden: String = format!("{mount}/{}", hidden.expect("find a hidden entry"));
    assert_eq!(vfs_open(&hidden, flags), Err(Fat32Error::PermissionDenied));
    assert_eq!(vfs_rename(&hidden, "/open-moves/saved"), Err(Fat32Error::PermissionDenied));
    vfs_close(vfs_open("/open-moves/renamed/.nanvix-unlinked-0", flags).expect("alike"))
        .expect("close the file");
    assert_eq!(
        vfs_readdir("/open-moves/renamed")
            .expect("list the directory")
            .len(),
        1
    );

    for fd in [source, target, fd] {
        vfs_close(fd).expect("close descriptor");
    }
    assert_eq!(fat_root().len(), 2, "closing the unlinked files removes them");

    // With the root full, whose size is fixed on FAT12, the unlink of an open file and its rename
    // into the root fail before they move it.
    let fd: c_int = vfs_open("/open-moves/renamed/file", flags).expect("open a file");
    let mut count: usize = 0;
    while let Ok(filler) = vfs_open(&format!("/open-moves/{count}"), flags) {
        vfs_close(filler).expect("close a filler");
        count += 1;
    }
    assert!(vfs_unlink("/open-moves/renamed/file").is_err(), "the root has no room left");
    assert!(vfs_rename("/open-moves/renamed/file", "/open-moves/moved").is_err());
    // `Z`, as `0`, is its own short name, so it takes the room of `0`, its single directory entry.
    vfs_rename("/open-moves/0", "/open-moves/Z").expect("rename in place, in the full root");
    // Hiding an open file that a rename replaces can take the room that the rename needs. Each
    // filler takes one directory entry: this frees a run of five, for the long name, and one of
    // three, for the hidden name.
    for filler in [10, 9, 8, 7, 6, 4, 3, 2] {
        vfs_unlink(&format!("/open-moves/{}", count - filler)).expect("unlink a filler");
    }
    let long: String = format!("/open-moves/{}", "t".repeat(40));
    let replaced: c_int = vfs_open(&long, flags).expect("open a file with a long name");
    assert!(vfs_rename("/open-moves/renamed/file", &long).is_err(), "the root has no room left");
    assert!(crate::file::stat("/open-moves/renamed/file").is_ok(), "the file stays in place");
    vfs_close(replaced).expect("close descriptor");
    vfs_close(fd).expect("close descriptor");
    crate::state::unmount(mount).expect("unmount filesystem");
    forget_processes(&[pid]);
}

/// Tests that a file whose entry has no long name, as other tools write, stays in place when its
/// rename to a name that needs one fails, in the full root of its mount.
#[test]
fn rename_of_short_entry_into_full_root_keeps_it() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x743e);
    set_current_process(pid);
    let (ptr, size): (*mut u8, usize) = leak_image_with_data_file();
    // SAFETY: The image is leaked, and nothing else uses it.
    let image: &mut [u8] = unsafe { core::slice::from_raw_parts_mut(ptr, size) };
    let entry: usize = image
        .windows(11)
        .position(|name| name == b"DATA    TXT")
        .expect("entry");
    // FAT ignores a long name whose checksum is wrong, but its slot stays in use.
    image[entry - 19] ^= 0xff;
    // SAFETY: The image is leaked, and nothing else uses it.
    unsafe { crate::state::mount_image("/short-entry", ptr, size, false) }.expect("mount image");
    let flags: c_int = file_access_mode::O_RDWR | file_creation_flags::O_CREAT;
    let mut count: usize = 0;
    while let Ok(filler) = vfs_open(&format!("/short-entry/{count}"), flags) {
        vfs_close(filler).expect("close a filler");
        count += 1;
    }
    assert!(vfs_rename("/short-entry/data.txt", "/short-entry/b.txt").is_err(), "no room is left");
    assert!(crate::file::stat("/short-entry/data.txt").is_ok(), "the file stays in place");
    forget_processes(&[pid]);
}

// -- Standard descriptor alias tests ----------------------------------------

/// Tests that opening a standard-descriptor alias duplicates the descriptor it names: the new
/// descriptor shares the open file description, ignores the flags that would create a new one,
/// and takes `O_CLOEXEC` as its own descriptor flag.
#[test]
fn descriptor_alias_open_shares_description() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7414);
    set_current_process(pid);
    let mount: &str = "/stdio-alias";
    crate::state::create_mount(mount, crate::state::MIN_FAT_SIZE).expect("create mount");

    // A fresh process receives the lowest free descriptor.
    let create_flags: c_int = file_access_mode::O_RDWR | file_creation_flags::O_CREAT;
    let file: c_int = vfs_open("/stdio-alias/file", create_flags).expect("create file");
    assert_eq!(file, STDIN_FILENO);
    assert_eq!(vfs_write(file, b"hello"), Ok(5));
    assert_eq!(vfs_dup2(file, STDOUT_FILENO), Ok(STDOUT_FILENO));

    let flags: c_int = file_access_mode::O_WRONLY
        | file_creation_flags::O_CREAT
        | file_creation_flags::O_TRUNC
        | file_status_flags::O_APPEND;
    let alias: c_int = vfs_open("/dev/stdout", flags).expect("open /dev/stdout");
    assert_eq!(vfs_fcntl(alias, file_control_request::F_GETFL, 0), Ok(file_access_mode::O_RDWR));
    assert_eq!(vfs_fcntl(alias, file_control_request::F_GETFD, 0), Ok(0));
    assert_eq!(vfs_lseek(alias, 0, file_seek::SEEK_CUR), Ok(5), "the offset is shared");
    assert_eq!(vfs_write(alias, b"!"), Ok(1));
    assert_eq!(vfs_lseek(file, 0, file_seek::SEEK_CUR), Ok(6), "the offset is shared");

    let cloexec_flags: c_int = file_access_mode::O_RDONLY | file_creation_flags::O_CLOEXEC;
    let cloexec: c_int = vfs_open("/dev/stdin", cloexec_flags).expect("open /dev/stdin");
    assert_eq!(vfs_fcntl(cloexec, file_control_request::F_GETFD, 0), Ok(FD_CLOEXEC));

    let mut by_alias: ::sysapi::sys_stat::stat = ::sysapi::sys_stat::stat::default();
    let mut by_fd: ::sysapi::sys_stat::stat = ::sysapi::sys_stat::stat::default();
    vfs_stat("/dev/stdout", &mut by_alias).expect("stat /dev/stdout");
    vfs_fstat(file, &mut by_fd).expect("fstat file");
    assert_eq!(by_alias.st_mode & file_type::S_IFMT, file_type::S_IFREG);
    assert_eq!((by_alias.st_dev, by_alias.st_ino), (by_fd.st_dev, by_fd.st_ino));
    assert_eq!(by_alias.st_size, 6, "O_TRUNC must not truncate the named file");
    assert_eq!(vfs_access("/dev/stdout"), Ok(()));

    let exclusive_flags: c_int =
        file_access_mode::O_WRONLY | file_creation_flags::O_CREAT | file_creation_flags::O_EXCL;
    let directory_flags: c_int = file_access_mode::O_RDONLY | file_creation_flags::O_DIRECTORY;
    assert_eq!(vfs_open("/dev/stdout", exclusive_flags), Err(Fat32Error::AlreadyExists));
    assert_eq!(
        vfs_open("/dev/stdout", file_access_mode::O_EXEC),
        Err(Fat32Error::PermissionDenied)
    );
    assert_eq!(vfs_open("/dev/stdout", directory_flags), Err(Fat32Error::NotADirectory));
    assert_eq!(
        vfs_open("/dev/stdout/", file_access_mode::O_RDONLY),
        Err(Fat32Error::NotADirectory)
    );
    assert_eq!(
        vfs_open("/dev/stdout/child", file_access_mode::O_RDONLY),
        Err(Fat32Error::NotADirectory)
    );
    assert_eq!(vfs_stat("/dev/stdout/", &mut by_alias), Err(Fat32Error::NotADirectory));
    assert_eq!(vfs_access("/dev/stdout/"), Err(Fat32Error::NotADirectory));
    assert_eq!(vfs_chdir("/dev/stdout"), Err(Fat32Error::NotADirectory));
    assert_eq!(vfs_unlink("/dev/stdout"), Err(Fat32Error::PermissionDenied));

    for fd in [cloexec, alias, STDOUT_FILENO, file] {
        vfs_close(fd).expect("close descriptor");
    }
    crate::state::unmount(mount).expect("unmount filesystem");
    forget_processes(&[pid]);
}

/// Tests that a standard-descriptor alias grants only the access its descriptor permits, follows
/// the descriptor's backend, and names nothing once the descriptor is closed.
#[test]
fn descriptor_alias_follows_descriptor_access() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7415);
    set_current_process(pid);

    let (read_end, write_end): (c_int, c_int) = vfs_pipe().expect("create pipe");
    assert_eq!((read_end, write_end), (STDIN_FILENO, STDOUT_FILENO));
    let console: c_int =
        alloc_fd(VfsFileHandle::Console(ConsoleHandle::new(ConsoleStream::Stderr)))
            .expect("console alloc");
    assert_eq!(console, STDERR_FILENO);

    assert_eq!(
        vfs_open("/dev/stdin", file_access_mode::O_WRONLY),
        Err(Fat32Error::PermissionDenied)
    );
    assert_eq!(vfs_open("/dev/stdin", file_access_mode::O_RDWR), Err(Fat32Error::PermissionDenied));
    assert_eq!(
        vfs_open("/dev/stdout", file_access_mode::O_RDONLY),
        Err(Fat32Error::PermissionDenied)
    );
    assert_eq!(
        vfs_open("/dev/stderr", file_access_mode::O_RDONLY),
        Err(Fat32Error::PermissionDenied)
    );
    assert_eq!(
        vfs_open("/dev/stdin", file_access_mode::O_ACCMODE),
        Err(Fat32Error::InvalidArgument)
    );

    let reader: c_int =
        vfs_open("/dev/stdin", file_access_mode::O_RDONLY).expect("open /dev/stdin");
    let writer: c_int =
        vfs_open("/dev/stdout", file_access_mode::O_WRONLY).expect("open /dev/stdout");
    let error: c_int =
        vfs_open("/dev/stderr", file_access_mode::O_WRONLY).expect("open /dev/stderr");
    assert_eq!(vfs_pipe_id(reader), vfs_pipe_id(read_end));
    assert_eq!(vfs_pipe_id(writer), vfs_pipe_id(write_end));
    assert_eq!(vfs_resolve(error), Some((VfsRoute::Console, STDERR_FILENO)));

    let mut metadata: ::sysapi::sys_stat::stat = ::sysapi::sys_stat::stat::default();
    vfs_stat("/dev/stdin", &mut metadata).expect("stat /dev/stdin");
    assert_eq!(metadata.st_mode & file_type::S_IFMT, file_type::S_IFIFO);
    vfs_stat("/dev/stderr", &mut metadata).expect("stat /dev/stderr");
    assert_eq!(metadata.st_mode & file_type::S_IFMT, file_type::S_IFCHR);

    // A closed standard descriptor leaves its alias naming nothing.
    vfs_close(STDERR_FILENO).expect("close stderr");
    let stderr_flags: c_int = file_access_mode::O_WRONLY | file_creation_flags::O_CREAT;
    assert_eq!(vfs_open("/dev/stderr", stderr_flags), Err(Fat32Error::NotFound));
    assert_eq!(vfs_stat("/dev/stderr", &mut metadata), Err(Fat32Error::NotFound));
    assert_eq!(vfs_access("/dev/stderr"), Err(Fat32Error::NotFound));

    forget_processes(&[pid]);
}

/// Tests that an open that requires a directory through a standard-descriptor alias duplicates the
/// descriptor that the alias names if it is a directory, whatever its handle is, although the alias
/// itself is not a directory.
#[test]
fn descriptor_alias_meets_directory_requirement() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7426);
    set_current_process(pid);
    let mount: &str = "/alias-directory";
    crate::state::create_mount(mount, crate::state::MIN_FAT_SIZE).expect("create mount");

    // A fresh process receives the lowest free descriptor, so the directory is the standard input.
    let directory_flags: c_int = file_access_mode::O_RDONLY | file_creation_flags::O_DIRECTORY;
    assert_eq!(vfs_open(mount, directory_flags), Ok(STDIN_FILENO));
    let open_through_alias = || {
        let input: OpenFile = entry_arc(STDIN_FILENO).expect("standard input should exist");
        for (path, flags) in [
            ("/dev/stdin", directory_flags),
            ("/dev/stdin/", file_access_mode::O_RDONLY),
        ] {
            let fd: c_int = vfs_open(path, flags).expect("open directory through its alias");
            let file: OpenFile = entry_arc(fd).expect("alias descriptor should exist");
            assert!(
                Arc::ptr_eq(&file, &input),
                "{path} should share the open file description of the standard input"
            );
            vfs_close(fd).expect("close alias descriptor");
        }
    };
    open_through_alias();

    // Then the standard input names a directory of the host filesystem.
    let host: c_int =
        vfs_alloc_hostfs(77, true, Some(String::from("/host-alias")), file_access_mode::O_RDONLY)
            .expect("open host directory");
    assert_eq!(vfs_dup2(host, STDIN_FILENO), Ok(STDIN_FILENO));
    open_through_alias();

    for fd in [STDIN_FILENO, host] {
        vfs_close(fd).expect("close directory");
    }
    crate::state::unmount(mount).expect("unmount filesystem");
    forget_processes(&[pid]);
}

// -- fork() per-process descriptor table tests -------------------------------

/// Returns the recorded working directory of a process, or `None` if it has no state.
fn registry_cwd(pid: ProcessIdentifier) -> Option<String> {
    PROCESSES.lock().get(&pid).map(|state| state.cwd.clone())
}

/// Returns the number of open descriptor slots held by a process.
fn registry_open_fd_count(pid: ProcessIdentifier) -> usize {
    PROCESSES
        .lock()
        .get(&pid)
        .map(|state| state.slots.len())
        .unwrap_or(0)
}

/// Returns the descriptor-table generation recorded for a process, or `None` if it has no state.
fn registry_generation(pid: ProcessIdentifier) -> Option<u64> {
    PROCESSES.lock().get(&pid).map(|state| state.generation)
}

/// Reads the virtual position of a process's descriptor through its shared open file
/// description.
fn fd_virtual_pos(pid: ProcessIdentifier, fd: c_int) -> Option<off_t> {
    let procs = PROCESSES.lock();
    let state = procs.get(&pid)?;
    let entry: OpenFile = state.slots.get(&fd)?.file.clone();
    let pos: off_t = entry.lock().virtual_pos;
    Some(pos)
}

/// Writes the virtual position of a process's descriptor through its shared open file
/// description.
fn set_fd_virtual_pos(pid: ProcessIdentifier, fd: c_int, pos: off_t) {
    let procs = PROCESSES.lock();
    if let Some(state) = procs.get(&pid) {
        if let Some(slot) = state.slots.get(&fd) {
            slot.file.lock().virtual_pos = pos;
        }
    }
}

/// Removes all recorded state for the given processes (test cleanup).
fn forget_processes(pids: &[ProcessIdentifier]) {
    let mut procs = PROCESSES.lock();
    for pid in pids {
        procs.remove(pid);
    }
    CURRENT_PID.store(0, Ordering::Relaxed);
    // Clear the one-shot root-seeding latch so a later test starts from a pristine state.
    ROOT_CONSOLE_SEEDED.store(false, Ordering::Relaxed);
    *CONSOLE_TERMINAL.lock() = None;
}

/// Allocates a descriptor for `handle` in the current process, with no descriptor or status flags.
fn alloc_fd(handle: VfsFileHandle) -> Result<c_int, Fat32Error> {
    alloc_fd_with_flags(handle, FdFlags::default(), 0)
}

/// Tests file creation mask normalization, fork inheritance, and exec preservation.
#[test]
fn umask_follows_process_lifecycle() {
    let _guard = FORK_TEST_GUARD.lock();
    let (parent, child): (ProcessIdentifier, ProcessIdentifier) =
        (ProcessIdentifier::from(0x7103), ProcessIdentifier::from(0x7104));

    set_current_process(parent);
    assert_eq!(vfs_umask(0o1277), 0, "a new process starts with an empty mask");
    assert_eq!(vfs_apply_umask(0o7777), 0o7500, "only the low nine permission bits are masked");

    vfs_fork_clone(parent, child).expect("fork clone should succeed");
    set_current_process(child);
    assert_eq!(vfs_apply_umask(0o7777), 0o7500, "a child inherits its parent's mask");

    drop(vfs_exec_cloexec(child));
    assert_eq!(vfs_apply_umask(0o7777), 0o7500, "exec must preserve the process mask");
    assert_eq!(vfs_umask(0), 0o277, "umask returns the normalized previous mask");

    set_current_process(parent);
    assert_eq!(vfs_apply_umask(0o7777), 0o7500, "the child's mask change is isolated");

    forget_processes(&[parent, child]);
}

/// Sets the limits on open files of the current process to `soft` and `hard`.
fn set_open_files_limits(soft: c_int, hard: c_int) -> Result<(), ErrorCode> {
    let limits: rlimit = rlimit {
        rlim_cur: soft as rlim_t,
        rlim_max: hard as rlim_t,
    };
    vfs_setrlimit(RLIMIT_NOFILE, limits)
}

/// Returns the soft and hard limits on open files of the current process.
fn open_files_limits() -> (rlim_t, rlim_t) {
    let limits: rlimit = vfs_getrlimit(RLIMIT_NOFILE).expect("getrlimit should succeed");
    (limits.rlim_cur, limits.rlim_max)
}

/// Tests the rules that the limits on open files follow, their inheritance by a child of `fork()`,
/// and that `exec()` keeps them.
#[test]
fn open_files_limits_follow_process_lifecycle() {
    let _guard = FORK_TEST_GUARD.lock();
    let (parent, child): (ProcessIdentifier, ProcessIdentifier) =
        (ProcessIdentifier::from(0x7105), ProcessIdentifier::from(0x7106));
    let max: rlim_t = MAX_OPEN_FDS as rlim_t;

    set_current_process(parent);
    assert_eq!(open_files_limits(), (max, max), "a process may open every descriptor");
    assert_eq!(vfs_getrlimit(RLIMIT_CORE).unwrap_err(), ErrorCode::InvalidArgument);
    assert_eq!(set_open_files_limits(9, 8), Err(ErrorCode::InvalidArgument), "soft above hard");
    let raised: Result<(), ErrorCode> = set_open_files_limits(8, MAX_OPEN_FDS + 1);
    assert_eq!(raised, Err(ErrorCode::OperationNotPermitted), "the hard limit cannot be raised");
    assert_eq!(open_files_limits(), (max, max), "failed calls change nothing");
    set_open_files_limits(8, 64).expect("limits can be lowered");

    vfs_fork_clone(parent, child).expect("fork clone should succeed");
    set_current_process(child);
    assert_eq!(open_files_limits(), (8, 64), "a child inherits its parent's limits");
    set_open_files_limits(64, 64).expect("the soft limit can be raised up to the hard limit");
    let raised: Result<(), ErrorCode> = set_open_files_limits(64, 65);
    assert_eq!(raised, Err(ErrorCode::OperationNotPermitted), "nor can a lowered hard limit");
    drop(vfs_exec_cloexec(child));
    assert_eq!(open_files_limits(), (64, 64), "exec keeps the limits");

    set_current_process(parent);
    assert_eq!(open_files_limits(), (8, 64), "the child's limit change is isolated");

    forget_processes(&[parent, child]);
}

/// Tests that descriptors are allocated only below the soft limit on open files, which may be lower
/// than descriptors that are open.
#[test]
fn descriptors_obey_the_soft_open_files_limit() {
    let _guard = FORK_TEST_GUARD.lock();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7107);
    set_current_process(pid);

    let fd: c_int = vfs_alloc_hostfs(70, false, None, file_access_mode::O_RDONLY).expect("alloc");
    let high: c_int = vfs_dup_from(fd, 8).expect("dup above the future limit");
    set_open_files_limits(2, MAX_OPEN_FDS).expect("the soft limit can be lowered below it");

    assert_eq!(vfs_dup(fd).expect("dup below the limit"), 1, "lowest free descriptor");
    assert_eq!(vfs_dup(fd).unwrap_err(), Fat32Error::TooManyOpenFiles, "no free descriptor");
    let opened: Result<c_int, Fat32Error> =
        vfs_alloc_hostfs(71, false, None, file_access_mode::O_RDONLY);
    assert_eq!(opened, Err(Fat32Error::TooManyOpenFiles), "opens obey the limit");
    assert_eq!(vfs_dup_from(fd, 2).unwrap_err(), Fat32Error::InvalidArgument, "F_DUPFD at it");
    assert_eq!(vfs_dup2(fd, 2).unwrap_err(), Fat32Error::InvalidFd, "dup2() onto the limit");
    assert_eq!(vfs_dup2(fd, high).unwrap_err(), Fat32Error::InvalidFd, "dup2() above it");
    assert_eq!(vfs_dup2(high, high), Ok(high), "dup2() of a descriptor onto itself is a no-op");
    assert_eq!(vfs_hostfs_remote_fd(high), Some(70), "descriptors above the limit stay open");
    vfs_close(high).expect("descriptors above the limit can be closed");

    // Under a soft limit of zero, `dup()` finds no free descriptor, and `F_DUPFD` no valid minimum.
    set_open_files_limits(0, MAX_OPEN_FDS).expect("the soft limit can be lowered to zero");
    assert_eq!(vfs_dup(fd).unwrap_err(), Fat32Error::TooManyOpenFiles, "dup() under zero");
    assert_eq!(vfs_dup_from(fd, 0).unwrap_err(), Fat32Error::InvalidArgument, "F_DUPFD under zero");

    forget_processes(&[pid]);
}

/// Tests that the descriptor-table generation advances on every table mutation (open, flag
/// change, close) and is inherited by a forked child.
#[test]
fn generation_advances_on_table_mutations() {
    let _guard = FORK_TEST_GUARD.lock();
    let (parent, child): (ProcessIdentifier, ProcessIdentifier) =
        (ProcessIdentifier::from(0x7101), ProcessIdentifier::from(0x7102));

    set_current_process(parent);
    let start: u64 = vfs_current_generation();

    // Allocating a descriptor (open) advances the generation.
    let fd: c_int = vfs_alloc_hostfs(50, false, None, file_access_mode::O_RDONLY)
        .expect("alloc should succeed");
    let after_open: u64 = vfs_current_generation();
    assert!(after_open > start, "open must advance the generation");

    // A per-descriptor flag change advances the generation.
    let mut flags: FdFlags = FdFlags::default();
    flags.set_close_on_exec(true);
    vfs_set_fd_flags(fd, flags).expect("set fd flags should succeed");
    let after_flags: u64 = vfs_current_generation();
    assert!(after_flags > after_open, "a flag change must advance the generation");

    // A forked child inherits the parent's current generation.
    vfs_fork_clone(parent, child).expect("fork clone should succeed");
    assert_eq!(
        registry_generation(child),
        Some(after_flags),
        "the child must inherit the parent's generation"
    );

    // Closing a descriptor advances the generation. Closing through the child (the parent still
    // holds the shared open file description) exercises the bump without last-reference
    // teardown.
    set_current_process(child);
    vfs_close(fd).expect("close should succeed");
    assert!(vfs_current_generation() > after_flags, "close must advance the generation");

    forget_processes(&[parent, child]);
}

/// Tests that `fork()` gives the child a copy of the parent's open descriptors.
#[test]
fn fork_inherits_open_descriptors() {
    let _guard = FORK_TEST_GUARD.lock();
    let (parent, child): (ProcessIdentifier, ProcessIdentifier) =
        (ProcessIdentifier::from(0x7001), ProcessIdentifier::from(0x7002));

    // Parent opens a host-backed descriptor.
    set_current_process(parent);
    let fd: c_int = vfs_alloc_hostfs(42, false, None, file_access_mode::O_RDONLY)
        .expect("alloc should succeed");
    assert_eq!(vfs_hostfs_remote_fd(fd), Some(42), "parent should see the remote fd");

    // Fork: the child inherits a copy of the descriptor table.
    vfs_fork_clone(parent, child).expect("fork clone should succeed");

    // The child observes the same descriptor referring to the same remote fd.
    set_current_process(child);
    assert_eq!(vfs_hostfs_remote_fd(fd), Some(42), "child should inherit the parent's descriptor");

    forget_processes(&[parent, child]);
}

/// Tests that a forked parent and child share the same open file description (and offset).
#[test]
fn fork_shares_open_file_description() {
    let _guard = FORK_TEST_GUARD.lock();
    let (parent, child): (ProcessIdentifier, ProcessIdentifier) =
        (ProcessIdentifier::from(0x7011), ProcessIdentifier::from(0x7012));

    // Parent opens a descriptor; it is the sole reference.
    set_current_process(parent);
    let fd: c_int = vfs_alloc_hostfs(43, false, None, file_access_mode::O_RDONLY)
        .expect("alloc should succeed");
    assert!(vfs_hostfs_is_last_ref(fd), "the only descriptor should be the last reference");

    // Fork: parent and child now share the open file description.
    vfs_fork_clone(parent, child).expect("fork clone should succeed");
    set_current_process(parent);
    assert!(!vfs_hostfs_is_last_ref(fd), "parent must not be the last reference after fork");
    set_current_process(child);
    assert!(!vfs_hostfs_is_last_ref(fd), "child must not be the last reference after fork");

    // A position advanced through the parent's descriptor is visible through the child's,
    // because both refer to the same open file description (POSIX offset sharing).
    set_fd_virtual_pos(parent, fd, 128);
    assert_eq!(
        fd_virtual_pos(child, fd),
        Some(128),
        "child should observe the parent's file offset"
    );

    forget_processes(&[parent, child]);
}

/// Tests that closing a descriptor in the child leaves the parent's descriptor intact, and that
/// the parent then becomes the last reference (so a host close would be forwarded).
#[test]
fn fork_descriptor_close_is_isolated() {
    let _guard = FORK_TEST_GUARD.lock();
    let (parent, child): (ProcessIdentifier, ProcessIdentifier) =
        (ProcessIdentifier::from(0x7021), ProcessIdentifier::from(0x7022));

    set_current_process(parent);
    let fd: c_int = vfs_alloc_hostfs(44, false, None, file_access_mode::O_RDONLY)
        .expect("alloc should succeed");
    vfs_fork_clone(parent, child).expect("fork clone should succeed");

    // The child closes its descriptor.
    set_current_process(child);
    vfs_close(fd).expect("child close should succeed");
    assert_eq!(vfs_hostfs_remote_fd(fd), None, "child's descriptor should be gone");

    // The parent's descriptor is untouched and is now the sole reference.
    set_current_process(parent);
    assert_eq!(vfs_hostfs_remote_fd(fd), Some(44), "parent's descriptor should remain open");
    assert!(
        vfs_hostfs_is_last_ref(fd),
        "parent should be the last reference once the child has closed"
    );

    forget_processes(&[parent, child]);
}

/// Tests that `fork()` deep-copies the parent's working directory into the child.
#[test]
fn fork_clones_working_directory() {
    let _guard = FORK_TEST_GUARD.lock();
    let (parent, child): (ProcessIdentifier, ProcessIdentifier) =
        (ProcessIdentifier::from(0x7031), ProcessIdentifier::from(0x7032));

    // Parent sets a working directory, then forks.
    set_current_process(parent);
    set_current_cwd(String::from("/data"));
    vfs_fork_clone(parent, child).expect("fork clone should succeed");

    // The child inherits a copy of the parent's working directory.
    assert_eq!(registry_cwd(child), Some(String::from("/data")), "child should inherit cwd");

    // The copy is independent: changing the child's cwd does not affect the parent.
    set_current_process(child);
    set_current_cwd(String::from("/other"));
    assert_eq!(registry_cwd(parent), Some(String::from("/data")), "parent cwd must be unchanged");
    assert_eq!(registry_cwd(child), Some(String::from("/other")), "child cwd should be updated");

    forget_processes(&[parent, child]);
}

/// Tests that forking from a parent with no recorded state is rejected. `procd` registers every
/// process before it can fork, so an unregistered parent is a contract violation.
#[test]
fn fork_without_parent_state_is_rejected() {
    let _guard = FORK_TEST_GUARD.lock();
    let (parent, child): (ProcessIdentifier, ProcessIdentifier) =
        (ProcessIdentifier::from(0x7041), ProcessIdentifier::from(0x7042));

    // The parent has never been seen by the VFS.
    assert!(registry_cwd(parent).is_none(), "parent should have no state");

    let err: Fat32Error =
        vfs_fork_clone(parent, child).expect_err("fork from unregistered parent should fail");
    assert_eq!(err, Fat32Error::NotFound, "missing parent state must be rejected");

    // The child must not have been registered as a side effect of the failed fork.
    assert!(registry_cwd(child).is_none(), "child must not be registered on failure");
    assert_eq!(registry_open_fd_count(child), 0, "child should have no open descriptors");

    forget_processes(&[parent, child]);
}

/// Tests that forking into a child that already has recorded state is rejected, so its open
/// descriptors are never silently dropped.
#[test]
fn fork_into_existing_child_is_rejected() {
    let _guard = FORK_TEST_GUARD.lock();
    let (parent, child): (ProcessIdentifier, ProcessIdentifier) =
        (ProcessIdentifier::from(0x7051), ProcessIdentifier::from(0x7052));

    // The child already holds an open descriptor (e.g., PID reuse or a logic bug).
    set_current_process(child);
    let fd: c_int = vfs_alloc_hostfs(45, false, None, file_access_mode::O_RDONLY)
        .expect("alloc should succeed");

    // Forking onto it must fail rather than clobber the existing state.
    let err: Fat32Error =
        vfs_fork_clone(parent, child).expect_err("fork into existing child should fail");
    assert_eq!(err, Fat32Error::AlreadyExists, "existing child state must be rejected");

    // The child's descriptor is left intact.
    set_current_process(child);
    assert_eq!(vfs_hostfs_remote_fd(fd), Some(45), "child's existing descriptor must be preserved");

    forget_processes(&[parent, child]);
}

/// Tests that forking onto a child whose only state is the empty placeholder inserted by
/// [`set_current_process`] succeeds. The child's first request can race ahead of procd's
/// fork-clone notification and lazily create that placeholder; because it holds no descriptors,
/// the clone must overwrite it rather than fail, otherwise the child never inherits the
/// parent's descriptors.
#[test]
fn fork_overwrites_empty_placeholder_child() {
    let _guard = FORK_TEST_GUARD.lock();
    let (parent, child): (ProcessIdentifier, ProcessIdentifier) =
        (ProcessIdentifier::from(0x7061), ProcessIdentifier::from(0x7062));

    // Parent opens a host-backed descriptor.
    set_current_process(parent);
    let fd: c_int = vfs_alloc_hostfs(46, false, None, file_access_mode::O_RDONLY)
        .expect("alloc should succeed");

    // The child's first request reaches the VFS before the fork-clone notification, lazily
    // inserting an empty placeholder state for it.
    set_current_process(child);
    assert_eq!(registry_open_fd_count(child), 0, "placeholder must hold no descriptors");

    // Fork-clone must overwrite the empty placeholder and install the inherited descriptors.
    vfs_fork_clone(parent, child).expect("fork clone over empty placeholder should succeed");

    set_current_process(child);
    assert_eq!(
        vfs_hostfs_remote_fd(fd),
        Some(46),
        "child should inherit the parent's descriptor after the placeholder is overwritten"
    );

    forget_processes(&[parent, child]);
}

/// Tests that forking onto an empty placeholder preserves a working directory the child set
/// before the fork-clone notification arrived. The child's first request can race ahead of
/// procd's notification and `chdir` within the lazily created placeholder; that explicit update
/// must survive the clone rather than reverting to the parent's directory.
#[test]
fn fork_preserves_placeholder_cwd() {
    let _guard = FORK_TEST_GUARD.lock();
    let (parent, child): (ProcessIdentifier, ProcessIdentifier) =
        (ProcessIdentifier::from(0x7071), ProcessIdentifier::from(0x7072));

    // Parent establishes its own working directory.
    set_current_process(parent);
    set_current_cwd(String::from("/parent"));

    // The child's first request races ahead of the fork-clone notification, lazily creating a
    // placeholder, then the child changes its working directory before the notification lands.
    set_current_process(child);
    set_current_cwd(String::from("/child"));
    assert_eq!(registry_open_fd_count(child), 0, "placeholder must hold no descriptors");

    // Fork-clone overwrites the placeholder but must keep the child's own working directory.
    vfs_fork_clone(parent, child).expect("fork clone over empty placeholder should succeed");
    assert_eq!(
        registry_cwd(child),
        Some(String::from("/child")),
        "child's pre-existing working directory must be preserved"
    );

    forget_processes(&[parent, child]);
}

/// Tests that forking onto a pristine placeholder — one the child created but never `chdir`ed —
/// lets the child inherit the parent's working directory. Only a directory the child actually
/// changed is preserved; an untouched placeholder must not pin the child to the default root.
#[test]
fn fork_pristine_placeholder_inherits_parent_cwd() {
    let _guard = FORK_TEST_GUARD.lock();
    let (parent, child): (ProcessIdentifier, ProcessIdentifier) =
        (ProcessIdentifier::from(0x7081), ProcessIdentifier::from(0x7082));

    // Parent establishes a non-default working directory.
    set_current_process(parent);
    set_current_cwd(String::from("/parent"));

    // The child's first request creates a placeholder but never changes its directory, leaving
    // it at the default root.
    set_current_process(child);
    assert_eq!(registry_cwd(child), Some(String::from("/")), "placeholder defaults to root");

    // Fork-clone must give the child a copy of the parent's directory, not the default root.
    vfs_fork_clone(parent, child).expect("fork clone over empty placeholder should succeed");
    assert_eq!(
        registry_cwd(child),
        Some(String::from("/parent")),
        "pristine placeholder must inherit the parent's working directory"
    );

    forget_processes(&[parent, child]);
}

// -- pipe descriptor tests ---------------------------------------------------

/// Tests that `vfs_pipe` allocates two descriptors with correct directions and shared identity.
#[test]
fn pipe_allocates_read_and_write_ends() {
    let _guard = FORK_TEST_GUARD.lock();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7101);
    set_current_process(pid);

    let (read_fd, write_fd): (c_int, c_int) = vfs_pipe().expect("pipe creation should succeed");
    let (rid, r_is_write): (u64, bool) = vfs_pipe_id(read_fd).expect("read fd should be a pipe");
    let (wid, w_is_write): (u64, bool) = vfs_pipe_id(write_fd).expect("write fd should be a pipe");
    assert_eq!(rid, wid, "both ends share one pipe identity");
    assert!(!r_is_write, "read_fd must be the read end");
    assert!(w_is_write, "write_fd must be the write end");

    forget_processes(&[pid]);
}

/// Tests the non-blocking read/write outcome matrix and direction enforcement on a pipe.
#[test]
fn pipe_read_write_outcomes() {
    let _guard = FORK_TEST_GUARD.lock();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7111);
    set_current_process(pid);

    let (read_fd, write_fd): (c_int, c_int) = vfs_pipe().expect("pipe creation should succeed");

    // Empty pipe with an open writer: a read would block.
    let mut buf: [u8; 8] = [0u8; 8];
    assert!(
        matches!(vfs_pipe_read(read_fd, &mut buf), Ok(PipeReadOutcome::WouldBlock)),
        "an empty pipe with a writer should block reads"
    );

    // Write then read back.
    assert!(
        matches!(vfs_pipe_write(write_fd, &[1, 2, 3]), Ok(PipeWriteOutcome::Wrote(3))),
        "a write into a pipe with space should succeed"
    );
    match vfs_pipe_read(read_fd, &mut buf) {
        Ok(PipeReadOutcome::Read(n)) => {
            assert_eq!(n, 3, "should read the 3 written bytes");
            assert_eq!(&buf[..3], &[1, 2, 3], "read bytes should match");
        },
        _ => panic!("expected a successful read"),
    }

    // Direction enforcement.
    assert!(vfs_pipe_read(write_fd, &mut buf).is_err(), "reading the write end is rejected");
    assert!(vfs_pipe_write(read_fd, &[0]).is_err(), "writing the read end is rejected");

    forget_processes(&[pid]);
}

/// Tests EOF after the write end closes and a broken pipe after the read end closes.
#[test]
fn pipe_eof_and_broken_pipe() {
    let _guard = FORK_TEST_GUARD.lock();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7121);
    set_current_process(pid);

    // EOF: close the write end, the read end then reports EOF.
    let (read_fd, write_fd): (c_int, c_int) = vfs_pipe().expect("pipe creation should succeed");
    assert!(vfs_pipe_is_last_ref(write_fd), "the sole write descriptor is the last reference");
    vfs_close(write_fd).expect("closing the write end should succeed");
    let mut buf: [u8; 4] = [0u8; 4];
    assert!(
        matches!(vfs_pipe_read(read_fd, &mut buf), Ok(PipeReadOutcome::Eof)),
        "after the writer closes, the empty pipe reports EOF"
    );
    vfs_close(read_fd).expect("closing the read end should succeed");

    // Broken pipe: close the read end, a write then reports a broken pipe.
    let (read_fd2, write_fd2): (c_int, c_int) = vfs_pipe().expect("pipe creation should succeed");
    vfs_close(read_fd2).expect("closing the read end should succeed");
    assert!(
        matches!(vfs_pipe_write(write_fd2, &[9]), Ok(PipeWriteOutcome::BrokenPipe)),
        "writing with no readers reports a broken pipe"
    );
    vfs_close(write_fd2).expect("closing the write end should succeed");

    forget_processes(&[pid]);
}

/// Tests that `F_SETFL` stores `O_NONBLOCK` and `F_GETFL`/`vfs_get_status_flags` read it back.
#[test]
fn pipe_nonblock_status_flags_round_trip() {
    use ::sysapi::fcntl::{
        file_control_request,
        file_status_flags,
    };
    let _guard = FORK_TEST_GUARD.lock();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7131);
    set_current_process(pid);

    let (read_fd, write_fd): (c_int, c_int) = vfs_pipe().expect("pipe creation should succeed");
    assert_eq!(vfs_get_status_flags(read_fd), 0, "flags default to zero");

    vfs_fcntl(read_fd, file_control_request::F_SETFL, file_status_flags::O_NONBLOCK)
        .expect("F_SETFL should succeed");
    assert_eq!(
        vfs_get_status_flags(read_fd),
        file_status_flags::O_NONBLOCK,
        "O_NONBLOCK should be stored"
    );
    assert_eq!(
        vfs_fcntl(read_fd, file_control_request::F_GETFL, 0).expect("F_GETFL should succeed"),
        file_status_flags::O_NONBLOCK,
        "F_GETFL returns the stored flags"
    );
    // Status flags are per open file description: the write end is unaffected.
    assert_eq!(vfs_get_status_flags(write_fd), 0, "the write end is unaffected");

    forget_processes(&[pid]);
}

/// Tests that `vfs_pipe_with_flags` creates both ends with the requested descriptor and status
/// flags, and that it rejects status flags other than `O_NONBLOCK` without allocating anything.
#[test]
fn pipe_with_flags_sets_descriptor_and_status_flags() {
    use ::sysapi::fcntl::file_status_flags::{
        O_APPEND,
        O_NONBLOCK,
    };
    let _guard = FORK_TEST_GUARD.lock();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7151);
    set_current_process(pid);

    for (fd_flags, status_flags) in [
        (0, 0),
        (FD_CLOEXEC, 0),
        (FD_CLOFORK, O_NONBLOCK),
        (FD_CLOEXEC | FD_CLOFORK, O_NONBLOCK),
    ] {
        let flags: FdFlags = FdFlags::try_from_bits(fd_flags).expect("valid descriptor flags");
        let (read_fd, write_fd): (c_int, c_int) =
            vfs_pipe_with_flags(flags, status_flags).expect("pipe creation should succeed");
        for fd in [read_fd, write_fd] {
            assert_eq!(vfs_get_fd_flags(fd), Some(flags), "descriptor flags of pipe end {fd}");
            assert_eq!(vfs_get_status_flags(fd), status_flags, "status flags of pipe end {fd}");
        }
        vfs_close(read_fd).expect("closing the read end should succeed");
        vfs_close(write_fd).expect("closing the write end should succeed");
    }

    let generation: u64 = vfs_current_generation();
    assert_eq!(
        vfs_pipe_with_flags(FdFlags::default(), O_APPEND),
        Err(Fat32Error::InvalidArgument),
        "status flags other than O_NONBLOCK are rejected"
    );
    assert_eq!(vfs_current_generation(), generation, "a rejected pipe allocates no descriptor");

    forget_processes(&[pid]);
}

/// Tests that process exit surfaces pipe count-to-zero transitions for the process's own ends.
#[test]
fn pipe_process_exit_reports_closures() {
    let _guard = FORK_TEST_GUARD.lock();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7141);
    set_current_process(pid);

    let (read_fd, write_fd): (c_int, c_int) = vfs_pipe().expect("pipe creation should succeed");
    let (pipe_id, _): (u64, bool) = vfs_pipe_id(read_fd).expect("read fd should be a pipe");
    // Both ends stay open in this single process, so it holds the only reference to each.
    let _ = write_fd;

    let reclaim: ProcessExitReclaim = vfs_process_exit(pid);
    assert!(reclaim.orphaned_hostfs_fds.is_empty(), "no hostfs fds were opened");
    assert_eq!(reclaim.pipe_closures.len(), 2, "both ends are last references at exit");
    assert!(
        reclaim.pipe_closures.iter().all(|c| c.pipe_id == pipe_id),
        "closures must target our pipe"
    );
    assert!(reclaim.pipe_closures.iter().any(|c| c.was_write), "the write end closure is reported");
    assert!(reclaim.pipe_closures.iter().any(|c| !c.was_write), "the read end closure is reported");

    forget_processes(&[pid]);
}

// -- console/socket token and per-descriptor flag tests ----------------------

/// Tests that [`FdFlags`] defaults to empty and that each flag can be set and cleared
/// independently of the other.
#[test]
fn fd_flags_set_and_clear() {
    // A default descriptor carries no flags.
    let mut flags: FdFlags = FdFlags::default();
    assert!(!flags.close_on_exec(), "close-on-exec defaults to off");
    assert!(!flags.close_on_fork(), "close-on-fork defaults to off");

    // Setting one flag must not disturb the other.
    flags.set_close_on_exec(true);
    assert!(flags.close_on_exec(), "close-on-exec should be set");
    assert!(!flags.close_on_fork(), "close-on-fork must remain off");

    flags.set_close_on_fork(true);
    assert!(flags.close_on_exec(), "close-on-exec must remain set");
    assert!(flags.close_on_fork(), "close-on-fork should be set");

    // Clearing one flag must not disturb the other.
    flags.set_close_on_exec(false);
    assert!(!flags.close_on_exec(), "close-on-exec should be cleared");
    assert!(flags.close_on_fork(), "close-on-fork must remain set");
}

/// Tests that [`FdFlags::try_from_bits`] accepts the recognized descriptor-flag bits and rejects
/// any bit outside `FD_CLOEXEC`/`FD_CLOFORK` with [`Fat32Error::InvalidArgument`], matching POSIX
/// `fcntl(F_SETFD)` `EINVAL` semantics rather than silently masking unknown bits.
#[test]
fn fd_flags_try_from_bits_validates() {
    use ::sysapi::fcntl::file_descriptor_flags::{
        FD_CLOEXEC,
        FD_CLOFORK,
    };

    // Recognized bits — alone and combined — are accepted and round-trip exactly.
    assert_eq!(FdFlags::try_from_bits(0).map(FdFlags::bits), Ok(0));
    assert_eq!(FdFlags::try_from_bits(FD_CLOEXEC).map(FdFlags::bits), Ok(FD_CLOEXEC));
    assert_eq!(FdFlags::try_from_bits(FD_CLOFORK).map(FdFlags::bits), Ok(FD_CLOFORK));
    assert_eq!(
        FdFlags::try_from_bits(FD_CLOEXEC | FD_CLOFORK).map(FdFlags::bits),
        Ok(FD_CLOEXEC | FD_CLOFORK),
    );

    // Any bit outside the recognized set is rejected, even alongside a recognized bit.
    assert_eq!(FdFlags::try_from_bits(0x4), Err(Fat32Error::InvalidArgument));
    assert_eq!(FdFlags::try_from_bits(FD_CLOEXEC | 0x4), Err(Fat32Error::InvalidArgument));
}

/// Tests that a [`ConsoleHandle`] reports the standard stream it was created for.
#[test]
fn console_handle_tracks_stream() {
    for stream in [
        ConsoleStream::Stdin,
        ConsoleStream::Stdout,
        ConsoleStream::Stderr,
    ] {
        let handle: ConsoleHandle = ConsoleHandle::new(stream);
        assert_eq!(handle.stream(), stream, "console handle should report its stream");
    }
}

/// Tests that a console descriptor serves the default terminal attributes (canonical mode with
/// echo) and that a `tcsetattr`-style update round-trips through a subsequent `tcgetattr`.
#[test]
fn tty_termios_round_trips_via_console_descriptor() {
    let _guard = FORK_TEST_GUARD.lock();
    let root: ProcessIdentifier = root_process_identifier();
    vfs_seed_root_console(root);
    set_current_process(root);

    // The default attributes enable canonical line editing with echo.
    let default: Termios = vfs_tty_get_termios(STDIN_FILENO).expect("console get termios");
    assert_ne!(
        default.c_lflag & ::sysapi::termios::ICANON,
        0,
        "the default attributes enable canonical mode"
    );
    assert_ne!(default.c_lflag & ::sysapi::termios::ECHO, 0, "the default attributes enable echo");

    // A modified copy is stored and read back unchanged.
    let mut modified: Termios = default;
    modified.c_lflag &= !(::sysapi::termios::ICANON | ::sysapi::termios::ECHO);
    modified.c_cc[::sysapi::termios::VMIN] = 4;
    vfs_tty_set_termios(STDIN_FILENO, modified).expect("console set termios");
    assert_eq!(
        vfs_tty_get_termios(STDIN_FILENO),
        Ok(modified),
        "the modified attributes must round-trip"
    );

    forget_processes(&[root]);
}

/// Tests that the console stays a terminal in pipe mode: a console descriptor serves the attributes
/// of pipe mode, and a `tcsetattr`-style update through it round-trips through `tcgetattr`.
#[test]
fn tty_termios_round_trips_in_pipe_mode() {
    let _guard = FORK_TEST_GUARD.lock();
    let root: ProcessIdentifier = root_process_identifier();
    vfs_seed_root_console(root);
    set_current_process(root);

    vfs_console_device_set_pipe_mode();
    let piped: Termios = vfs_tty_get_termios(STDIN_FILENO).expect("console get termios");
    let local: u32 = ::sysapi::termios::ICANON | ::sysapi::termios::ECHO | ::sysapi::termios::ISIG;
    assert_eq!(piped.c_lflag & local, 0, "pipe mode clears ICANON, ECHO, and ISIG");
    assert_eq!(piped.c_cc[::sysapi::termios::VMIN], 1, "a read in pipe mode waits for a byte");

    // The application may still change the attributes, as on any terminal.
    let mut modified: Termios = piped;
    modified.c_lflag |= ::sysapi::termios::ECHO;
    modified.c_cc[::sysapi::termios::VMIN] = 4;
    vfs_tty_set_termios(STDIN_FILENO, modified).expect("console set termios");
    assert_eq!(
        vfs_tty_get_termios(STDIN_FILENO),
        Ok(modified),
        "the modified attributes must round-trip"
    );

    forget_processes(&[root]);
}

/// Tests that the terminal attributes are shared across the standard streams: a change made
/// through one console descriptor is visible through the others, because they reference one
/// shared terminal object.
#[test]
fn tty_attributes_shared_across_standard_streams() {
    let _guard = FORK_TEST_GUARD.lock();
    let root: ProcessIdentifier = root_process_identifier();
    vfs_seed_root_console(root);
    set_current_process(root);

    let mut attrs: Termios = vfs_tty_get_termios(STDOUT_FILENO).expect("get via stdout");
    attrs.c_lflag &= !::sysapi::termios::ECHO;
    vfs_tty_set_termios(STDOUT_FILENO, attrs).expect("set via stdout");

    // `tcsetattr(1, ...)` is observable via `tcgetattr(0, ...)` and `tcgetattr(2, ...)`.
    assert_eq!(
        vfs_tty_get_termios(STDIN_FILENO),
        Ok(attrs),
        "stdin observes a change made through stdout"
    );
    assert_eq!(
        vfs_tty_get_termios(STDERR_FILENO),
        Ok(attrs),
        "stderr observes a change made through stdout"
    );

    forget_processes(&[root]);
}

/// Tests that the shared console line discipline is reachable through console descriptors.
#[test]
fn console_line_discipline_is_shared_across_standard_streams() {
    let _guard = FORK_TEST_GUARD.lock();
    let root: ProcessIdentifier = root_process_identifier();
    vfs_seed_root_console(root);
    set_current_process(root);

    let echo: Vec<u8> = vfs_console_push_input(STDIN_FILENO, b"ab\n").expect("push console input");
    assert_eq!(echo, b"ab\r\n", "canonical input is echoed through the discipline");

    let mut buf: [u8; 8] = [0u8; 8];
    assert_eq!(
        vfs_console_read(STDERR_FILENO, &mut buf),
        Ok(ConsoleReadOutcome::Read(3)),
        "all standard streams share one console input queue"
    );
    assert_eq!(&buf[..3], b"ab\n");

    forget_processes(&[root]);
}

/// Tests that the console device remains usable after init closes its stdin descriptor.
#[test]
fn console_device_outlives_init_stdin() {
    let _guard = FORK_TEST_GUARD.lock();
    let root: ProcessIdentifier = root_process_identifier();
    let child: ProcessIdentifier = ProcessIdentifier::from(ProcessIdentifier::VFSD_RAW + 2);
    vfs_seed_root_console(root);
    vfs_fork_clone(root, child).expect("fork clone should succeed");

    set_current_process(root);
    vfs_close(STDIN_FILENO).expect("init stdin close should succeed");
    assert_eq!(vfs_console_device_push_input(b"child\n"), b"child\r\n");

    set_current_process(child);
    let mut buf: [u8; 8] = [0; 8];
    assert_eq!(vfs_console_read(STDIN_FILENO, &mut buf), Ok(ConsoleReadOutcome::Read(6)));
    assert_eq!(&buf[..6], b"child\n");

    forget_processes(&[root, child]);
}

/// Tests that a forked child observes the parent's terminal attributes, because the shared
/// terminal object flows down the fork with the console descriptor slots.
#[test]
fn tty_attributes_inherited_across_fork() {
    let _guard = FORK_TEST_GUARD.lock();
    let root: ProcessIdentifier = root_process_identifier();
    let child: ProcessIdentifier = ProcessIdentifier::from(0x7444);
    vfs_seed_root_console(root);
    set_current_process(root);
    vfs_fork_clone(root, child).expect("fork clone should succeed");

    // The parent changes the terminal attributes after the fork.
    let mut attrs: Termios = vfs_tty_get_termios(STDOUT_FILENO).expect("parent get");
    attrs.c_cc[::sysapi::termios::VMIN] = 7;
    vfs_tty_set_termios(STDOUT_FILENO, attrs).expect("parent set");

    // The child observes the parent's change through its inherited console descriptors.
    set_current_process(child);
    assert_eq!(
        vfs_tty_get_termios(STDIN_FILENO),
        Ok(attrs),
        "the child inherits the parent's shared terminal"
    );

    forget_processes(&[root, child]);
}

/// Tests that the window size round-trips and is shared across console descriptors, starting
/// from the console default.
#[test]
fn tty_winsize_round_trips_and_is_shared() {
    let _guard = FORK_TEST_GUARD.lock();
    let root: ProcessIdentifier = root_process_identifier();
    vfs_seed_root_console(root);
    set_current_process(root);

    assert_eq!(
        vfs_tty_get_winsize(STDIN_FILENO),
        Ok(Winsize::console_default()),
        "a console reports the default window size"
    );

    let resized: Winsize = Winsize {
        ws_row: 40,
        ws_col: 100,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    vfs_tty_set_winsize(STDOUT_FILENO, resized).expect("set winsize via stdout");
    assert_eq!(
        vfs_tty_get_winsize(STDIN_FILENO),
        Ok(resized),
        "the window size is shared across the standard streams"
    );

    forget_processes(&[root]);
}

/// Tests that the route classification `isatty` answers from and the terminal-control queries
/// are authoritative against the slot table: a console descriptor (and a duplicate of one)
/// routes to the console, while a regular file and a socket route to their own backends and an
/// absent descriptor has no route, and the queries map a non-terminal to `ENOTTY` and an absent
/// descriptor to `EBADF`.
#[test]
fn isatty_and_tty_control_are_authoritative() {
    let _guard = FORK_TEST_GUARD.lock();
    let root: ProcessIdentifier = root_process_identifier();
    vfs_seed_root_console(root);
    set_current_process(root);

    let file_fd: c_int =
        vfs_alloc_hostfs(50, false, None, file_access_mode::O_RDONLY).expect("hostfs alloc");
    let socket_fd: c_int = vfs_register_socket(2060).expect("socket register");

    assert_eq!(
        vfs_resolve(STDIN_FILENO),
        Some((VfsRoute::Console, STDIN_FILENO)),
        "a console descriptor is a terminal"
    );
    assert_eq!(
        vfs_resolve(file_fd),
        Some((VfsRoute::Vfs, file_fd)),
        "a regular file is not a terminal"
    );
    assert_eq!(
        vfs_resolve(socket_fd),
        Some((VfsRoute::Socket, 2060)),
        "a socket is not a terminal"
    );
    assert_eq!(vfs_resolve(4096), None, "an absent descriptor has no route");

    // A duplicate of a console descriptor remains a terminal.
    let dup_fd: c_int = vfs_dup(STDOUT_FILENO).expect("dup console");
    assert_eq!(
        vfs_resolve(dup_fd),
        Some((VfsRoute::Console, STDOUT_FILENO)),
        "a duplicate of a console descriptor is a terminal"
    );

    // Terminal-control queries distinguish a valid non-terminal from an absent descriptor.
    assert_eq!(
        vfs_tty_get_termios(file_fd),
        Err(TtyError::NotTty),
        "a terminal query on a regular file is ENOTTY"
    );
    assert_eq!(
        vfs_tty_get_termios(socket_fd),
        Err(TtyError::NotTty),
        "a terminal query on a socket is ENOTTY"
    );
    assert_eq!(
        vfs_tty_get_termios(4096),
        Err(TtyError::BadFd),
        "a terminal query on an absent descriptor is EBADF"
    );

    forget_processes(&[root]);
}

/// Tests that a [`SocketHandle`] reports the `networkd` descriptor it was created for.
#[test]
fn socket_handle_tracks_remote_fd() {
    let handle: SocketHandle = SocketHandle::new(7);
    assert_eq!(handle.remote_fd(), 7, "socket handle should report its networkd descriptor");
}

/// Tests that every [`SocketHandle`] receives a nonzero identity of its own, even when `networkd`
/// assigns a later socket the descriptor of an earlier one.
#[test]
fn socket_handle_identity_is_unique() {
    let first: SocketHandle = SocketHandle::new(7);
    let reused: SocketHandle = SocketHandle::new(7);
    assert_ne!(first.socket_id(), 0, "a socket identity is never zero");
    assert_ne!(reused.socket_id(), 0, "a socket identity is never zero");
    assert_ne!(
        first.socket_id(),
        reused.socket_id(),
        "sockets backed by the same networkd descriptor must have distinct identities"
    );
}

/// Tests that [`vfs_register_socket`] allocates a flat slot bound to a socket token, so the
/// descriptor resolves to the `networkd` descriptor it routes to, is reported as a socket, and
/// is the last reference when held alone.
#[test]
fn register_socket_allocates_flat_slot() {
    let _guard = FORK_TEST_GUARD.lock();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7220);
    set_current_process(pid);

    let fd: c_int = vfs_register_socket(2050).expect("register socket should succeed");
    // The first allocation in a fresh process is the lowest free flat number.
    assert_eq!(fd, 0, "a socket is allocated the lowest free flat descriptor");
    assert_eq!(
        vfs_resolve(fd),
        Some((VfsRoute::Socket, 2050)),
        "a socket slot resolves to its networkd descriptor"
    );
    assert_eq!(vfs_socket_remote_fd(fd), Some(2050), "the socket reports its remote fd");
    assert!(vfs_socket_is_last_ref(fd), "the sole reference is the last reference");
    // A non-socket descriptor is not reported as a socket.
    let file_fd: c_int =
        vfs_alloc_hostfs(70, false, None, file_access_mode::O_RDONLY).expect("alloc file");
    assert_eq!(vfs_socket_remote_fd(file_fd), None, "a hostfs descriptor is not a socket");
    assert!(!vfs_socket_is_last_ref(file_fd), "a non-socket is never a socket last reference");

    forget_processes(&[pid]);
}

/// Tests that [`vfs_register_socket_with_flags`] creates the socket slot with the requested
/// per-descriptor flags and open-file status flags, while [`vfs_register_socket`] leaves both
/// cleared.
#[test]
fn register_socket_with_flags_sets_initial_flags() {
    use ::sysapi::fcntl::{
        file_control_request::{
            F_GETFD,
            F_GETFL,
        },
        file_status_flags::O_NONBLOCK,
    };
    let _guard = FORK_TEST_GUARD.lock();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7223);
    set_current_process(pid);

    let mut fd_flags: FdFlags = FdFlags::default();
    fd_flags.set_close_on_exec(true);
    fd_flags.set_close_on_fork(true);
    let fd: c_int = vfs_register_socket_with_flags(2090, fd_flags, O_NONBLOCK)
        .expect("register socket with flags should succeed");
    assert_eq!(
        vfs_resolve(fd),
        Some((VfsRoute::Socket, 2090)),
        "a socket slot created with flags resolves to its networkd descriptor"
    );
    assert_eq!(
        vfs_fcntl(fd, F_GETFD, 0),
        Ok(FD_CLOEXEC | FD_CLOFORK),
        "the socket descriptor must be created with the requested descriptor flags"
    );
    assert_eq!(
        vfs_fcntl(fd, F_GETFL, 0),
        Ok(O_NONBLOCK),
        "the socket description must be created with the requested status flags"
    );

    let plain_fd: c_int = vfs_register_socket(2091).expect("register socket should succeed");
    assert_eq!(vfs_fcntl(plain_fd, F_GETFD, 0), Ok(0), "descriptor flags default to clear");
    assert_eq!(vfs_fcntl(plain_fd, F_GETFL, 0), Ok(0), "status flags default to clear");

    forget_processes(&[pid]);
}

/// Tests that [`vfs_register_socket_with_flags`] rejects a status flag other than `O_NONBLOCK`
/// without allocating a descriptor.
#[test]
fn register_socket_with_flags_rejects_unsupported_status_flags() {
    use ::sysapi::fcntl::file_status_flags::{
        O_APPEND,
        O_NONBLOCK,
    };
    let _guard = FORK_TEST_GUARD.lock();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7224);
    set_current_process(pid);

    assert_eq!(
        vfs_register_socket_with_flags(2092, FdFlags::default(), O_NONBLOCK | O_APPEND),
        Err(Fat32Error::InvalidArgument),
        "a status flag other than O_NONBLOCK must be rejected"
    );
    assert_eq!(registry_open_fd_count(pid), 0, "a rejected registration must not allocate a slot");

    forget_processes(&[pid]);
}

/// Tests that a close-on-exec socket is released at exec: its `networkd` descriptor is surfaced
/// in [`ProcessExitReclaim::orphaned_socket_fds`] so the daemon closes the endpoint, while a
/// non-close-on-exec socket survives at its original number.
#[test]
fn exec_cloexec_reclaims_socket() {
    let _guard = FORK_TEST_GUARD.lock();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7221);
    set_current_process(pid);

    // A close-on-exec socket and a surviving socket.
    let cloexec_fd: c_int = vfs_register_socket(2060).expect("register cloexec socket");
    let mut flags: FdFlags = FdFlags::default();
    flags.set_close_on_exec(true);
    vfs_set_fd_flags(cloexec_fd, flags).expect("set close-on-exec");
    let survivor_fd: c_int = vfs_register_socket(2061).expect("register surviving socket");

    let reclaim: ProcessExitReclaim = vfs_exec_cloexec(pid);
    assert_eq!(reclaim.orphaned_socket_fds.len(), 1, "only the cloexec socket is reclaimed");
    assert_eq!(
        reclaim.orphaned_socket_fds[0], 2060,
        "the cloexec socket's networkd descriptor is surfaced for closing"
    );
    // The surviving socket is still resolvable at its original number.
    assert_eq!(
        vfs_resolve(survivor_fd),
        Some((VfsRoute::Socket, 2061)),
        "a non-cloexec socket survives exec"
    );

    forget_processes(&[pid]);
}

/// Tests that close-on-exec reports a duplicated socket endpoint only once when every alias is
/// flagged close-on-exec. The daemon sends one close per reported `networkd` descriptor, so a
/// shared socket open-file description must not surface duplicate reclaim records.
#[test]
fn exec_cloexec_reclaims_duplicated_socket_once() {
    let _guard = FORK_TEST_GUARD.lock();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7222);
    set_current_process(pid);

    let fd: c_int = vfs_register_socket(2062).expect("register socket");
    let dup_fd: c_int = vfs_dup(fd).expect("dup socket");
    let mut cloexec: FdFlags = FdFlags::default();
    cloexec.set_close_on_exec(true);
    vfs_set_fd_flags(fd, cloexec).expect("set close-on-exec on original");
    vfs_set_fd_flags(dup_fd, cloexec).expect("set close-on-exec on duplicate");

    let reclaim: ProcessExitReclaim = vfs_exec_cloexec(pid);
    assert_eq!(
        reclaim.orphaned_socket_fds,
        [2062],
        "a duplicated socket endpoint must be reclaimed exactly once"
    );
    assert_eq!(vfs_get_fd_flags(fd), None, "the original alias is dropped");
    assert_eq!(vfs_get_fd_flags(dup_fd), None, "the duplicate alias is dropped");

    forget_processes(&[pid]);
}

/// Tests that `fork()` copies a slot's per-descriptor flags into the child and that the copies
/// are independent, so changing the child's flags does not affect the parent's. This is the
/// per-descriptor semantics the later close-on-exec/close-on-fork plans depend on.
///
/// Close-on-exec is used here rather than close-on-fork precisely because a close-on-fork slot
/// is now *dropped* by the clone (see [`fork_drops_close_on_fork_slots`]), so it would not
/// survive to have its flags inspected in the child.
#[test]
fn fork_copies_independent_descriptor_flags() {
    let _guard = FORK_TEST_GUARD.lock();
    let (parent, child): (ProcessIdentifier, ProcessIdentifier) =
        (ProcessIdentifier::from(0x7201), ProcessIdentifier::from(0x7202));

    // Parent allocates a console-backed descriptor and marks it close-on-exec.
    set_current_process(parent);
    let fd: c_int = alloc_fd(VfsFileHandle::Console(ConsoleHandle::new(ConsoleStream::Stdout)))
        .expect("console alloc should succeed");
    assert_eq!(vfs_get_fd_flags(fd), Some(FdFlags::default()), "flags default to empty");
    let mut flags: FdFlags = FdFlags::default();
    flags.set_close_on_exec(true);
    vfs_set_fd_flags(fd, flags).expect("setting flags should succeed");

    // Fork: the child inherits a copy of the descriptor's flags.
    vfs_fork_clone(parent, child).expect("fork clone should succeed");
    set_current_process(child);
    let child_flags: FdFlags = vfs_get_fd_flags(fd).expect("child should inherit the slot");
    assert!(child_flags.close_on_exec(), "child inherits close-on-exec");
    assert!(!child_flags.close_on_fork(), "child must not gain close-on-fork");

    // The flags are per descriptor: clearing the child's must leave the parent's untouched.
    vfs_set_fd_flags(fd, FdFlags::default()).expect("clearing child flags should succeed");
    assert_eq!(vfs_get_fd_flags(fd), Some(FdFlags::default()), "child flags should be cleared");
    set_current_process(parent);
    let parent_flags: FdFlags = vfs_get_fd_flags(fd).expect("parent slot should remain");
    assert!(parent_flags.close_on_exec(), "parent close-on-exec must be unchanged");

    forget_processes(&[parent, child]);
}

/// Tests that `fork()` drops descriptors flagged close-on-fork (`FD_CLOFORK`) from the child
/// while cloning every other slot. This is the close-on-fork semantics this plan wires in: a
/// flagged slot is not inherited, but an unflagged one — including the standard streams — is.
#[test]
fn fork_drops_close_on_fork_slots() {
    let _guard = FORK_TEST_GUARD.lock();
    let (parent, child): (ProcessIdentifier, ProcessIdentifier) =
        (ProcessIdentifier::from(0x7241), ProcessIdentifier::from(0x7242));

    set_current_process(parent);
    // One descriptor flagged close-on-fork, one left unflagged.
    let clofork_fd: c_int =
        alloc_fd(VfsFileHandle::Console(ConsoleHandle::new(ConsoleStream::Stdout)))
            .expect("console alloc should succeed");
    let kept_fd: c_int = vfs_alloc_hostfs(70, false, None, file_access_mode::O_RDONLY)
        .expect("hostfs alloc should succeed");
    let mut clofork: FdFlags = FdFlags::default();
    clofork.set_close_on_fork(true);
    vfs_set_fd_flags(clofork_fd, clofork).expect("setting close-on-fork should succeed");
    let parent_generation: u64 =
        registry_generation(parent).expect("parent generation should be recorded");

    // Fork: the flagged descriptor is dropped in the child; the unflagged one is inherited.
    vfs_fork_clone(parent, child).expect("fork clone should succeed");
    set_current_process(child);
    assert_eq!(vfs_get_fd_flags(clofork_fd), None, "close-on-fork descriptor must be dropped");
    assert!(
        registry_generation(child).expect("child generation should be recorded")
            > parent_generation,
        "dropping a close-on-fork descriptor must advance the child's generation"
    );
    assert_eq!(
        vfs_hostfs_remote_fd(kept_fd),
        Some(70),
        "an unflagged descriptor must still be inherited"
    );

    // The parent keeps both descriptors: close-on-fork affects only the child.
    set_current_process(parent);
    assert!(vfs_get_fd_flags(clofork_fd).is_some(), "parent retains its close-on-fork descriptor");

    forget_processes(&[parent, child]);
}

/// Tests that applying close-on-exec drops only the descriptors flagged `FD_CLOEXEC`, leaves
/// every other descriptor at its number, and advances the table generation so the new image's
/// cache is rebuilt against the post-close-on-exec table.
#[test]
fn exec_cloexec_drops_flagged_and_keeps_others() {
    let _guard = FORK_TEST_GUARD.lock();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7261);
    set_current_process(pid);

    // One descriptor flagged close-on-exec, one left unflagged.
    let cloexec_fd: c_int =
        alloc_fd(VfsFileHandle::Console(ConsoleHandle::new(ConsoleStream::Stdout)))
            .expect("console alloc should succeed");
    let kept_fd: c_int =
        alloc_fd(VfsFileHandle::Console(ConsoleHandle::new(ConsoleStream::Stderr)))
            .expect("console alloc should succeed");
    let mut cloexec: FdFlags = FdFlags::default();
    cloexec.set_close_on_exec(true);
    vfs_set_fd_flags(cloexec_fd, cloexec).expect("setting close-on-exec should succeed");
    let generation_before: u64 = registry_generation(pid).expect("generation should be recorded");

    // A console token holds no external resource, so nothing is reclaimed.
    let reclaim: ProcessExitReclaim = vfs_exec_cloexec(pid);
    assert!(reclaim.orphaned_hostfs_fds.is_empty(), "console drop orphans no hostfs fd");
    assert!(reclaim.pipe_closures.is_empty(), "console drop closes no pipe end");

    // The flagged descriptor is gone; the unflagged one survives at its number.
    assert_eq!(vfs_get_fd_flags(cloexec_fd), None, "close-on-exec descriptor must be dropped");
    assert!(vfs_resolve(cloexec_fd).is_none(), "the dropped descriptor must not resolve");
    assert!(vfs_get_fd_flags(kept_fd).is_some(), "an unflagged descriptor must survive");
    assert!(vfs_resolve(kept_fd).is_some(), "the surviving descriptor must still resolve");
    assert!(
        registry_generation(pid).expect("generation should be recorded") > generation_before,
        "dropping a close-on-exec descriptor must advance the generation"
    );

    forget_processes(&[pid]);
}

/// Tests that applying close-on-exec runs the same last-reference accounting as `close`: a
/// host-backed descriptor for which the process held the final reference is surfaced for
/// closing on hostfsd, and a pipe end whose count reaches zero is surfaced so the daemon can
/// wake its counterpart.
#[test]
fn exec_cloexec_reports_pipe_and_hostfs_reclaim() {
    let _guard = FORK_TEST_GUARD.lock();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7262);
    set_current_process(pid);

    // A pipe whose write end is flagged close-on-exec; the read end stays unflagged.
    let (read_fd, write_fd): (c_int, c_int) = vfs_pipe().expect("pipe creation should succeed");
    let (pipe_id, _): (u64, bool) = vfs_pipe_id(write_fd).expect("write fd should be a pipe");
    let mut cloexec: FdFlags = FdFlags::default();
    cloexec.set_close_on_exec(true);
    vfs_set_fd_flags(write_fd, cloexec).expect("setting close-on-exec should succeed");
    // A host-backed descriptor, also flagged close-on-exec, for which this process is the sole
    // reference.
    let hostfs_fd: c_int = vfs_alloc_hostfs(70, false, None, file_access_mode::O_RDONLY)
        .expect("hostfs alloc should succeed");
    vfs_set_fd_flags(hostfs_fd, cloexec).expect("setting close-on-exec should succeed");

    let reclaim: ProcessExitReclaim = vfs_exec_cloexec(pid);
    assert_eq!(
        reclaim.orphaned_hostfs_fds.len(),
        1,
        "the host-backed descriptor's remote fd must be reclaimed"
    );
    assert_eq!(reclaim.orphaned_hostfs_fds[0], 70, "the reclaimed remote fd must be 70");
    assert_eq!(reclaim.pipe_closures.len(), 1, "exactly the write end is reclaimed");
    assert_eq!(reclaim.pipe_closures[0].pipe_id, pipe_id, "the closure targets our pipe");
    assert!(reclaim.pipe_closures[0].was_write, "the reclaimed end is the write end");

    // The read end survives because it was not flagged.
    assert!(vfs_resolve(read_fd).is_some(), "the unflagged read end must survive");
    assert_eq!(vfs_get_fd_flags(write_fd), None, "the flagged write end must be dropped");
    assert_eq!(vfs_get_fd_flags(hostfs_fd), None, "the flagged hostfs descriptor must be dropped");

    forget_processes(&[pid]);
}

/// Tests that applying close-on-exec to a process with no flagged descriptor is a no-op: every
/// descriptor survives, nothing is reclaimed, and the generation is left unchanged.
#[test]
fn exec_cloexec_without_flagged_is_noop() {
    let _guard = FORK_TEST_GUARD.lock();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7263);
    set_current_process(pid);

    let fd: c_int = alloc_fd(VfsFileHandle::Console(ConsoleHandle::new(ConsoleStream::Stdout)))
        .expect("console alloc should succeed");
    let generation_before: u64 = registry_generation(pid).expect("generation should be recorded");

    let reclaim: ProcessExitReclaim = vfs_exec_cloexec(pid);
    assert!(reclaim.orphaned_hostfs_fds.is_empty(), "nothing is reclaimed");
    assert!(reclaim.pipe_closures.is_empty(), "nothing is reclaimed");
    assert!(vfs_resolve(fd).is_some(), "the unflagged descriptor survives");
    assert_eq!(
        registry_generation(pid).expect("generation should be recorded"),
        generation_before,
        "a no-op must not advance the generation"
    );

    forget_processes(&[pid]);
}

/// Tests that applying close-on-exec to an unregistered process reclaims nothing and does not
/// panic.
#[test]
fn exec_cloexec_unknown_pid_is_noop() {
    let _guard = FORK_TEST_GUARD.lock();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7264);
    // Deliberately leave the process unregistered.
    let reclaim: ProcessExitReclaim = vfs_exec_cloexec(pid);
    assert!(reclaim.orphaned_hostfs_fds.is_empty(), "an unknown process reclaims nothing");
    assert!(reclaim.pipe_closures.is_empty(), "an unknown process reclaims nothing");
}

/// Tests that close-on-exec last-reference accounting respects shared open file descriptions: a
/// host-backed description still referenced by a surviving `dup` sibling is not reclaimed when
/// its close-on-exec alias is dropped.
#[test]
fn exec_cloexec_shared_description_not_reclaimed() {
    let _guard = FORK_TEST_GUARD.lock();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7265);
    set_current_process(pid);

    // A host-backed descriptor duplicated onto a second number: the two share one description.
    let hostfs_fd: c_int = vfs_alloc_hostfs(71, false, None, file_access_mode::O_RDONLY)
        .expect("hostfs alloc should succeed");
    let dup_fd: c_int = vfs_dup(hostfs_fd).expect("dup should succeed");
    // Flag only the original close-on-exec; the dup sibling stays unflagged.
    let mut cloexec: FdFlags = FdFlags::default();
    cloexec.set_close_on_exec(true);
    vfs_set_fd_flags(hostfs_fd, cloexec).expect("setting close-on-exec should succeed");

    let reclaim: ProcessExitReclaim = vfs_exec_cloexec(pid);
    assert!(
        reclaim.orphaned_hostfs_fds.is_empty(),
        "a description still held by a dup sibling must not be reclaimed"
    );
    assert_eq!(vfs_get_fd_flags(hostfs_fd), None, "the flagged alias must be dropped");
    assert_eq!(
        vfs_hostfs_remote_fd(dup_fd),
        Some(71),
        "the surviving dup sibling must keep the description"
    );

    forget_processes(&[pid]);
}

/// Tests that `F_SETFD` stores the per-descriptor flags and `F_GETFD` reads them back
/// (<https://github.com/nanvix/nanvix/issues/2604>).
#[test]
fn fcntl_fd_flags_round_trip() {
    let _guard = FORK_TEST_GUARD.lock();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7221);
    set_current_process(pid);

    let fd: c_int = alloc_fd(VfsFileHandle::Console(ConsoleHandle::new(ConsoleStream::Stdout)))
        .expect("console alloc should succeed");
    let raw_flags: c_int = FD_CLOEXEC | FD_CLOFORK;

    vfs_fcntl(fd, file_control_request::F_SETFD, raw_flags)
        .expect("F_SETFD should store descriptor flags");
    assert_eq!(
        vfs_fcntl(fd, file_control_request::F_GETFD, 0).expect("F_GETFD should succeed"),
        raw_flags,
        "F_GETFD should return the flags stored by F_SETFD"
    );

    let stored_flags: FdFlags = vfs_get_fd_flags(fd).expect("fd flags should be recorded");
    assert!(stored_flags.close_on_exec(), "FD_CLOEXEC should be recorded");
    assert!(stored_flags.close_on_fork(), "FD_CLOFORK should be recorded");

    forget_processes(&[pid]);
}

/// Tests that `F_SETFD` updates only the addressed descriptor, so a forked child and its parent
/// keep independent flags (<https://github.com/nanvix/nanvix/issues/2604>).
#[test]
fn fcntl_fd_flags_are_per_descriptor_after_fork() {
    let _guard = FORK_TEST_GUARD.lock();
    let (parent, child): (ProcessIdentifier, ProcessIdentifier) =
        (ProcessIdentifier::from(0x7231), ProcessIdentifier::from(0x7232));

    set_current_process(parent);
    let fd: c_int = alloc_fd(VfsFileHandle::Console(ConsoleHandle::new(ConsoleStream::Stdout)))
        .expect("console alloc should succeed");
    vfs_fork_clone(parent, child).expect("fork clone should succeed");

    set_current_process(child);
    vfs_fcntl(fd, file_control_request::F_SETFD, FD_CLOEXEC).expect("child F_SETFD should succeed");
    assert_eq!(
        vfs_fcntl(fd, file_control_request::F_GETFD, 0).expect("child F_GETFD should succeed"),
        FD_CLOEXEC,
        "child should see its own descriptor flag"
    );

    set_current_process(parent);
    assert_eq!(
        vfs_fcntl(fd, file_control_request::F_GETFD, 0).expect("parent F_GETFD should succeed"),
        0,
        "parent descriptor flags should remain unchanged"
    );

    forget_processes(&[parent, child]);
}

/// Tests that `F_SETFD` updates only the addressed descriptor, so two descriptors that share a
/// single open file description through `dup` keep independent flags: a later update to one
/// never mutates the other (<https://github.com/nanvix/nanvix/issues/2604>).
#[test]
fn fcntl_fd_flags_are_per_descriptor_after_dup() {
    let _guard = FORK_TEST_GUARD.lock();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7521);
    set_current_process(pid);

    // `dup` aliases the source's open file description, so both descriptors address the same
    // underlying file — the precondition for proving the flags stay per descriptor.
    let fd: c_int = vfs_alloc_hostfs(65, false, None, file_access_mode::O_RDONLY)
        .expect("alloc should succeed");
    let dup_fd: c_int = vfs_dup(fd).expect("dup should succeed");
    assert!(
        Arc::ptr_eq(&entry_arc(fd).unwrap(), &entry_arc(dup_fd).unwrap()),
        "dup must alias the same open file description"
    );

    // Updating the duplicate must not surface on the source descriptor.
    vfs_fcntl(dup_fd, file_control_request::F_SETFD, FD_CLOFORK)
        .expect("F_SETFD on the duplicate should succeed");
    assert_eq!(
        vfs_fcntl(dup_fd, file_control_request::F_GETFD, 0).expect("duplicate F_GETFD"),
        FD_CLOFORK,
        "the duplicate should report its own descriptor flag"
    );
    assert_eq!(
        vfs_fcntl(fd, file_control_request::F_GETFD, 0).expect("source F_GETFD"),
        0,
        "the source descriptor must be unaffected by the duplicate's F_SETFD"
    );

    // The reverse holds too: updating the source leaves the duplicate's flag intact.
    vfs_fcntl(fd, file_control_request::F_SETFD, FD_CLOEXEC)
        .expect("F_SETFD on the source should succeed");
    assert_eq!(
        vfs_fcntl(fd, file_control_request::F_GETFD, 0).expect("source F_GETFD"),
        FD_CLOEXEC,
        "the source should report its own descriptor flag"
    );
    assert_eq!(
        vfs_fcntl(dup_fd, file_control_request::F_GETFD, 0).expect("duplicate F_GETFD"),
        FD_CLOFORK,
        "the duplicate's descriptor flag must be unaffected by the source's F_SETFD"
    );

    forget_processes(&[pid]);
}

/// Asserts that `open`, called with each combination of `O_CLOEXEC` and `O_CLOFORK`, creates a
/// descriptor that has exactly the matching `FD_CLOEXEC` and `FD_CLOFORK` flags.
fn assert_open_sets_descriptor_flags(
    kind: &str,
    open: impl Fn(c_int) -> Result<c_int, Fat32Error>,
) {
    for (open_flags, fd_flags) in [
        (0, 0),
        (file_creation_flags::O_CLOEXEC, FD_CLOEXEC),
        (file_creation_flags::O_CLOFORK, FD_CLOFORK),
        (file_creation_flags::O_CLOEXEC | file_creation_flags::O_CLOFORK, FD_CLOEXEC | FD_CLOFORK),
    ] {
        let fd: c_int = open(open_flags).unwrap_or_else(|error| panic!("open {kind}: {error:?}"));
        assert_eq!(
            vfs_get_fd_flags(fd).map(FdFlags::bits),
            Some(fd_flags),
            "descriptor flags of a {kind} opened with flags {open_flags:#x}"
        );
        vfs_close(fd).expect("close descriptor");
    }
}

/// Tests that `O_CLOEXEC` and `O_CLOFORK` set `FD_CLOEXEC` and `FD_CLOFORK` on the descriptor that
/// an open creates, for every kind of file: the files and directories of local mounts, the devfs
/// directory, the devices, and the files and directories of the host file system.
#[test]
fn open_sets_requested_descriptor_flags() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7430);
    set_current_process(pid);
    let mount: &str = "/open-fd-flags";
    crate::state::create_mount(mount, crate::state::MIN_FAT_SIZE).expect("create mount");
    let read_only: c_int = file_access_mode::O_RDONLY;
    let read_write: c_int = file_access_mode::O_RDWR;

    assert_open_sets_descriptor_flags("local file", |flags| {
        vfs_open("/open-fd-flags/file", read_write | file_creation_flags::O_CREAT | flags)
    });
    assert_open_sets_descriptor_flags("local directory", |flags| {
        vfs_open(mount, read_only | file_creation_flags::O_DIRECTORY | flags)
    });
    assert_open_sets_descriptor_flags("devfs directory", |flags| {
        vfs_open("/dev", read_only | flags)
    });
    assert_open_sets_descriptor_flags("null device", |flags| {
        vfs_open("/dev/null", read_write | flags)
    });
    assert_open_sets_descriptor_flags("terminal device", |flags| {
        vfs_open("/dev/console", read_write | flags)
    });
    assert_open_sets_descriptor_flags("host file", |flags| {
        vfs_alloc_hostfs(80, false, None, read_write | flags)
    });
    assert_open_sets_descriptor_flags("host directory", |flags| {
        vfs_alloc_hostfs(81, true, Some(String::from("/host-fd-flags")), read_only | flags)
    });

    crate::state::unmount(mount).expect("unmount filesystem");
    forget_processes(&[pid]);
}

/// Tests that the descriptor flags that an open sets take effect: a forked child does not inherit a
/// descriptor opened with `O_CLOFORK`, and replacing the image of a process closes a descriptor
/// opened with `O_CLOEXEC`, while a descriptor opened without them survives both.
#[test]
fn open_descriptor_flags_apply_at_fork_and_exec() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let (parent, child): (ProcessIdentifier, ProcessIdentifier) =
        (ProcessIdentifier::from(0x7431), ProcessIdentifier::from(0x7432));
    set_current_process(parent);
    let mount: &str = "/open-fd-fork";
    crate::state::create_mount(mount, crate::state::MIN_FAT_SIZE).expect("create mount");
    let plain: c_int =
        vfs_open("/open-fd-fork/file", file_access_mode::O_RDWR | file_creation_flags::O_CREAT)
            .expect("create file");
    let both: c_int = vfs_open(
        "/open-fd-fork/file",
        file_access_mode::O_RDONLY
            | file_creation_flags::O_CLOEXEC
            | file_creation_flags::O_CLOFORK,
    )
    .expect("open file with O_CLOEXEC and O_CLOFORK");
    let cloexec: c_int = vfs_open(
        mount,
        file_access_mode::O_RDONLY
            | file_creation_flags::O_DIRECTORY
            | file_creation_flags::O_CLOEXEC,
    )
    .expect("open directory with O_CLOEXEC");
    let clofork: c_int = vfs_alloc_hostfs(
        82,
        false,
        None,
        file_access_mode::O_RDONLY | file_creation_flags::O_CLOFORK,
    )
    .expect("open host file with O_CLOFORK");

    // The child inherits every descriptor but those opened with `O_CLOFORK`.
    vfs_fork_clone(parent, child).expect("fork clone should succeed");
    set_current_process(child);
    assert_eq!(vfs_get_fd_flags(both), None, "a close-on-fork file must not be inherited");
    assert_eq!(vfs_get_fd_flags(clofork), None, "a close-on-fork host file must not be inherited");
    assert_eq!(
        vfs_get_fd_flags(cloexec).map(FdFlags::bits),
        Some(FD_CLOEXEC),
        "a close-on-exec directory is inherited with its flag"
    );
    assert_eq!(vfs_get_fd_flags(plain).map(FdFlags::bits), Some(0), "a plain file is inherited");

    // Replacing the image of the child closes the descriptor opened with `O_CLOEXEC`.
    drop(vfs_exec_cloexec(child));
    assert_eq!(vfs_get_fd_flags(cloexec), None, "a close-on-exec directory must be closed at exec");
    assert_eq!(vfs_get_fd_flags(plain).map(FdFlags::bits), Some(0), "a plain file survives exec");

    // The parent keeps the descriptors opened with `O_CLOFORK`.
    set_current_process(parent);
    assert_eq!(vfs_get_fd_flags(both).map(FdFlags::bits), Some(FD_CLOEXEC | FD_CLOFORK));
    assert_eq!(vfs_get_fd_flags(clofork).map(FdFlags::bits), Some(FD_CLOFORK));

    drop(vfs_process_exit(child));
    drop(vfs_process_exit(parent));
    crate::state::unmount(mount).expect("unmount filesystem");
    forget_processes(&[parent, child]);
}

/// Tests that `O_CREAT | O_EXCL` creates a file with `O_TRUNC` too, as POSIX allows, and that it
/// still fails on a file that exists.
#[test]
fn open_exclusive_create_with_truncate() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7436);
    set_current_process(pid);
    let mount: &str = "/open-excl-trunc";
    crate::state::create_mount(mount, crate::state::MIN_FAT_SIZE).expect("create mount");
    let flags: c_int = file_access_mode::O_WRONLY
        | file_creation_flags::O_CREAT
        | file_creation_flags::O_EXCL
        | file_creation_flags::O_TRUNC;

    let fd: c_int = vfs_open("/open-excl-trunc/file", flags).expect("create the file");
    vfs_close(fd).expect("close the file");
    assert_eq!(vfs_open("/open-excl-trunc/file", flags), Err(Fat32Error::AlreadyExists));

    crate::state::unmount(mount).expect("unmount filesystem");
    forget_processes(&[pid]);
}

/// Tests that at process exit a lone socket token surfaces its `networkd` descriptor in
/// [`ProcessExitReclaim::orphaned_socket_fds`] (so the daemon closes the endpoint), while a lone
/// console token contributes nothing. Crucially, neither is mistaken for a hostfs or pipe
/// handle.
#[test]
fn process_exit_reclaims_socket_and_nothing_for_console() {
    let _guard = FORK_TEST_GUARD.lock();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7211);
    set_current_process(pid);

    // A console token and a socket token, each the sole reference held by this process.
    alloc_fd(VfsFileHandle::Console(ConsoleHandle::new(ConsoleStream::Stderr)))
        .expect("console alloc should succeed");
    alloc_fd(VfsFileHandle::Socket(SocketHandle::new(99))).expect("socket alloc should succeed");

    // Exit reclaims the socket's networkd descriptor as the sole reference, and nothing for the
    // inert console token or for hostfs/pipe handles.
    let reclaim: ProcessExitReclaim = vfs_process_exit(pid);
    assert!(
        reclaim.orphaned_hostfs_fds.is_empty(),
        "console and socket tokens own no hostfs descriptor"
    );
    assert!(reclaim.pipe_closures.is_empty(), "console and socket tokens trigger no pipe closures");
    assert_eq!(reclaim.orphaned_socket_fds.len(), 1, "exactly one socket descriptor is reclaimed");
    assert_eq!(
        reclaim.orphaned_socket_fds[0], 99,
        "a sole-reference socket surfaces its networkd descriptor for closing"
    );

    forget_processes(&[pid]);
}

/// Tests that process exit reports a duplicated socket endpoint only once. A `dup` sibling
/// shares the same open-file description, so vfsd must not ask `networkd` to close the same
/// remote endpoint once per descriptor slot when the process exits with both aliases live.
#[test]
fn process_exit_reclaims_duplicated_socket_once() {
    let _guard = FORK_TEST_GUARD.lock();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7212);
    set_current_process(pid);

    let fd: c_int = vfs_register_socket(100).expect("register socket");
    let dup_fd: c_int = vfs_dup(fd).expect("dup socket");

    let reclaim: ProcessExitReclaim = vfs_process_exit(pid);
    assert_eq!(
        reclaim.orphaned_socket_fds,
        [100],
        "a duplicated socket endpoint must be reclaimed exactly once"
    );
    assert!(reclaim.orphaned_hostfs_fds.is_empty(), "no hostfs fds were opened");
    assert!(reclaim.pipe_closures.is_empty(), "no pipe ends were opened");
    let _ = dup_fd;

    forget_processes(&[pid]);
}

/// Tests that a socket inherited across `fork()` is reference-counted, not shared: a child
/// closing its inherited copy must not tear down the parent's socket endpoint. This is the core
/// regression guard for `nanvix/nanvix#2609`. Before the child closes, neither process is the
/// last reference (so vfsd would not forward the close to `networkd`); once the child has
/// closed, the parent is the sole, last reference and its socket remains fully resolvable.
#[test]
fn fork_socket_close_is_isolated() {
    let _guard = FORK_TEST_GUARD.lock();
    let (parent, child): (ProcessIdentifier, ProcessIdentifier) =
        (ProcessIdentifier::from(0x7231), ProcessIdentifier::from(0x7232));

    // Parent creates a socket; it is the sole reference before the fork.
    set_current_process(parent);
    let fd: c_int = vfs_register_socket(2070).expect("register socket should succeed");
    assert!(vfs_socket_is_last_ref(fd), "the only descriptor is the last reference");

    // Fork: parent and child now share the same socket open-file description.
    vfs_fork_clone(parent, child).expect("fork clone should succeed");
    set_current_process(parent);
    assert!(!vfs_socket_is_last_ref(fd), "parent must not be the last reference after fork");
    set_current_process(child);
    assert!(!vfs_socket_is_last_ref(fd), "child must not be the last reference after fork");

    // The child closes its inherited copy. Because it is not the last reference, vfsd would not
    // forward the endpoint close to `networkd`, so the parent's socket survives.
    vfs_close(fd).expect("child close should succeed");
    assert_eq!(vfs_socket_remote_fd(fd), None, "the child's socket descriptor is gone");

    // The parent's socket is untouched and is now the sole, last reference.
    set_current_process(parent);
    assert_eq!(
        vfs_socket_remote_fd(fd),
        Some(2070),
        "the parent's socket must survive the child's close (nanvix/nanvix#2609)"
    );
    assert!(
        vfs_socket_is_last_ref(fd),
        "the parent becomes the last reference once the child has closed"
    );

    forget_processes(&[parent, child]);
}

/// Tests that a child exiting while it still holds an inherited socket does not close the shared
/// endpoint: `vfs_process_exit` surfaces no orphaned socket because the parent still references
/// it. Only when the last holder (the parent) exits is the endpoint reclaimed — exactly once —
/// so there is neither a premature close (`nanvix/nanvix#2609`) nor a leak. This covers the
/// issue's "implicitly when the child exits" case, which the explicit-close acceptance test does
/// not exercise.
#[test]
fn fork_socket_child_exit_preserves_parent() {
    let _guard = FORK_TEST_GUARD.lock();
    let (parent, child): (ProcessIdentifier, ProcessIdentifier) =
        (ProcessIdentifier::from(0x7241), ProcessIdentifier::from(0x7242));

    // Parent creates a socket and forks; the child inherits a shared reference.
    set_current_process(parent);
    let fd: c_int = vfs_register_socket(2071).expect("register socket should succeed");
    vfs_fork_clone(parent, child).expect("fork clone should succeed");

    // The child exits without closing its inherited socket. The endpoint must not be orphaned,
    // because the parent still holds a reference to it.
    let child_reclaim: ProcessExitReclaim = vfs_process_exit(child);
    assert!(
        child_reclaim.orphaned_socket_fds.is_empty(),
        "a child exiting while the parent holds the socket must not close the endpoint \
         (nanvix/nanvix#2609)"
    );

    // The parent's socket is intact and is now the sole, last reference.
    set_current_process(parent);
    assert_eq!(
        vfs_socket_remote_fd(fd),
        Some(2071),
        "the parent's socket must survive the child's exit"
    );
    assert!(vfs_socket_is_last_ref(fd), "the parent is the last reference after the child exits");

    // When the last holder exits, the endpoint is reclaimed exactly once so `networkd` closes
    // it — no leak.
    let parent_reclaim: ProcessExitReclaim = vfs_process_exit(parent);
    assert_eq!(
        parent_reclaim.orphaned_socket_fds,
        [2071],
        "the last holder's exit closes the endpoint exactly once (no leak)"
    );

    forget_processes(&[parent, child]);
}

// -- root console seeding tests ----------------------------------------------

/// Tests that seeding the root installs console tokens at descriptors `0`/`1`/`2` carrying the
/// matching stream identity, and marks the root's state active. This is what makes vfsd the
/// authoritative bookkeeper of the standard streams.
#[test]
fn seed_root_console_installs_stdio() {
    let _guard = FORK_TEST_GUARD.lock();
    let root: ProcessIdentifier = root_process_identifier();

    vfs_seed_root_console(root);

    let procs = PROCESSES.lock();
    let state = procs
        .get(&root)
        .expect("root state should exist after seeding");
    assert!(state.initialized, "a seeded root must be active");
    assert_eq!(state.slots.len(), 3, "seeding installs exactly the three standard streams");
    for (fd, expected) in [
        (STDIN_FILENO, ConsoleStream::Stdin),
        (STDOUT_FILENO, ConsoleStream::Stdout),
        (STDERR_FILENO, ConsoleStream::Stderr),
    ] {
        let slot = state
            .slots
            .get(&fd)
            .expect("console slot should be installed");
        match &slot.file.lock().handle {
            VfsFileHandle::Console(h) => {
                assert_eq!(h.stream(), expected, "console slot should carry its stream identity")
            },
            _ => panic!("descriptor {fd} should be a console token"),
        }
        assert_eq!(slot.fd_flags, FdFlags::default(), "console slots are not close-on-fork");
    }
    drop(procs);

    forget_processes(&[root]);
}

/// Tests that root-console seeding runs exactly once: the one-shot guard makes a second call —
/// even for a different pid — a no-op that registers nothing. This is what guarantees a forked
/// child, which reaches vfsd only after the root, is never seeded directly.
#[test]
fn seed_runs_once() {
    let _guard = FORK_TEST_GUARD.lock();
    let root: ProcessIdentifier = root_process_identifier();
    let other: ProcessIdentifier = ProcessIdentifier::from(ProcessIdentifier::VFSD_RAW + 2);

    vfs_seed_root_console(root);
    // A second seeding attempt (here for a different pid) must do nothing at all.
    vfs_seed_root_console(other);

    assert_eq!(registry_open_fd_count(root), 3, "root keeps its three console descriptors");
    assert!(
        PROCESSES.lock().get(&other).is_none(),
        "a second seeding attempt must not register or seed another process"
    );

    forget_processes(&[root, other]);
}

/// Tests that a forked child whose first request races ahead of the fork-clone notification is
/// not seeded directly. The non-root seeding attempt must leave the child as an uninitialized
/// placeholder and must not consume the root's one-shot latch; once the root is seeded, the
/// fork-clone overwrites the placeholder and installs the shared console slots in the child.
#[test]
fn racing_child_seed_attempt_remains_placeholder() {
    let _guard = FORK_TEST_GUARD.lock();
    let root: ProcessIdentifier = root_process_identifier();
    let child: ProcessIdentifier = ProcessIdentifier::from(ProcessIdentifier::VFSD_RAW + 2);

    // This mirrors vfsd's syscall path for a child request that arrives before procd's
    // fork-clone notification: bind the child, then try the root-seeding hook.
    set_current_process(child);
    vfs_seed_root_console(child);
    {
        let procs = PROCESSES.lock();
        let child_state = procs.get(&child).expect("child placeholder should exist");
        assert!(
            !child_state.initialized,
            "a non-root seeding attempt must not activate the racing child"
        );
        assert!(child_state.slots.is_empty(), "racing child must not receive console slots");
        assert!(
            procs.get(&root).is_none(),
            "non-root seeding must not create the root state as a side effect"
        );
    }

    // Now vfsd learns the root pid (e.g., through the fork-clone parent) and seeds it. The
    // clone must overwrite the still-uninitialized child placeholder.
    vfs_seed_root_console(root);
    vfs_fork_clone(root, child).expect("fork clone over racing placeholder should succeed");

    let procs = PROCESSES.lock();
    let root_state = procs.get(&root).expect("root state should exist");
    let child_state = procs.get(&child).expect("child state should exist");
    assert!(child_state.initialized, "fork-cloned child should be active");
    for fd in [STDIN_FILENO, STDOUT_FILENO, STDERR_FILENO] {
        let root_slot = root_state.slots.get(&fd).expect("root console slot");
        let child_slot = child_state.slots.get(&fd).expect("child console slot");
        assert!(
            Arc::ptr_eq(&root_slot.file, &child_slot.file),
            "child descriptor {fd} must inherit the root's console slot through fork-clone"
        );
    }
    drop(procs);

    forget_processes(&[root, child]);
}

/// Tests that a forked child's console descriptors are the very same open file descriptions as
/// the root's — `Arc`-shared, not freshly created — so the standard streams keep POSIX shared
/// offsets across a fork. Root-only seeding plus cloning is the sole path by which a child
/// receives `0`/`1`/`2`.
#[test]
fn fork_shares_console_slots_with_parent() {
    let _guard = FORK_TEST_GUARD.lock();
    let root: ProcessIdentifier = root_process_identifier();
    let child: ProcessIdentifier = ProcessIdentifier::from(ProcessIdentifier::VFSD_RAW + 2);

    vfs_seed_root_console(root);
    vfs_fork_clone(root, child).expect("fork clone should succeed");

    let procs = PROCESSES.lock();
    let root_state = procs.get(&root).expect("root state should exist");
    let child_state = procs.get(&child).expect("child state should exist");
    for fd in [STDIN_FILENO, STDOUT_FILENO, STDERR_FILENO] {
        let root_slot = root_state.slots.get(&fd).expect("root console slot");
        let child_slot = child_state.slots.get(&fd).expect("child console slot");
        assert!(
            Arc::ptr_eq(&root_slot.file, &child_slot.file),
            "child descriptor {fd} must share the root's open file description, not a fresh one"
        );
    }
    drop(procs);

    forget_processes(&[root, child]);
}

/// Tests that an active child that has closed every descriptor is still not overwritten by a
/// fork-clone. The explicit active marker — not a descriptor count — guards the table, so an
/// initialized-but-empty state is correctly refused where the old `is_empty` predicate would
/// have clobbered it.
#[test]
fn fork_into_active_child_with_no_descriptors_is_rejected() {
    let _guard = FORK_TEST_GUARD.lock();
    let (parent, child): (ProcessIdentifier, ProcessIdentifier) =
        (ProcessIdentifier::from(0x7331), ProcessIdentifier::from(0x7332));

    // The child becomes active by allocating a descriptor, then closes it: its table is empty
    // but it remains a real, initialized process.
    set_current_process(child);
    let fd: c_int = vfs_alloc_hostfs(71, false, None, file_access_mode::O_RDONLY)
        .expect("alloc should succeed");
    vfs_close(fd).expect("close should succeed");
    assert_eq!(registry_open_fd_count(child), 0, "child holds no descriptors after closing");

    // Forking onto it must still be refused: an active state is never an overwritable
    // placeholder, even with an empty table.
    let err: Fat32Error =
        vfs_fork_clone(parent, child).expect_err("fork into active child should fail");
    assert_eq!(err, Fat32Error::AlreadyExists, "active child must be rejected even when empty");

    forget_processes(&[parent, child]);
}

// -- dup / dup2 / F_DUPFD slot-table tests ------------------------------------

/// Tests that `vfs_dup` aliases the source's open file description into the lowest free slot and
/// that the duplicate starts with `FD_CLOEXEC` cleared without disturbing the source's flags.
#[test]
fn dup_aliases_description_and_clears_cloexec() {
    let _guard = FORK_TEST_GUARD.lock();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7501);
    set_current_process(pid);

    let fd: c_int = vfs_alloc_hostfs(60, false, None, file_access_mode::O_RDONLY).expect("alloc");
    // Mark the source close-on-exec so we can prove the duplicate does not inherit it.
    let mut flags: FdFlags = FdFlags::default();
    flags.set_close_on_exec(true);
    vfs_set_fd_flags(fd, flags).expect("set source flags");

    let dup_fd: c_int = vfs_dup(fd).expect("dup");
    assert_eq!(dup_fd, fd + 1, "dup returns the lowest free descriptor");

    // The duplicate shares the source's open file description (same offset).
    {
        let procs = PROCESSES.lock();
        let state = procs.get(&pid).expect("state");
        assert!(
            Arc::ptr_eq(&state.slots[&fd].file, &state.slots[&dup_fd].file),
            "dup must alias the same open file description"
        );
    }
    // POSIX: the duplicate has close-on-exec cleared; the source keeps its own flag.
    assert!(
        !vfs_get_fd_flags(dup_fd).expect("dup flags").close_on_exec(),
        "a dup'd descriptor must start with FD_CLOEXEC cleared"
    );
    assert!(
        vfs_get_fd_flags(fd).expect("source flags").close_on_exec(),
        "the source descriptor's flags must be unaffected by dup"
    );

    forget_processes(&[pid]);
}

/// Tests that `vfs_dup_from` (the `fcntl(F_DUPFD, arg)` primitive) allocates the lowest free
/// descriptor at or above the requested minimum.
#[test]
fn dup_from_allocates_at_or_above_min() {
    let _guard = FORK_TEST_GUARD.lock();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7502);
    set_current_process(pid);

    let fd: c_int = vfs_alloc_hostfs(61, false, None, file_access_mode::O_RDONLY).expect("alloc");
    // Request a duplicate no lower than 10; nothing is allocated there yet, so it lands on 10.
    let high: c_int = vfs_dup_from(fd, 10).expect("dup_from");
    assert_eq!(high, 10, "F_DUPFD must return the lowest free fd >= arg");
    // A second request with the same floor skips the now-occupied 10 and lands on 11.
    let higher: c_int = vfs_dup_from(fd, 10).expect("dup_from again");
    assert_eq!(higher, 11, "the next duplicate skips the occupied floor");
    assert!(
        Arc::ptr_eq(&entry_arc(fd).unwrap(), &entry_arc(high).unwrap()),
        "F_DUPFD must alias the same open file description"
    );

    assert_eq!(
        vfs_dup_from(fd, -1).unwrap_err(),
        Fat32Error::InvalidArgument,
        "F_DUPFD with a negative floor must be rejected"
    );

    forget_processes(&[pid]);
}

/// Tests that `vfs_dup_internal` duplicates a descriptor into the lowest free internal descriptor,
/// from `MAX_OPEN_FDS` up, with the requested descriptor flags, whatever the soft limit on open
/// files, that programs can neither allocate nor target internal descriptors, that the internal
/// descriptors run out, and that closing one releases it.
#[test]
fn internal_descriptors_lie_beyond_those_of_programs() {
    let _guard = FORK_TEST_GUARD.lock();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7531);
    set_current_process(pid);

    let fd: c_int = vfs_alloc_hostfs(64, false, None, file_access_mode::O_RDONLY).expect("alloc");
    set_open_files_limits(0, MAX_OPEN_FDS).expect("the soft limit can be lowered to zero");
    let flags: FdFlags = FdFlags::try_from_bits(FD_CLOEXEC | FD_CLOFORK).expect("valid flags");
    let internal: c_int = vfs_dup_internal(fd, flags).expect("internal duplicate");
    assert_eq!(internal, MAX_OPEN_FDS, "the first internal descriptor follows those of programs");
    assert_eq!(vfs_get_fd_flags(internal), Some(flags), "the duplicate has the requested flags");
    assert!(
        Arc::ptr_eq(&entry_arc(fd).unwrap(), &entry_arc(internal).unwrap()),
        "an internal duplicate must alias the same open file description"
    );
    let closed: Result<c_int, Fat32Error> = vfs_dup_internal(internal + 1, flags);
    assert_eq!(closed, Err(Fat32Error::InvalidFd), "a descriptor that is not open is rejected");

    // Programs allocate below the soft limit only, and `dup2()` targets no internal descriptor.
    assert_eq!(vfs_dup(fd).unwrap_err(), Fat32Error::TooManyOpenFiles, "dup() under zero");
    set_open_files_limits(MAX_OPEN_FDS, MAX_OPEN_FDS).expect("the soft limit can be raised back");
    let from: Result<c_int, Fat32Error> = vfs_dup_from(fd, internal);
    assert_eq!(from, Err(Fat32Error::InvalidArgument), "F_DUPFD from an internal descriptor");
    assert_eq!(vfs_dup2(fd, internal), Err(Fat32Error::InvalidFd), "dup2() onto a held one");
    assert_eq!(vfs_dup2(fd, internal + 1), Err(Fat32Error::InvalidFd), "dup2() onto a free one");
    let dup3: Result<c_int, Fat32Error> = vfs_dup2_with_flags(fd, internal, flags);
    assert_eq!(dup3, Err(Fat32Error::InvalidFd), "dup3() onto a held one");
    assert_eq!(vfs_get_fd_flags(internal), Some(flags), "failed calls leave it alone");

    // The internal descriptors run out, and closing one releases it for the next duplicate.
    let mut last: c_int = internal;
    for _ in 1..MAX_INTERNAL_FDS {
        last = vfs_dup_internal(fd, FdFlags::default()).expect("free internal descriptor");
    }
    assert_eq!(last, MAX_OPEN_FDS + MAX_INTERNAL_FDS - 1, "the internal descriptors end");
    let full: Result<c_int, Fat32Error> = vfs_dup_internal(fd, flags);
    assert_eq!(full, Err(Fat32Error::TooManyOpenFiles), "no internal descriptor is free");
    vfs_close(internal).expect("an internal descriptor can be closed");
    assert_eq!(vfs_get_fd_flags(internal), None, "closing an internal descriptor releases it");
    assert_eq!(vfs_dup_internal(fd, flags), Ok(internal), "the next duplicate takes it again");

    forget_processes(&[pid]);
}

/// Tests that `fork()` drops the internal descriptors flagged close-on-fork from the child, and
/// copies the others, that `exec()` closes those flagged close-on-exec, and that the exit of the
/// process reclaims the files that only they still refer to.
#[test]
fn internal_descriptors_follow_fork_exec_and_exit() {
    let _guard = FORK_TEST_GUARD.lock();
    let (parent, child): (ProcessIdentifier, ProcessIdentifier) =
        (ProcessIdentifier::from(0x7532), ProcessIdentifier::from(0x7533));
    set_current_process(parent);

    let fd: c_int = vfs_alloc_hostfs(65, false, None, file_access_mode::O_RDONLY).expect("alloc");
    let held: FdFlags = FdFlags::try_from_bits(FD_CLOEXEC | FD_CLOFORK).expect("valid flags");
    let shared: FdFlags = FdFlags::try_from_bits(FD_CLOEXEC).expect("valid flags");
    let request: c_int = vfs_dup_internal(fd, held).expect("duplicate of a request");
    let mapping: c_int = vfs_dup_internal(fd, shared).expect("duplicate of a shared mapping");

    vfs_fork_clone(parent, child).expect("fork clone should succeed");
    set_current_process(child);
    assert_eq!(vfs_get_fd_flags(request), None, "a close-on-fork descriptor is dropped");
    assert_eq!(vfs_get_fd_flags(mapping), Some(shared), "the other one is inherited");
    drop(vfs_exec_cloexec(child));
    assert_eq!(vfs_get_fd_flags(mapping), None, "a close-on-exec descriptor is closed");
    assert_eq!(vfs_hostfs_remote_fd(fd), Some(65), "the descriptor of the program stays open");

    set_current_process(parent);
    assert_eq!(vfs_get_fd_flags(request), Some(held), "the parent keeps its descriptors");
    vfs_close(fd).expect("close the descriptor of the program");
    set_current_process(child);
    vfs_close(fd).expect("close the descriptor of the program");
    let reclaim: ProcessExitReclaim = vfs_process_exit(parent);
    assert_eq!(reclaim.orphaned_hostfs_fds, [65], "exit reclaims the file of the internal ones");

    forget_processes(&[parent, child]);
}

/// Tests that `vfs_dup2` re-points `newfd` at `oldfd`'s description across backends and that the
/// previous occupant of `newfd` is released.
#[test]
fn dup2_repoints_across_backends() {
    let _guard = FORK_TEST_GUARD.lock();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7503);
    set_current_process(pid);

    // A console descriptor and an independent host-backed file descriptor.
    let console_fd: c_int =
        alloc_fd(VfsFileHandle::Console(ConsoleHandle::new(ConsoleStream::Stdout)))
            .expect("console alloc");
    let file_fd: c_int =
        vfs_alloc_hostfs(62, false, None, file_access_mode::O_RDONLY).expect("file alloc");
    // The file is the sole reference before dup2.
    assert!(vfs_hostfs_is_last_ref(file_fd), "file should be the last reference pre-dup2");

    // dup2(file_fd, console_fd): the console slot now aliases the file's description — the
    // cross-backend redirection the old split model could not express.
    let ret: c_int = vfs_dup2(file_fd, console_fd).expect("dup2");
    assert_eq!(ret, console_fd, "dup2 returns newfd");
    assert!(
        Arc::ptr_eq(&entry_arc(file_fd).unwrap(), &entry_arc(console_fd).unwrap()),
        "newfd must alias oldfd's open file description after dup2"
    );
    // Resolution now reports the former console descriptor as a vfsd-served file.
    assert_eq!(
        vfs_resolve(console_fd),
        Some((VfsRoute::Vfs, console_fd)),
        "the redirected descriptor must resolve to the file backend"
    );

    forget_processes(&[pid]);
}

/// Tests that `dup2(fd, fd)` is a no-op that returns `fd` and leaves the table generation
/// unchanged, while `dup2` with an invalid `oldfd` or an out-of-range `newfd` is rejected.
#[test]
fn dup2_noop_and_invalid_arguments() {
    let _guard = FORK_TEST_GUARD.lock();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7504);
    set_current_process(pid);

    let fd: c_int = vfs_alloc_hostfs(63, false, None, file_access_mode::O_RDONLY).expect("alloc");
    let before: u64 = vfs_current_generation();
    assert_eq!(vfs_dup2(fd, fd).expect("dup2 self"), fd, "dup2(fd, fd) returns fd");
    assert_eq!(vfs_current_generation(), before, "a no-op dup2 must not advance the generation");

    // An invalid source descriptor is rejected.
    assert_eq!(vfs_dup2(4096, fd).unwrap_err(), Fat32Error::InvalidFd, "bad oldfd rejected");
    // A newfd outside the flat namespace is rejected.
    assert_eq!(
        vfs_dup2(fd, MAX_OPEN_FDS).unwrap_err(),
        Fat32Error::InvalidFd,
        "newfd outside the flat namespace is rejected"
    );

    forget_processes(&[pid]);
}

/// Tests that `vfs_dup2_with_flags` gives `newfd` exactly the requested descriptor flags, whatever
/// the flags of the descriptor that it replaces, and that it leaves the flags of `oldfd` alone.
#[test]
fn dup2_with_flags_sets_descriptor_flags() {
    let _guard = FORK_TEST_GUARD.lock();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x750b);
    set_current_process(pid);

    let fd: c_int = vfs_alloc_hostfs(68, false, None, file_access_mode::O_RDONLY).expect("alloc");
    let both: c_int = file_creation_flags::O_CLOEXEC | file_creation_flags::O_CLOFORK;
    let target: c_int =
        vfs_alloc_hostfs(69, false, None, file_access_mode::O_RDONLY | both).expect("alloc target");
    for fd_flags in [FD_CLOEXEC | FD_CLOFORK, FD_CLOFORK, FD_CLOEXEC, 0] {
        let flags: FdFlags = FdFlags::try_from_bits(fd_flags).expect("valid descriptor flags");
        assert_eq!(vfs_dup2_with_flags(fd, target, flags), Ok(target));
        assert_eq!(vfs_get_fd_flags(target), Some(flags), "descriptor flags of the duplicate");
        assert_eq!(vfs_get_fd_flags(fd), Some(FdFlags::default()), "the source keeps its flags");
        assert!(
            Arc::ptr_eq(&entry_arc(fd).unwrap(), &entry_arc(target).unwrap()),
            "the duplicate must alias the open file description of the source"
        );
    }

    forget_processes(&[pid]);
}

/// Tests that when `dup2` displaces the last reference to a host-backed description, that
/// reference is dropped so the caller (vfsd) becomes responsible for reclaiming the remote
/// handle. The replaced slot must no longer reference the old description.
#[test]
fn dup2_releases_displaced_last_reference() {
    let _guard = FORK_TEST_GUARD.lock();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7505);
    set_current_process(pid);

    let src_fd: c_int =
        vfs_alloc_hostfs(64, false, None, file_access_mode::O_RDONLY).expect("src alloc");
    let victim_fd: c_int =
        vfs_alloc_hostfs(65, false, None, file_access_mode::O_RDONLY).expect("victim alloc");
    // The victim is the only reference to remote fd 65, so the daemon would inspect it for
    // reclaim before calling dup2.
    assert!(vfs_hostfs_is_last_ref(victim_fd), "victim is the last reference pre-dup2");
    assert_eq!(vfs_hostfs_remote_fd(victim_fd), Some(65));

    vfs_dup2(src_fd, victim_fd).expect("dup2");
    // The victim slot now points at the source's remote fd, and the displaced description is
    // gone (its Arc was dropped by dup2).
    assert_eq!(
        vfs_hostfs_remote_fd(victim_fd),
        Some(64),
        "the displaced slot must now alias the source's remote handle"
    );

    forget_processes(&[pid]);
}

/// Reproduces the ash I/O-redirection save/restore dance on the console:
///   savedfd = fcntl(1, F_DUPFD, 10);  // park the console stdout
///   dup2(file, 1);                    // redirect stdout to a file
///   dup2(savedfd, 1);                 // restore stdout to the console
///   close(savedfd);                   // drop the parked alias
/// After the dance, fd 1 must resolve back to the console.
#[test]
fn dup2_console_save_restore_dance_restores_console() {
    let _guard = FORK_TEST_GUARD.lock();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7506);
    set_current_process(pid);

    // Seed console stdin/stdout so stdout lands on fd 1 (the lowest free numbers).
    let stdin_fd: c_int =
        alloc_fd(VfsFileHandle::Console(ConsoleHandle::new(ConsoleStream::Stdin)))
            .expect("stdin alloc");
    assert_eq!(stdin_fd, STDIN_FILENO);
    let stdout_fd: c_int =
        alloc_fd(VfsFileHandle::Console(ConsoleHandle::new(ConsoleStream::Stdout)))
            .expect("stdout alloc");
    assert_eq!(stdout_fd, STDOUT_FILENO, "console stdout must be fd 1");

    // A file to redirect into.
    let file_fd: c_int =
        vfs_alloc_hostfs(70, false, None, file_access_mode::O_RDONLY).expect("file alloc");

    // savedfd = fcntl(1, F_DUPFD, 10): park the console stdout above the low range.
    let saved_fd: c_int = vfs_dup_from(stdout_fd, 10).expect("savefd");
    assert_eq!(saved_fd, 10);
    assert_eq!(
        vfs_resolve(saved_fd),
        Some((VfsRoute::Console, STDOUT_FILENO)),
        "the parked fd must alias the console"
    );

    // dup2(file, 1): redirect stdout to the file.
    vfs_dup2(file_fd, stdout_fd).expect("redirect");
    assert_eq!(
        vfs_resolve(stdout_fd).map(|(r, _)| r),
        Some(VfsRoute::Vfs),
        "fd 1 must route to the file while redirected"
    );

    // dup2(savedfd, 1): restore stdout to the console.
    vfs_dup2(saved_fd, stdout_fd).expect("restore");
    // close(savedfd): drop the parked alias.
    vfs_close(saved_fd).expect("close saved");

    // fd 1 must once again route to the console.
    assert_eq!(
        vfs_resolve(stdout_fd),
        Some((VfsRoute::Console, STDOUT_FILENO)),
        "after restore+close, fd 1 must resolve back to the console"
    );

    forget_processes(&[pid]);
}

// -- synthetic metadata tests -------------------------------------------------

/// Tests that a hostfs descriptor uses the shared hostfs identity allocation.
#[test]
fn fstat_hostfs_uses_hostfs_identity() {
    let _guard = FORK_TEST_GUARD.lock();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7508);
    set_current_process(pid);

    let fd: c_int =
        vfs_alloc_hostfs(80, false, None, file_access_mode::O_RDONLY).expect("hostfs alloc");
    let mut st: ::sysapi::sys_stat::stat = Default::default();
    vfs_fstat(fd, &mut st).expect("fstat hostfs");

    assert_eq!(st.st_dev, FilesystemDeviceId::HostFs.into());
    assert_eq!(st.st_ino, HostFsInodeId::Fallback.into());

    forget_processes(&[pid]);
}

/// Tests that `vfs_fstat` reports a console descriptor as a character device with a stable
/// identity, and that a `dup`'d console descriptor shares that identity.
#[test]
fn fstat_console_reports_stable_character_device() {
    use ::sysapi::sys_stat::file_type;
    let _guard = FORK_TEST_GUARD.lock();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7507);
    set_current_process(pid);

    let console_fd: c_int =
        alloc_fd(VfsFileHandle::Console(ConsoleHandle::new(ConsoleStream::Stdout)))
            .expect("console alloc");

    let mut st: ::sysapi::sys_stat::stat = Default::default();
    vfs_fstat(console_fd, &mut st).expect("fstat console");
    assert_eq!(
        st.st_mode & file_type::S_IFMT,
        file_type::S_IFCHR,
        "a console descriptor must report as a character device"
    );
    assert_eq!(st.st_size, 0, "a console has no size");
    let (dev, ino): (_, _) = (st.st_dev, st.st_ino);

    // fstat is stable across calls.
    let mut st2: ::sysapi::sys_stat::stat = Default::default();
    vfs_fstat(console_fd, &mut st2).expect("fstat console again");
    assert_eq!((st2.st_dev, st2.st_ino), (dev, ino), "console identity must be stable");

    // A dup'd console descriptor shares the same identity.
    let dup_fd: c_int = vfs_dup(console_fd).expect("dup console");
    let mut st3: ::sysapi::sys_stat::stat = Default::default();
    vfs_fstat(dup_fd, &mut st3).expect("fstat dup'd console");
    assert_eq!(
        (st3.st_dev, st3.st_ino),
        (dev, ino),
        "a dup'd console descriptor must share its source's identity"
    );

    forget_processes(&[pid]);
}

/// Device and inode numbers that `vfs_fstat` reports for a descriptor, followed by the
/// `(tv_sec, tv_nsec)` pairs of its access, modification, and status change times.
type StatIdentity = ((dev_t, ino_t), [(::sysapi::sys_types::time_t, ::sysapi::ffi::c_long); 3]);

/// Returns the identity and timestamps that `vfs_fstat` reports for `fd` in the current process.
fn stat_identity(fd: c_int) -> StatIdentity {
    let mut st: ::sysapi::sys_stat::stat = Default::default();
    vfs_fstat(fd, &mut st).expect("fstat should succeed");
    let times: [(::sysapi::sys_types::time_t, ::sysapi::ffi::c_long); 3] =
        [st.st_atim, st.st_mtim, st.st_ctim].map(|time| (time.tv_sec, time.tv_nsec));
    ((st.st_dev, st.st_ino), times)
}

/// Tests that `vfs_fstat` reports a socket descriptor as a socket rather than as a regular file:
/// the socket type with every permission bit set, no size or blocks, the synthetic sockfs device,
/// the identity allocated when the socket was registered, and its registration time for all three
/// times.
#[test]
fn fstat_socket_reports_socket_metadata() {
    let _guard = FORK_TEST_GUARD.lock();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x7509);
    set_current_process(pid);

    let fd: c_int = vfs_register_socket(2080).expect("register socket");
    let file: OpenFile = entry_arc(fd).expect("the socket slot should exist");
    let (socket_id, created): (u64, i64) = match &file.lock().handle {
        VfsFileHandle::Socket(handle) => (handle.socket_id(), handle.created()),
        _ => panic!("a registered socket should hold a socket handle"),
    };

    let mut st: ::sysapi::sys_stat::stat = Default::default();
    vfs_fstat(fd, &mut st).expect("fstat socket");
    assert_eq!(
        st.st_mode & file_type::S_IFMT,
        file_type::S_IFSOCK,
        "a socket descriptor must report as a socket"
    );
    assert_eq!(
        st.st_mode & !file_type::S_IFMT,
        file_mode::S_IRWXU | file_mode::S_IRWXG | file_mode::S_IRWXO,
        "a socket must grant every permission, as Linux sockets do"
    );
    assert_eq!(st.st_size, 0, "a socket has no size");
    assert_eq!(st.st_blocks, 0, "a socket has no blocks");
    assert_eq!(st.st_nlink, 1, "a socket has a single link");
    assert_eq!(
        st.st_dev,
        FilesystemDeviceId::SockFs.into(),
        "a socket must be on the sockfs device"
    );
    assert_eq!(st.st_ino, socket_id, "a socket's inode must be its registered identity");
    for (name, time) in [
        ("access", st.st_atim),
        ("modification", st.st_mtim),
        ("status change", st.st_ctim),
    ] {
        assert_eq!(
            (time.tv_sec, time.tv_nsec),
            (created, 0),
            "a socket must report its registration time as its {name} time"
        );
    }

    forget_processes(&[pid]);
}

/// Tests that a socket's identity and timestamps are stable across `vfs_fstat` calls and shared by
/// every descriptor that refers to its open description: descriptors duplicated with `dup` and
/// `dup2`, and descriptors that a child inherits across `fork`.
#[test]
fn fstat_socket_identity_is_shared_by_descriptors() {
    let _guard = FORK_TEST_GUARD.lock();
    let (parent, child): (ProcessIdentifier, ProcessIdentifier) =
        (ProcessIdentifier::from(0x7511), ProcessIdentifier::from(0x7512));
    set_current_process(parent);

    let fd: c_int = vfs_register_socket(2081).expect("register socket");
    let original: StatIdentity = stat_identity(fd);
    assert_eq!(stat_identity(fd), original, "repeated fstat calls on a socket must agree");

    let dup_fd: c_int = vfs_dup(fd).expect("dup socket");
    assert_eq!(
        stat_identity(dup_fd),
        original,
        "a dup'd socket descriptor must share its source's identity and times"
    );
    let dup2_fd: c_int = vfs_dup2(fd, dup_fd + 1).expect("dup2 socket");
    assert_eq!(
        stat_identity(dup2_fd),
        original,
        "a dup2'd socket descriptor must share its source's identity and times"
    );

    vfs_fork_clone(parent, child).expect("fork clone should succeed");
    set_current_process(child);
    assert_eq!(
        stat_identity(fd),
        original,
        "a fork-inherited socket descriptor must share its parent's identity and times"
    );

    forget_processes(&[parent, child]);
}

/// Tests that distinct live sockets report distinct `(st_dev, st_ino)` pairs, and that a socket
/// that reuses both the `networkd` descriptor and the flat descriptor of a closed socket does not
/// inherit the closed socket's identity.
#[test]
fn fstat_distinct_sockets_have_distinct_identities() {
    let _guard = FORK_TEST_GUARD.lock();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x750a);
    set_current_process(pid);

    let first_fd: c_int = vfs_register_socket(2082).expect("register first socket");
    let second_fd: c_int = vfs_register_socket(2083).expect("register second socket");
    let (first, _): StatIdentity = stat_identity(first_fd);
    let (second, _): StatIdentity = stat_identity(second_fd);
    assert_ne!(first, second, "distinct live sockets must report distinct identities");

    // `networkd` may assign a closed socket's descriptor to a later socket, which the lowest-free
    // allocator also places at the closed socket's flat descriptor.
    vfs_close(first_fd).expect("close first socket");
    let reused_fd: c_int = vfs_register_socket(2082).expect("register reusing socket");
    assert_eq!(reused_fd, first_fd, "the new socket should reuse the closed socket's descriptor");
    let (reused, _): StatIdentity = stat_identity(reused_fd);
    assert_ne!(reused, first, "a new socket must not inherit the identity of a closed socket");
    assert_ne!(reused, second, "distinct live sockets must report distinct identities");

    forget_processes(&[pid]);
}
