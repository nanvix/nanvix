// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use crate::{
    fd::{
        set_current_process,
        vfs_alloc_hostfs_with_id,
        vfs_close,
        vfs_dup,
        vfs_fork_clone,
        vfs_mkdir,
        vfs_open,
        vfs_pipe,
        vfs_process_exit,
        vfs_rename,
        vfs_unlink,
        ProcessExitReclaim,
    },
    process::PROCESSES,
    state::{
        create_mount,
        unmount,
        MIN_FAT_SIZE,
    },
    tests::{
        init_vfs,
        FORK_TEST_GUARD,
    },
};
use ::sys::pm::ProcessIdentifier;
use ::sysapi::fcntl::{
    file_access_mode::{
        O_RDONLY,
        O_RDWR,
    },
    file_creation_flags::O_CREAT,
};

/// Creates the mount `mount` for a test that runs as process `pid`, and forgets the descriptions
/// that earlier tests released.
fn set_up(mount: &str, pid: ProcessIdentifier) {
    init_vfs();
    set_current_process(pid);
    create_mount(mount, MIN_FAT_SIZE).expect("create mount");
    take_released();
}

/// Closes `fds`, unmounts `mount`, and forgets process `pid`.
fn tear_down(fds: &[c_int], mount: &str, pid: ProcessIdentifier) {
    for &fd in fds {
        vfs_close(fd).expect("close descriptor");
    }
    unmount(mount).expect("unmount");
    PROCESSES.lock().remove(&pid);
}

/// Opens `path` for reading and writing, creating it if it does not exist.
fn open(path: &str) -> c_int {
    vfs_open(path, O_RDWR | O_CREAT).expect("open file")
}

/// Returns the file that descriptor `fd` refers to.
fn key(fd: c_int) -> FileKey {
    lock_target(fd).expect("lock target").key
}

/// Tests that the descriptions of a file, however they spell its name, share its key, and that a
/// duplicate shares the description of its descriptor.
#[test]
fn descriptions_of_a_file_share_its_key() {
    let _guard = FORK_TEST_GUARD.lock();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x4560);
    set_up("/flock-key", pid);
    let first: c_int = open("/flock-key/file");
    let second: c_int = vfs_open("/flock-key/FILE", O_RDONLY).expect("open in upper case");
    let duplicate: c_int = vfs_dup(first).expect("duplicate descriptor");
    let other: c_int = open("/flock-key/other");
    let target: LockTarget = lock_target(first).expect("lock target");
    let second_target: LockTarget = lock_target(second).expect("lock target");

    assert_eq!(lock_target(duplicate), Ok(target), "a duplicate should share the description");
    assert_eq!(second_target.key, target.key, "the file should have one key");
    assert_ne!(second_target.description, target.description, "an open is a description");
    assert_ne!(key(other), target.key, "another file should have another key");
    tear_down(&[first, second, duplicate, other], "/flock-key", pid);
}

/// Tests that a renamed file, and a file of a renamed directory, keep their keys under their new
/// names, while a file created under an old name gets another key.
#[test]
fn renamed_files_keep_their_keys() {
    let _guard = FORK_TEST_GUARD.lock();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x4561);
    set_up("/flock-rename", pid);
    vfs_mkdir("/flock-rename/dir").expect("create directory");
    let file: c_int = open("/flock-rename/dir/file");
    let directory: c_int = vfs_open("/flock-rename/dir", O_RDONLY).expect("open directory");
    let (file_key, directory_key): (FileKey, FileKey) = (key(file), key(directory));
    vfs_rename("/flock-rename/dir", "/flock-rename/moved").expect("rename directory");
    vfs_rename("/flock-rename/moved/file", "/flock-rename/moved/renamed").expect("rename file");
    let renamed: c_int = vfs_open("/flock-rename/moved/renamed", O_RDONLY).expect("open file");
    let moved: c_int = vfs_open("/flock-rename/moved", O_RDONLY).expect("open directory");
    let created: c_int = open("/flock-rename/dir");

    assert_eq!(key(renamed), file_key, "the renamed file should keep its key");
    assert_eq!(key(moved), directory_key, "the renamed directory should keep its key");
    assert_ne!(key(created), directory_key, "a file created under an old name is another file");
    tear_down(&[file, directory, renamed, moved, created], "/flock-rename", pid);
}

/// Tests that a removed file, and a file that a rename replaced, keep their keys while they are
/// open, and that the files created later under their names get other keys.
#[test]
fn removed_files_lose_their_names() {
    let _guard = FORK_TEST_GUARD.lock();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x4562);
    set_up("/flock-remove", pid);
    let removed: c_int = open("/flock-remove/file");
    let removed_again: c_int = open("/flock-remove/file");
    let replaced: c_int = open("/flock-remove/target");
    let source: c_int = open("/flock-remove/source");
    let (removed_key, replaced_key, source_key): (FileKey, FileKey, FileKey) =
        (key(removed), key(replaced), key(source));
    vfs_unlink("/flock-remove/file").expect("remove file");
    vfs_rename("/flock-remove/source", "/flock-remove/target").expect("replace file");
    let created: c_int = open("/flock-remove/file");
    let target: c_int = vfs_open("/flock-remove/target", O_RDONLY).expect("open target");

    assert_eq!(key(removed_again), removed_key, "an open removed file should keep its key");
    assert_ne!(key(created), removed_key, "a file created under its name is another file");
    assert_eq!(key(target), source_key, "the target should be the renamed source");
    assert_ne!(key(target), replaced_key, "the target should not be the replaced file");
    let fds: [c_int; 6] = [removed, removed_again, replaced, source, created, target];
    tear_down(&fds, "/flock-remove", pid);
}

/// Tests that a file keeps its key when it is renamed to another spelling of its name, which names
/// the same entry.
#[test]
fn renames_between_spellings_keep_the_key() {
    let _guard = FORK_TEST_GUARD.lock();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x4568);
    set_up("/flock-spelling", pid);
    let file: c_int = open("/flock-spelling/Long File Name.txt");
    vfs_rename("/flock-spelling/LONGFI~1.TXT", "/flock-spelling/LONG FILE NAME.TXT")
        .expect("rename to another spelling");
    let again: c_int = open("/flock-spelling/long file name.txt");
    assert_eq!(key(again), key(file), "the file should keep its key");
    tear_down(&[file, again], "/flock-spelling", pid);
}

/// Tests that the short (8.3) names of a file and of its directory, with or without a numeric tail,
/// name the file that their long names name, so that the file keeps its key when it is opened,
/// renamed, or removed by them.
#[test]
fn short_names_name_the_files_of_their_long_names() {
    let _guard = FORK_TEST_GUARD.lock();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x4567);
    set_up("/flock-alias", pid);
    vfs_mkdir("/flock-alias/Long Directory").expect("create directory");
    let file: c_int = open("/flock-alias/Long Directory/Long File Name.txt");
    let alias: c_int =
        vfs_open("/flock-alias/LONGDI~1/LONGFI~1.TXT", O_RDONLY).expect("open by short names");
    let file_key: FileKey = key(file);
    assert_eq!(key(alias), file_key, "the short names should name the file");

    vfs_rename("/flock-alias/LONGDI~1", "/flock-alias/Moved Directory").expect("rename directory");
    let moved: c_int = vfs_open("/flock-alias/Moved Directory/Long File Name.txt", O_RDONLY)
        .expect("open moved file");
    assert_eq!(key(moved), file_key, "the file should keep its key in the renamed directory");

    vfs_unlink("/flock-alias/MOVEDD~1/LONGFI~1.TXT").expect("remove file by short names");
    let created: c_int = open("/flock-alias/Moved Directory/Long File Name.txt");
    assert_ne!(key(created), file_key, "a file created under its name is another file");

    let dotted: c_int = open("/flock-alias/foo.");
    let short: c_int = vfs_open("/flock-alias/FOO", O_RDONLY).expect("open by short name");
    let dotted_key: FileKey = key(dotted);
    assert_eq!(key(short), dotted_key, "a short name without a numeric tail should name the file");
    vfs_unlink("/flock-alias/FOO").expect("remove file by short name");
    let recreated: c_int = open("/flock-alias/foo.");
    assert_ne!(key(recreated), dotted_key, "a file created under its name is another file");
    let fds: [c_int; 7] = [file, alias, moved, created, dotted, short, recreated];
    tear_down(&fds, "/flock-alias", pid);
}
/// Tests that a locked description is reported once it loses its last descriptor, in whatever
/// process, and that a description that was never locked is not.
#[test]
fn released_descriptions_are_reported() {
    let _guard = FORK_TEST_GUARD.lock();
    let (parent, child): (ProcessIdentifier, ProcessIdentifier) =
        (ProcessIdentifier::from(0x4563), ProcessIdentifier::from(0x4564));
    set_up("/flock-release", parent);
    let unlocked: c_int = open("/flock-release/unlocked");
    let fd: c_int = open("/flock-release/file");
    let target: LockTarget = lock_target(fd).expect("lock target");
    let duplicate: c_int = vfs_dup(fd).expect("duplicate descriptor");
    vfs_fork_clone(parent, child).expect("fork");
    vfs_close(fd).expect("close descriptor");
    vfs_close(duplicate).expect("close duplicate");
    vfs_close(unlocked).expect("close unlocked descriptor");
    assert_eq!(take_released(), [], "the child should still have the description");

    let _reclaim: ProcessExitReclaim = vfs_process_exit(child);
    assert_eq!(take_released(), [target], "the description should be released once");
    tear_down(&[], "/flock-release", parent);
}

/// Tests that the files that have no names are known by their devices and inodes: both ends of a
/// pipe are one file, and so are the descriptions of a device.
#[test]
fn unnamed_files_are_known_by_device_and_inode() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x4565);
    set_current_process(pid);
    let (read_end, write_end): (c_int, c_int) = vfs_pipe().expect("create pipe");
    let (other_read_end, other_write_end): (c_int, c_int) = vfs_pipe().expect("create pipe");
    let null: c_int = vfs_open("/dev/null", O_RDWR).expect("open null device");
    let null_again: c_int = vfs_open("/dev/null", O_RDONLY).expect("open null device");

    assert_eq!(key(read_end), key(write_end), "the ends of a pipe should be one file");
    assert_ne!(key(read_end), key(other_read_end), "another pipe should be another file");
    assert_eq!(key(null), key(null_again), "the null device should be one file");
    assert!(matches!(key(null), FileKey::Node(..)), "the device should have no name");
    for fd in [
        read_end,
        write_end,
        other_read_end,
        other_write_end,
        null,
        null_again,
    ] {
        vfs_close(fd).expect("close descriptor");
    }
    PROCESSES.lock().remove(&pid);
}

/// Tests that the files of the host mounts are known by the identifiers that hostfsd reports for
/// them, whatever names opened them, and that a host file that hostfsd could not identify has no
/// key.
#[test]
fn host_files_are_known_by_host_identifier() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x4566);
    set_current_process(pid);
    let open_host = |remote_fd: i32, id: Option<HostFileId>| {
        vfs_alloc_hostfs_with_id(remote_fd, false, None, id, O_RDWR).expect("open host file")
    };
    let id: HostFileId = HostFileId::File { volume: 1, file: 2 };
    let file: c_int = open_host(7, Some(id));
    let alias: c_int = open_host(8, Some(id));
    let other: c_int = open_host(9, Some(HostFileId::File { volume: 2, file: 2 }));
    let unidentified: c_int = open_host(10, None);

    assert_eq!(key(file), FileKey::Host(id), "the file should be known by its identifier");
    assert_eq!(key(alias), key(file), "the descriptions of the file should share its key");
    assert_ne!(key(other), key(file), "a file of another volume should be another file");
    let unknown: Result<LockTarget, Fat32Error> = lock_target(unidentified);
    assert_eq!(unknown, Err(Fat32Error::NotSupported), "an unidentified file should have no key");
    for fd in [file, alias, other, unidentified] {
        vfs_close(fd).expect("close descriptor");
    }
    PROCESSES.lock().remove(&pid);
}
