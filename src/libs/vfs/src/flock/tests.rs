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
    parking::PARKED_PER_THREAD_MAX,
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

/// Tests that the directories of devfs are distinct files, known by the inodes that `fstat()`
/// reports, so that a lock of `/dev` does not lock `/dev/pts`.
#[test]
fn devfs_directories_are_distinct_files() {
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x4569);
    set_current_process(pid);
    let dev: c_int = vfs_open("/dev", O_RDONLY).expect("open /dev");
    let pts: c_int = vfs_open("/dev/pts", O_RDONLY).expect("open /dev/pts");
    let pts_again: c_int = vfs_open("/dev//pts/.", O_RDONLY).expect("open /dev/pts again");

    assert_ne!(key(dev), key(pts), "/dev and /dev/pts should be two files");
    assert_eq!(key(pts), key(pts_again), "/dev/pts should be one file");
    let mut table: FileLockTable = FileLockTable::new();
    let dev_target: LockTarget = lock_target(dev).expect("lock target");
    let pts_target: LockTarget = lock_target(pts).expect("lock target");
    assert_eq!(lock(&mut table, dev_target, LockKind::Exclusive, None), Ok(true));
    let pts_lock: Result<bool, ErrorCode> = lock(&mut table, pts_target, LockKind::Exclusive, None);
    assert_eq!(pts_lock, Ok(true), "a lock of /dev should not hold up a lock of /dev/pts");
    table.unlock(dev_target);
    table.unlock(pts_target);
    for fd in [dev, pts, pts_again] {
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

/// Locks the file of `target` as [`FileLockTable::lock()`] does, and returns whether the
/// description holds the lock.
fn lock(
    table: &mut FileLockTable,
    target: LockTarget,
    kind: LockKind,
    waiter: Option<FileLockWaiter>,
) -> Result<bool, ErrorCode> {
    table
        .lock(target, kind, waiter)
        .map(|grant| grant.is_some())
}

/// Grants the next request that waits for file `file`, and returns its thread and its lock target.
fn next(table: &mut FileLockTable, file: u64) -> Option<(FileLockWaiter, LockTarget)> {
    let (waiter, grant): (FileLockWaiter, Grant) = table.grant_next(FileKey::Named(file))?;
    Some((waiter, grant.target))
}

/// Returns the lock target of description `description` of file `file`.
fn target(file: u64, description: u64) -> LockTarget {
    LockTarget {
        key: FileKey::Named(file),
        description,
    }
}

/// Returns the waiter of request 1 of thread `tid` of process `pid`.
fn waiter(pid: i32, tid: i32) -> FileLockWaiter {
    FileLockWaiter {
        pid: ProcessIdentifier::from(pid),
        tid: ThreadIdentifier::from(tid),
        request_id: RequestIdentifier::from_raw(1),
    }
}

/// Tests that shared locks of a file coexist, that an exclusive lock conflicts with the locks of
/// other descriptions, and that a description may lock its file again.
#[test]
fn shared_locks_coexist_and_exclusive_locks_conflict() {
    let mut table: FileLockTable = FileLockTable::new();
    assert_eq!(lock(&mut table, target(1, 1), LockKind::Shared, None), Ok(true));
    assert_eq!(lock(&mut table, target(1, 2), LockKind::Shared, None), Ok(true));
    assert_eq!(lock(&mut table, target(1, 2), LockKind::Shared, None), Ok(true), "a lock again");
    let exclusive: Result<bool, ErrorCode> =
        lock(&mut table, target(1, 3), LockKind::Exclusive, None);
    assert_eq!(exclusive, Err(ErrorCode::TryAgain), "the shared locks should hold it up");
    assert_eq!(lock(&mut table, target(2, 3), LockKind::Exclusive, None), Ok(true), "another file");
    let shared: Result<bool, ErrorCode> = lock(&mut table, target(2, 4), LockKind::Shared, None);
    assert_eq!(shared, Err(ErrorCode::TryAgain), "the exclusive lock should hold it up");
}

/// Tests that the requests that wait for a file are granted in arrival order once they conflict
/// with no lock, and that a waiting request holds up no request that does not conflict with it.
#[test]
fn waiting_requests_are_granted_in_arrival_order() {
    let mut table: FileLockTable = FileLockTable::new();
    assert_eq!(lock(&mut table, target(1, 1), LockKind::Exclusive, None), Ok(true));
    assert_eq!(lock(&mut table, target(1, 2), LockKind::Shared, Some(waiter(2, 2))), Ok(false));
    assert_eq!(lock(&mut table, target(1, 3), LockKind::Exclusive, Some(waiter(3, 3))), Ok(false));
    assert_eq!(lock(&mut table, target(1, 4), LockKind::Shared, Some(waiter(4, 4))), Ok(false));
    assert_eq!(next(&mut table, 1), None, "the exclusive lock holds them up");

    table.unlock(target(1, 1));
    assert_eq!(next(&mut table, 1), Some((waiter(2, 2), target(1, 2))));
    assert_eq!(next(&mut table, 1), Some((waiter(4, 4), target(1, 4))));
    assert_eq!(next(&mut table, 1), None, "the shared locks hold it up");
    let shared: Result<bool, ErrorCode> = lock(&mut table, target(1, 5), LockKind::Shared, None);
    assert_eq!(shared, Ok(true), "a waiting request should hold up no other");

    for description in [2, 4, 5] {
        table.unlock(target(1, description));
    }
    assert_eq!(next(&mut table, 1), Some((waiter(3, 3), target(1, 3))));
}

/// Tests that a request for the other kind of lock gives the lock of its description up first,
/// even if it then fails or waits.
#[test]
fn conversions_give_the_lock_up_first() {
    let mut table: FileLockTable = FileLockTable::new();
    assert_eq!(lock(&mut table, target(1, 1), LockKind::Shared, None), Ok(true));
    assert_eq!(
        lock(&mut table, target(1, 1), LockKind::Exclusive, None),
        Ok(true),
        "a lone upgrade"
    );
    assert_eq!(lock(&mut table, target(1, 1), LockKind::Shared, None), Ok(true), "a downgrade");
    assert_eq!(lock(&mut table, target(1, 2), LockKind::Shared, None), Ok(true));

    let upgrade: Result<bool, ErrorCode> =
        lock(&mut table, target(1, 1), LockKind::Exclusive, None);
    assert_eq!(upgrade, Err(ErrorCode::TryAgain), "the other shared lock should hold it up");
    table.unlock(target(1, 2));
    let exclusive: Result<bool, ErrorCode> =
        lock(&mut table, target(1, 3), LockKind::Exclusive, None);
    assert_eq!(exclusive, Ok(true), "the failed upgrade should have given the lock up");

    assert_eq!(lock(&mut table, target(1, 2), LockKind::Shared, Some(waiter(2, 2))), Ok(false));
    let downgrade: Result<bool, ErrorCode> =
        lock(&mut table, target(1, 3), LockKind::Shared, Some(waiter(3, 3)));
    assert_eq!(downgrade, Ok(true), "a downgrade should not wait");
    assert_eq!(next(&mut table, 1), Some((waiter(2, 2), target(1, 2))));
}

/// Tests that the requests that wait convert the locks that other requests of their descriptions
/// got meanwhile, when that lets one of them get its lock, and only then.
#[test]
fn waiting_requests_convert_the_locks_of_their_descriptions() {
    let mut table: FileLockTable = FileLockTable::new();
    assert_eq!(lock(&mut table, target(1, 1), LockKind::Exclusive, None), Ok(true));
    assert_eq!(lock(&mut table, target(1, 2), LockKind::Exclusive, Some(waiter(2, 2))), Ok(false));
    assert_eq!(lock(&mut table, target(1, 3), LockKind::Exclusive, Some(waiter(3, 3))), Ok(false));
    assert_eq!(lock(&mut table, target(1, 1), LockKind::Shared, None), Ok(true), "a downgrade");
    // Other requests of the descriptions that wait get shared locks.
    assert_eq!(lock(&mut table, target(1, 2), LockKind::Shared, None), Ok(true));
    assert_eq!(lock(&mut table, target(1, 3), LockKind::Shared, None), Ok(true));
    assert_eq!(next(&mut table, 1), None, "a lock of another description holds them up");
    let exclusive: Result<bool, ErrorCode> =
        lock(&mut table, target(1, 4), LockKind::Exclusive, None);
    assert_eq!(exclusive, Err(ErrorCode::TryAgain), "the shared locks should stay");

    table.unlock(target(1, 1));
    assert_eq!(next(&mut table, 1), Some((waiter(2, 2), target(1, 2))), "the first converts");
    assert_eq!(next(&mut table, 1), None, "the exclusive lock holds the second up");
}

/// Tests that a request does not get its lock before an earlier one that only a lock of its own
/// description holds up: the later request converts that lock instead.
#[test]
fn conversions_keep_the_arrival_order() {
    let mut table: FileLockTable = FileLockTable::new();
    assert_eq!(lock(&mut table, target(1, 1), LockKind::Exclusive, None), Ok(true));
    assert_eq!(lock(&mut table, target(1, 2), LockKind::Exclusive, Some(waiter(2, 2))), Ok(false));
    assert_eq!(lock(&mut table, target(1, 3), LockKind::Exclusive, Some(waiter(3, 3))), Ok(false));
    assert_eq!(lock(&mut table, target(1, 1), LockKind::Shared, None), Ok(true), "a downgrade");
    // Another request of the description of the later waiting request gets a shared lock.
    assert_eq!(lock(&mut table, target(1, 3), LockKind::Shared, None), Ok(true));

    table.unlock(target(1, 1));
    let first: Option<(FileLockWaiter, LockTarget)> = next(&mut table, 1);
    assert_eq!(first, Some((waiter(2, 2), target(1, 2))), "the earlier request should go first");
    assert_eq!(next(&mut table, 1), None, "the exclusive lock holds the later one up");
}
/// Tests that a request, shared or exclusive, that only the conversion of an exclusive lock admits
/// is granted after the shared request that converts it, so that taking that grant back restores the
/// exclusive lock.
#[test]
fn conversions_are_granted_before_the_requests_that_they_admit() {
    for kind in [LockKind::Shared, LockKind::Exclusive] {
        let mut table: FileLockTable = FileLockTable::new();
        assert_eq!(lock(&mut table, target(1, 1), LockKind::Exclusive, None), Ok(true));
        let first: Option<FileLockWaiter> = Some(waiter(2, 2));
        assert_eq!(lock(&mut table, target(1, 2), LockKind::Exclusive, first), Ok(false));
        assert_eq!(lock(&mut table, target(1, 3), kind, Some(waiter(3, 3))), Ok(false));
        // Another thread of the first waiting description waits for a shared lock.
        assert_eq!(lock(&mut table, target(1, 2), LockKind::Shared, Some(waiter(4, 4))), Ok(false));

        table.unlock(target(1, 1));
        assert_eq!(next(&mut table, 1), Some((waiter(2, 2), target(1, 2))), "the exclusive lock");
        let (converting, grant): (FileLockWaiter, Grant) =
            table.grant_next(FileKey::Named(1)).expect("the conversion");
        assert_eq!(converting, waiter(4, 4), "the conversion should go before {kind:?}");
        // The thread of the conversion is gone.
        table.revert(grant);
        assert_eq!(next(&mut table, 1), None, "the exclusive lock should hold {kind:?} up");
        let shared: Result<bool, ErrorCode> =
            lock(&mut table, target(1, 5), LockKind::Shared, None);
        assert_eq!(shared, Err(ErrorCode::TryAgain), "the exclusive lock should be back");
    }
}
/// Tests that a request that no longer waits converts nothing: the lock that its description got
/// meanwhile holds the other requests up as is.
#[test]
fn withdrawn_requests_convert_nothing() {
    let mut table: FileLockTable = FileLockTable::new();
    assert_eq!(lock(&mut table, target(1, 1), LockKind::Exclusive, None), Ok(true));
    assert_eq!(lock(&mut table, target(1, 2), LockKind::Exclusive, Some(waiter(2, 2))), Ok(false));
    assert_eq!(lock(&mut table, target(1, 3), LockKind::Exclusive, Some(waiter(3, 3))), Ok(false));
    assert_eq!(lock(&mut table, target(1, 1), LockKind::Shared, None), Ok(true), "a downgrade");
    assert_eq!(lock(&mut table, target(1, 2), LockKind::Shared, None), Ok(true));
    table.purge_tid(ProcessIdentifier::from(2), ThreadIdentifier::from(2));

    table.unlock(target(1, 1));
    assert_eq!(next(&mut table, 1), None, "the shared lock should hold the other request up");
}
/// Tests that a cancellation withdraws exactly the waiting request that it targets.
#[test]
fn cancellations_withdraw_waiting_requests() {
    let mut table: FileLockTable = FileLockTable::new();
    assert_eq!(lock(&mut table, target(1, 1), LockKind::Exclusive, None), Ok(true));
    assert_eq!(lock(&mut table, target(1, 2), LockKind::Exclusive, Some(waiter(2, 2))), Ok(false));
    assert_eq!(lock(&mut table, target(1, 3), LockKind::Exclusive, Some(waiter(3, 3))), Ok(false));
    assert!(table.cancel(waiter(2, 2)), "the request should wait");
    assert!(!table.cancel(waiter(2, 2)), "the request should be gone");
    table.unlock(target(1, 1));
    assert_eq!(next(&mut table, 1), Some((waiter(3, 3), target(1, 3))));
}

/// Tests that a description that lost its last descriptor gives its lock up and fails its waiting
/// requests.
#[test]
fn released_descriptions_give_locks_and_waits_up() {
    let mut table: FileLockTable = FileLockTable::new();
    assert_eq!(lock(&mut table, target(1, 1), LockKind::Exclusive, None), Ok(true));
    assert_eq!(lock(&mut table, target(1, 2), LockKind::Shared, Some(waiter(2, 2))), Ok(false));
    assert_eq!(lock(&mut table, target(1, 3), LockKind::Shared, Some(waiter(3, 3))), Ok(false));
    assert_eq!(table.release(target(1, 2)), [waiter(2, 2)], "its request should fail");
    assert_eq!(table.release(target(1, 1)), [], "it waited for nothing");
    assert_eq!(next(&mut table, 1), Some((waiter(3, 3), target(1, 3))));
}

/// Tests that the requests of a terminated thread or of a process that `exec()` or exit ended stop
/// waiting, and that those of the other threads stay.
#[test]
fn purges_drop_the_waits_of_threads_and_processes() {
    let mut table: FileLockTable = FileLockTable::new();
    assert_eq!(lock(&mut table, target(1, 1), LockKind::Exclusive, None), Ok(true));
    for (description, pid, tid) in [(2, 2, 2), (3, 2, 3), (4, 4, 4)] {
        let waiting: Result<bool, ErrorCode> =
            lock(&mut table, target(1, description), LockKind::Shared, Some(waiter(pid, tid)));
        assert_eq!(waiting, Ok(false), "the request should wait");
    }
    table.purge_tid(ProcessIdentifier::from(2), ThreadIdentifier::from(2));
    assert!(!table.cancel(waiter(2, 2)), "the thread should no longer wait");
    assert_eq!(lock(&mut table, target(1, 2), LockKind::Shared, Some(waiter(2, 2))), Ok(false));
    table.purge_pid(ProcessIdentifier::from(2));
    assert!(!table.cancel(waiter(2, 2)) && !table.cancel(waiter(2, 3)), "the process stops");
    assert!(table.cancel(waiter(4, 4)), "another process should still wait");
}

/// Tests that a thread may not wait twice with one request, nor with more requests than the C
/// library keeps active.
#[test]
fn waits_of_a_thread_are_bounded_and_distinct() {
    let mut table: FileLockTable = FileLockTable::new();
    assert_eq!(lock(&mut table, target(1, 0), LockKind::Exclusive, None), Ok(true));
    assert_eq!(lock(&mut table, target(1, 1), LockKind::Shared, Some(waiter(2, 2))), Ok(false));
    let duplicate: Result<bool, ErrorCode> =
        lock(&mut table, target(1, 2), LockKind::Shared, Some(waiter(2, 2)));
    assert_eq!(duplicate, Err(ErrorCode::LockNotAvailable), "one request should wait once");
    for (index, description) in (2..).take(PARKED_PER_THREAD_MAX - 1).enumerate() {
        let request_id: RequestIdentifier = RequestIdentifier::from_raw(index as u32 + 2);
        let waiter: FileLockWaiter = FileLockWaiter {
            request_id,
            ..waiter(2, 2)
        };
        let waiting: Result<bool, ErrorCode> =
            lock(&mut table, target(1, description), LockKind::Shared, Some(waiter));
        assert_eq!(waiting, Ok(false), "the thread may wait up to the bound");
    }
    let request_id: RequestIdentifier = RequestIdentifier::from_raw(99);
    let excess: Result<bool, ErrorCode> = lock(
        &mut table,
        target(1, 99),
        LockKind::Shared,
        Some(FileLockWaiter {
            request_id,
            ..waiter(2, 2)
        }),
    );
    assert_eq!(excess, Err(ErrorCode::LockNotAvailable), "the thread may not exceed the bound");
}

/// Tests that taking back a lock that the thread of a request did not get restores the lock that
/// another request of the description got, instead of giving the lock up.
#[test]
fn reverted_grants_keep_the_locks_of_other_requests() {
    let mut table: FileLockTable = FileLockTable::new();
    assert_eq!(lock(&mut table, target(1, 1), LockKind::Exclusive, None), Ok(true));
    // Two threads wait for shared locks with one description.
    let first: Result<bool, ErrorCode> =
        lock(&mut table, target(1, 2), LockKind::Shared, Some(waiter(2, 2)));
    let second: Result<bool, ErrorCode> =
        lock(&mut table, target(1, 2), LockKind::Shared, Some(waiter(2, 3)));
    assert_eq!((first, second), (Ok(false), Ok(false)), "both requests should wait");
    table.unlock(target(1, 1));
    let (_, first): (FileLockWaiter, Grant) = table
        .grant_next(FileKey::Named(1))
        .expect("the first request should get the lock");
    let (_, second): (FileLockWaiter, Grant) = table
        .grant_next(FileKey::Named(1))
        .expect("the second request should get the lock");
    table.revert(second);
    let exclusive: Result<bool, ErrorCode> =
        lock(&mut table, target(1, 3), LockKind::Exclusive, None);
    assert_eq!(exclusive, Err(ErrorCode::TryAgain), "the first request should keep its lock");
    table.revert(first);
    let exclusive: Result<bool, ErrorCode> =
        lock(&mut table, target(1, 3), LockKind::Exclusive, None);
    assert_eq!(exclusive, Ok(true), "taking both locks back should give the lock up");
}
