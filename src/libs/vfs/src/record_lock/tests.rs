// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use crate::{
    fd::{
        set_current_process,
        vfs_close,
        vfs_dup,
        vfs_dup2,
        vfs_dup_internal,
        vfs_exec_cloexec,
        vfs_fork_clone,
        vfs_lseek,
        vfs_open,
        vfs_process_exit,
        vfs_set_fd_flags,
        FdFlags,
        ProcessExitReclaim,
    },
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
use ::sys::ipc::RequestIdentifier;
use ::sysapi::{
    fcntl::{
        file_access_mode::{
            O_RDONLY,
            O_RDWR,
        },
        file_creation_flags::O_CREAT,
        file_descriptor_flags::FD_CLOEXEC,
    },
    unistd::file_seek::SEEK_SET,
};

/// Returns the key of file `file`.
fn file(file: u64) -> FileKey {
    FileKey::Named(file)
}

/// Returns the range of `len` bytes at offset `start`, as `struct flock` gives it.
fn range(start: off_t, len: off_t) -> ByteRange {
    ByteRange::new(start, len).expect("valid range")
}

/// Returns the lock of `kind` that process `owner` holds on `len` bytes at offset `start`.
fn lock(owner: i32, kind: RecordKind, start: off_t, len: off_t) -> RecordLock {
    RecordLock {
        owner: ProcessIdentifier::from(owner),
        kind,
        range: range(start, len),
    }
}

/// Returns the waiter of request `request` of thread `tid` of process `pid`.
fn waiter(pid: i32, tid: i32, request: u32) -> FileLockWaiter {
    FileLockWaiter {
        pid: ProcessIdentifier::from(pid),
        tid: ThreadIdentifier::from(tid),
        request_id: RequestIdentifier::from_raw(request),
    }
}

/// Returns the locks that the table holds on file `key`.
fn locks(table: &RecordLockTable, key: FileKey) -> Vec<RecordLock> {
    table
        .files
        .get(&key)
        .map(|file| file.locks.clone())
        .unwrap_or_default()
}

/// Grants the next request that waits for file `key`, whose thread gets its answer, and returns
/// its thread and its outcome.
fn next(
    table: &mut RecordLockTable,
    key: FileKey,
) -> Option<(FileLockWaiter, Result<(), ErrorCode>)> {
    let mut answer: Option<(FileLockWaiter, Result<(), ErrorCode>)> = None;
    table.grant_next(key, |thread, outcome| {
        answer = Some((thread, outcome));
        true
    })?;
    answer
}

/// Tests that ranges count their bytes as `struct flock` does, and that a range that starts before
/// the start of the file, or ends past the last offset, is invalid.
#[test]
fn ranges_count_bytes_as_struct_flock_does() {
    assert_eq!((range(10, 5).start(), range(10, 5).length()), (10, 5));
    assert_eq!((range(10, 0).start(), range(10, 0).length()), (10, 0), "to the end of the file");
    assert_eq!((range(10, -5).start(), range(10, -5).length()), (5, 5), "the bytes before");
    assert_eq!(range(0, OFFSET_MAX).length(), OFFSET_MAX);
    assert_eq!(ByteRange::new(-1, 1), Err(ErrorCode::InvalidArgument));
    assert_eq!(ByteRange::new(3, -4), Err(ErrorCode::InvalidArgument));
    assert_eq!(ByteRange::new(OFFSET_MAX, 2), Err(ErrorCode::ValueOverflow));
}

/// Tests that read locks of different processes coexist, that a write lock conflicts with every
/// lock of another process on its bytes, and that the locks of a process do not conflict.
#[test]
fn write_locks_conflict_with_the_locks_of_other_processes() {
    let mut table: RecordLockTable = RecordLockTable::new();
    assert_eq!(table.lock(file(1), lock(1, RecordKind::Read, 0, 10)), Ok(()));
    assert_eq!(table.lock(file(1), lock(2, RecordKind::Read, 5, 10)), Ok(()));
    let write: Result<(), ErrorCode> = table.lock(file(1), lock(3, RecordKind::Write, 9, 1));
    assert_eq!(write, Err(ErrorCode::TryAgain), "the read locks should hold it up");
    assert_eq!(table.lock(file(1), lock(3, RecordKind::Write, 15, 0)), Ok(()), "other bytes");
    assert_eq!(table.lock(file(2), lock(3, RecordKind::Write, 0, 0)), Ok(()), "another file");
    assert_eq!(table.lock(file(1), lock(1, RecordKind::Write, 0, 5)), Ok(()), "its own read lock");
    let read: Result<(), ErrorCode> = table.lock(file(1), lock(2, RecordKind::Read, 0, 1));
    assert_eq!(read, Err(ErrorCode::TryAgain), "the write lock should hold it up");
    assert_eq!(locks(&table, file(1)).len(), 4);
}

/// Tests that the lock that `F_GETLK` reports is the conflicting lock of another process that
/// starts first.
#[test]
fn the_first_conflicting_lock_is_reported() {
    let mut table: RecordLockTable = RecordLockTable::new();
    assert_eq!(table.lock(file(1), lock(1, RecordKind::Write, 20, 10)), Ok(()));
    assert_eq!(table.lock(file(1), lock(2, RecordKind::Read, 5, 5)), Ok(()));

    let write: Option<RecordLock> = table.conflict(file(1), &lock(3, RecordKind::Write, 0, 0));
    assert_eq!(write, Some(lock(2, RecordKind::Read, 5, 5)));
    let read: Option<RecordLock> = table.conflict(file(1), &lock(3, RecordKind::Read, 0, 0));
    assert_eq!(read, Some(lock(1, RecordKind::Write, 20, 10)), "read locks should coexist");
    let own: Option<RecordLock> = table.conflict(file(1), &lock(1, RecordKind::Write, 20, 10));
    assert_eq!(own, None, "the locks of a process should not conflict");
    assert_eq!(table.conflict(file(2), &lock(3, RecordKind::Write, 0, 0)), None);
}

/// Tests that a lock replaces the locks of its process on its range, splitting them at its ends,
/// and merges with the locks of the same kind that it touches.
#[test]
fn locks_split_and_merge() {
    let mut table: RecordLockTable = RecordLockTable::new();
    let owner: ProcessIdentifier = ProcessIdentifier::from(1);
    assert_eq!(table.lock(file(1), lock(1, RecordKind::Write, 0, 100)), Ok(()));
    assert_eq!(table.unlock(file(1), owner, range(10, 10)), Ok(()));
    assert_eq!(table.lock(file(1), lock(1, RecordKind::Read, 50, 10)), Ok(()));
    let split: [RecordLock; 4] = [
        lock(1, RecordKind::Write, 0, 10),
        lock(1, RecordKind::Write, 20, 30),
        lock(1, RecordKind::Read, 50, 10),
        lock(1, RecordKind::Write, 60, 40),
    ];
    assert_eq!(locks(&table, file(1)), split);

    assert_eq!(table.lock(file(1), lock(1, RecordKind::Write, 10, 10)), Ok(()));
    let merged: [RecordLock; 3] = [
        lock(1, RecordKind::Write, 0, 50),
        lock(1, RecordKind::Read, 50, 10),
        lock(1, RecordKind::Write, 60, 40),
    ];
    assert_eq!(locks(&table, file(1)), merged, "touching locks of a kind should merge");
    assert_eq!(table.lock(file(1), lock(1, RecordKind::Write, 50, 10)), Ok(()));
    assert_eq!(locks(&table, file(1)), [lock(1, RecordKind::Write, 0, 100)]);
    assert_eq!(table.count, 1);
    assert_eq!(table.unlock(file(1), owner, range(0, 0)), Ok(()));
    assert!(table.files.is_empty(), "a file without locks should be forgotten");
    assert_eq!(table.count, 0);
}

/// Tests that the table holds at most `RECORD_LOCKS_MAX` locks, even to split a lock in two, and
/// that a request that fails changes no lock.
#[test]
fn the_table_holds_a_bounded_number_of_locks() {
    let mut table: RecordLockTable = RecordLockTable::new();
    let owner: ProcessIdentifier = ProcessIdentifier::from(2);
    // Locks of single bytes that do not touch do not merge.
    for byte in (0..).step_by(2).take(RECORD_LOCKS_MAX - 1) {
        assert_eq!(table.lock(file(1), lock(1, RecordKind::Write, byte, 1)), Ok(()));
    }
    assert_eq!(table.lock(file(2), lock(2, RecordKind::Write, 0, 100)), Ok(()));
    let extra: Result<(), ErrorCode> = table.lock(file(3), lock(3, RecordKind::Read, 0, 0));
    assert_eq!(extra, Err(ErrorCode::LockNotAvailable));
    let split: Result<(), ErrorCode> = table.unlock(file(2), owner, range(50, 1));
    assert_eq!(split, Err(ErrorCode::LockNotAvailable), "a split adds a lock");
    assert_eq!(locks(&table, file(2)), [lock(2, RecordKind::Write, 0, 100)]);
    assert!(!table.files.contains_key(&file(3)), "a failed request should leave no record");
    assert_eq!(table.unlock(file(2), owner, range(0, 50)), Ok(()), "a shrink adds no lock");
    assert_eq!(table.count, RECORD_LOCKS_MAX);
}

/// Tests that the requests that wait are granted in arrival order once they conflict with no lock,
/// and that a request that waits holds up no other.
#[test]
fn waiting_requests_are_granted_in_arrival_order() {
    let mut table: RecordLockTable = RecordLockTable::new();
    assert_eq!(table.lock(file(1), lock(1, RecordKind::Write, 0, 10)), Ok(()));
    let requests: [(FileLockWaiter, RecordLock); 3] = [
        (waiter(2, 2, 1), lock(2, RecordKind::Write, 0, 5)),
        (waiter(3, 3, 1), lock(3, RecordKind::Read, 5, 5)),
        (waiter(4, 4, 1), lock(4, RecordKind::Read, 0, 10)),
    ];
    for (thread, request) in requests {
        assert_eq!(table.wait(file(1), request, thread, 3), Ok(()));
    }
    assert_eq!(next(&mut table, file(1)), None, "the write lock should hold them up");

    let first: ProcessIdentifier = ProcessIdentifier::from(1);
    assert_eq!(table.unlock(file(1), first, range(0, 0)), Ok(()));
    assert_eq!(next(&mut table, file(1)), Some((waiter(2, 2, 1), Ok(()))));
    assert_eq!(next(&mut table, file(1)), Some((waiter(3, 3, 1), Ok(()))));
    assert_eq!(next(&mut table, file(1)), None, "the new write lock should hold it up");
    let second: ProcessIdentifier = ProcessIdentifier::from(2);
    assert_eq!(table.unlock(file(1), second, range(0, 0)), Ok(()));
    assert_eq!(next(&mut table, file(1)), Some((waiter(4, 4, 1), Ok(()))));
    let granted: [RecordLock; 2] = [
        lock(3, RecordKind::Read, 5, 5),
        lock(4, RecordKind::Read, 0, 10),
    ];
    assert_eq!(locks(&table, file(1)), granted);
}

/// Tests that the lock of a request whose thread does not get its answer is not set, and that the
/// next request is granted instead, and that a request that conflicts with no lock does not wait.
#[test]
fn requests_of_threads_that_are_gone_are_withdrawn() {
    let mut table: RecordLockTable = RecordLockTable::new();
    assert_eq!(table.lock(file(1), lock(1, RecordKind::Write, 0, 0)), Ok(()));
    assert_eq!(table.wait(file(1), lock(2, RecordKind::Write, 0, 0), waiter(2, 2, 1), 3), Ok(()));
    assert_eq!(table.wait(file(1), lock(3, RecordKind::Write, 0, 0), waiter(3, 3, 1), 3), Ok(()));
    let owner: ProcessIdentifier = ProcessIdentifier::from(1);
    assert_eq!(table.unlock(file(1), owner, range(0, 0)), Ok(()));
    let gone: Option<FileLockWaiter> = table.grant_next(file(1), |_, _| false);
    assert_eq!(gone, Some(waiter(2, 2, 1)), "the first request should be withdrawn");
    assert!(locks(&table, file(1)).is_empty(), "a thread without an answer should get no lock");
    assert_eq!(next(&mut table, file(1)), Some((waiter(3, 3, 1), Ok(()))));
    assert_eq!(locks(&table, file(1)), [lock(3, RecordKind::Write, 0, 0)]);
    assert_eq!(next(&mut table, file(1)), None);

    let free: RecordLock = lock(4, RecordKind::Write, 0, 0);
    assert_eq!(table.wait(file(2), free, waiter(4, 4, 1), 3), Ok(()));
    assert_eq!(next(&mut table, file(2)), Some((waiter(4, 4, 1), Ok(()))), "granted at once");
    assert_eq!(locks(&table, file(2)), [free]);
}

/// Tests that a request that never waits changes the locks only if its thread gets the answer.
#[test]
fn locks_change_only_once_the_thread_gets_the_answer() {
    let mut table: RecordLockTable = RecordLockTable::new();
    let [owner, other]: [ProcessIdentifier; 2] = [1, 2].map(ProcessIdentifier::from);
    let write: Option<RecordKind> = Some(RecordKind::Write);
    assert_eq!(table.set(file(1), owner, write, range(0, 0), |_| false), Ok(()));
    assert!(locks(&table, file(1)).is_empty(), "a thread without the answer should get no lock");
    assert_eq!(table.lock(file(1), lock(1, RecordKind::Write, 0, 0)), Ok(()));
    assert_eq!(table.set(file(1), owner, None, range(0, 0), |_| false), Ok(()));
    assert_eq!(locks(&table, file(1)), [lock(1, RecordKind::Write, 0, 0)], "nor lose its lock");
    let mut answer: Option<Result<(), ErrorCode>> = None;
    let outcome: Result<(), ErrorCode> = table.set(file(1), other, write, range(0, 0), |outcome| {
        answer = Some(outcome);
        true
    });
    assert_eq!((outcome, answer), (Err(ErrorCode::TryAgain), Some(Err(ErrorCode::TryAgain))));
}

/// Tests that a request that would wait for a process which waits for the owner of the request,
/// directly or through other processes, fails, and that one that would not waits.
#[test]
fn deadlocks_are_detected() {
    let mut table: RecordLockTable = RecordLockTable::new();
    for owner in 1..=3 {
        let held: RecordLock = lock(owner, RecordKind::Write, 0, 1);
        assert_eq!(table.lock(file(owner.unsigned_abs().into()), held), Ok(()));
    }
    // Process 1 waits for process 2, which waits for process 3.
    assert_eq!(table.wait(file(2), lock(1, RecordKind::Read, 0, 1), waiter(1, 1, 1), 3), Ok(()));
    assert_eq!(table.wait(file(3), lock(2, RecordKind::Read, 0, 1), waiter(2, 2, 1), 3), Ok(()));

    let cycle: Result<(), ErrorCode> =
        table.wait(file(1), lock(3, RecordKind::Write, 0, 1), waiter(3, 3, 1), 3);
    assert_eq!(cycle, Err(ErrorCode::Deadlock), "process 3 would wait for itself");
    let direct: Result<(), ErrorCode> =
        table.wait(file(1), lock(2, RecordKind::Write, 0, 1), waiter(2, 4, 1), 3);
    assert_eq!(direct, Err(ErrorCode::Deadlock), "process 2 would wait for itself");
    let chain: Result<(), ErrorCode> =
        table.wait(file(1), lock(4, RecordKind::Write, 0, 1), waiter(4, 5, 1), 3);
    assert_eq!(chain, Ok(()), "process 4 waits for no process that waits for it");
}

/// Tests that a request may be cancelled, and that `exec()` and thread termination withdraw the
/// requests that their threads left.
#[test]
fn waiting_requests_may_be_withdrawn() {
    let mut table: RecordLockTable = RecordLockTable::new();
    assert_eq!(table.lock(file(1), lock(1, RecordKind::Write, 0, 0)), Ok(()));
    for (tid, request) in [(2, 1), (2, 2), (3, 1)] {
        let thread: FileLockWaiter = waiter(2, tid, request);
        assert_eq!(table.wait(file(1), lock(2, RecordKind::Read, 0, 1), thread, 3), Ok(()));
    }
    let duplicate: Result<(), ErrorCode> =
        table.wait(file(1), lock(2, RecordKind::Read, 0, 1), waiter(2, 3, 1), 3);
    assert_eq!(duplicate, Err(ErrorCode::LockNotAvailable), "a request waits once");

    assert!(table.cancel(waiter(2, 2, 1)));
    assert!(!table.cancel(waiter(2, 2, 1)), "the request should be gone");
    table.purge_tid(ProcessIdentifier::from(2), ThreadIdentifier::from(2));
    assert!(!table.cancel(waiter(2, 2, 2)), "thread termination should withdraw it");
    table.purge_pid(ProcessIdentifier::from(2));
    assert!(!table.cancel(waiter(2, 3, 1)), "exec() should withdraw it");
    assert_eq!(locks(&table, file(1)), [lock(1, RecordKind::Write, 0, 0)], "locks should stay");
}

/// Tests that closing a descriptor of a file gives up every lock of its process on the file, and
/// withdraws the requests of the process that wait through that descriptor only.
#[test]
fn closing_a_descriptor_releases_the_locks_of_its_process() {
    let mut table: RecordLockTable = RecordLockTable::new();
    let owner: ProcessIdentifier = ProcessIdentifier::from(1);
    assert_eq!(table.lock(file(1), lock(1, RecordKind::Write, 0, 10)), Ok(()));
    assert_eq!(table.lock(file(1), lock(1, RecordKind::Read, 20, 10)), Ok(()));
    assert_eq!(table.lock(file(2), lock(1, RecordKind::Write, 0, 0)), Ok(()));
    assert_eq!(table.lock(file(1), lock(2, RecordKind::Write, 40, 10)), Ok(()));
    let request: RecordLock = lock(1, RecordKind::Write, 40, 1);
    assert_eq!(table.wait(file(1), request, waiter(1, 2, 1), 4), Ok(()));
    assert_eq!(table.wait(file(1), request, waiter(1, 3, 1), 5), Ok(()));

    assert_eq!(table.close(owner, 4, file(1)), [waiter(1, 2, 1)]);
    assert_eq!(locks(&table, file(1)), [lock(2, RecordKind::Write, 40, 10)]);
    assert_eq!(locks(&table, file(2)), [lock(1, RecordKind::Write, 0, 0)], "another file");
    assert_eq!(table.count, 2);
    assert!(table.cancel(waiter(1, 3, 1)), "a request through another descriptor should wait");
}

/// Tests that a process that exits gives up its locks on every file, and its waiting requests.
#[test]
fn exit_releases_every_lock_of_the_process() {
    let mut table: RecordLockTable = RecordLockTable::new();
    let owner: ProcessIdentifier = ProcessIdentifier::from(1);
    assert_eq!(table.lock(file(1), lock(1, RecordKind::Write, 0, 0)), Ok(()));
    assert_eq!(table.lock(file(2), lock(1, RecordKind::Read, 0, 1)), Ok(()));
    assert_eq!(table.lock(file(3), lock(2, RecordKind::Write, 0, 0)), Ok(()));
    assert_eq!(table.wait(file(3), lock(1, RecordKind::Read, 0, 1), waiter(1, 1, 1), 3), Ok(()));

    assert_eq!(table.release_pid(owner), [file(1), file(2)]);
    assert_eq!(table.count, 1);
    assert!(!table.cancel(waiter(1, 1, 1)), "the request should be withdrawn");
    assert_eq!(table.files.len(), 1, "only the file of process 2 should have locks");
}

/// Tests that a lock target names the file of its descriptor and the offset of its description,
/// that it checks the access mode of the description, and that the descriptors that a process
/// closes are reported once it locks records, whatever closes them, but not those of its children.
#[test]
fn closed_descriptors_of_locking_processes_are_reported() {
    let _guard = FORK_TEST_GUARD.lock();
    let (parent, child): (ProcessIdentifier, ProcessIdentifier) =
        (ProcessIdentifier::from(0x3779), ProcessIdentifier::from(0x377a));
    init_vfs();
    set_current_process(parent);
    create_mount("/record-lock", MIN_FAT_SIZE).expect("create mount");
    take_closed();
    let fd: c_int = vfs_open("/record-lock/file", O_RDWR | O_CREAT).expect("open file");
    let reader: c_int = vfs_open("/record-lock/file", O_RDONLY).expect("open file");
    let early: c_int = vfs_dup(fd).expect("duplicate descriptor");
    vfs_close(early).expect("close descriptor");
    assert_eq!(take_closed(), [], "the process does not lock records yet");

    assert_eq!(vfs_lseek(fd, 7, SEEK_SET), Ok(7));
    let target: RecordTarget = lock_target(fd, Some(RecordKind::Write)).expect("lock target");
    assert_eq!(target.offset, 7, "the target should have the offset of its description");
    let write: Result<RecordTarget, Fat32Error> = lock_target(reader, Some(RecordKind::Write));
    assert_eq!(write, Err(Fat32Error::InvalidFd), "a read-only description");
    assert_eq!(lock_target(reader, Some(RecordKind::Read)).map(|read| read.key), Ok(target.key));

    let duplicate: c_int = vfs_dup(fd).expect("duplicate descriptor");
    let replaced: c_int = vfs_dup(fd).expect("duplicate descriptor");
    let mut flags: FdFlags = FdFlags::default();
    flags.set_close_on_exec(true);
    vfs_set_fd_flags(reader, flags).expect("set close-on-exec");
    vfs_fork_clone(parent, child).expect("fork");
    vfs_close(duplicate).expect("close descriptor");
    vfs_dup2(fd, replaced).expect("replace descriptor");
    let _reclaim: ProcessExitReclaim = vfs_exec_cloexec(parent);
    let closed = |fd: c_int| ClosedDescriptor {
        pid: parent,
        fd,
        key: target.key,
    };
    assert_eq!(take_closed(), [closed(duplicate), closed(replaced), closed(reader)]);

    set_current_process(child);
    vfs_close(fd).expect("close descriptor of the child");
    assert_eq!(take_closed(), [], "the child does not lock records");
    let _reclaim: ProcessExitReclaim = vfs_process_exit(child);
    set_current_process(parent);
    for fd in [fd, replaced] {
        vfs_close(fd).expect("close descriptor");
    }
    take_closed();
    unmount("/record-lock").expect("unmount");
    PROCESSES.lock().remove(&parent);
}

/// Tests that the internal descriptors of the C library are not reported, whether they close or
/// `exec()` closes them, as the program closes no descriptor of their file.
#[test]
fn internal_descriptors_are_not_reported() {
    let _guard = FORK_TEST_GUARD.lock();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x377b);
    init_vfs();
    set_current_process(pid);
    create_mount("/record-lock-internal", MIN_FAT_SIZE).expect("create mount");
    take_closed();
    let fd: c_int = vfs_open("/record-lock-internal/file", O_RDWR | O_CREAT).expect("open file");
    let key: FileKey = lock_target(fd, Some(RecordKind::Write))
        .expect("lock target")
        .key;
    let flags: FdFlags = FdFlags::try_from_bits(FD_CLOEXEC).expect("valid flags");
    let closed: c_int = vfs_dup_internal(fd, flags).expect("internal duplicate");
    vfs_dup_internal(fd, flags).expect("internal duplicate");
    vfs_close(closed).expect("close an internal descriptor");
    let _reclaim: ProcessExitReclaim = vfs_exec_cloexec(pid);
    assert_eq!(take_closed(), [], "internal descriptors should not be reported");
    vfs_close(fd).expect("close descriptor");
    assert_eq!(take_closed(), [ClosedDescriptor { pid, fd, key }], "a descriptor of the program");
    unmount("/record-lock-internal").expect("unmount");
    PROCESSES.lock().remove(&pid);
}
