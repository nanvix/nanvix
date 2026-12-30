// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use crate::{
    fd::{
        set_current_process,
        vfs_close,
        vfs_dup,
        vfs_fcntl,
        vfs_fork_clone,
        vfs_fstat,
        vfs_lseek,
        vfs_open,
        vfs_pread,
        vfs_process_exit,
        vfs_read,
        vfs_umask,
        vfs_write,
    },
    record_lock,
    tests::{
        init_vfs,
        FORK_TEST_GUARD,
    },
};
use ::fat32::Fat32Error;
use ::sys::pm::ProcessIdentifier;
use ::sysapi::{
    fcntl::{
        file_access_mode::O_WRONLY,
        file_control_request::F_GETFD,
        file_descriptor_flags::FD_CLOEXEC,
    },
    sys_stat::{
        file_type::S_IFSHM,
        stat,
    },
    sys_types::c_size_t,
    unistd::file_seek::SEEK_END,
};

/// Memory object that the tests give to the first object that they create.
const MEMORY: u32 = 0x51;

/// Selects process `pid`, and forgets the memory objects that earlier tests released.
fn set_up(pid: ProcessIdentifier) {
    init_vfs();
    set_current_process(pid);
    take_released();
}

/// Forgets the descriptors of processes `pids`.
fn tear_down(pids: &[ProcessIdentifier]) {
    for &pid in pids {
        let _ = vfs_process_exit(pid);
    }
}

/// Returns a function that creates memory object `memory`.
fn create(memory: u32) -> impl FnOnce() -> Result<u32, ErrorCode> {
    move || Ok(memory)
}

/// Fails the test: the object must exist.
fn no_create() -> Result<u32, ErrorCode> {
    panic!("unexpected creation of a memory object");
}

/// Fails the test: the object must not be emptied.
fn no_truncate(_memory: u32) -> Result<(), ErrorCode> {
    panic!("unexpected truncation of a memory object");
}

/// Fails the test: the object must not be resized.
fn no_resize(_memory: u32, _size: u64) -> Result<(), ErrorCode> {
    panic!("unexpected resizing of a memory object");
}

/// Returns the status of descriptor `fd`.
fn fstat(fd: c_int) -> stat {
    let mut status: stat = stat::default();
    vfs_fstat(fd, &mut status).expect("fstat");
    status
}

/// Tests that `shm_open()` creates, reopens, and rejects objects as POSIX specifies.
#[test]
fn open_creates_and_reopens_objects() {
    let _guard = FORK_TEST_GUARD.lock();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x5301);
    set_up(pid);
    vfs_umask(0o022);

    let writer: c_int = open("open", O_RDWR | O_CREAT | O_EXCL, 0o666, create(MEMORY), no_truncate)
        .expect("create object");
    assert_eq!(vfs_fcntl(writer, F_GETFD, 0), Ok(FD_CLOEXEC));
    let status: stat = fstat(writer);
    assert_eq!(status.st_mode, S_IFSHM | 0o644);
    assert_eq!((status.st_size, status.st_nlink), (0, 1));
    let expected: SharedMemoryAccess = SharedMemoryAccess {
        memory: MEMORY,
        writable: true,
    };
    assert_eq!(access(writer), Ok(expected));

    // Reopening the object creates no memory object, and ignores the mode.
    let reader: c_int =
        open("open", O_RDONLY | O_CREAT, 0o600, no_create, no_truncate).expect("reopen object");
    assert_eq!((fstat(reader).st_ino, fstat(reader).st_mode), (status.st_ino, status.st_mode));
    let expected: SharedMemoryAccess = SharedMemoryAccess {
        memory: MEMORY,
        writable: false,
    };
    assert_eq!(access(reader), Ok(expected));

    assert_eq!(
        open("open", O_RDWR | O_CREAT | O_EXCL, 0o600, no_create, no_truncate),
        Err(ErrorCode::EntryExists)
    );
    assert_eq!(open("missing", O_RDWR, 0, no_create, no_truncate), Err(ErrorCode::NoSuchEntry));
    assert_eq!(open("open", O_WRONLY, 0, no_create, no_truncate), Err(ErrorCode::InvalidArgument));
    let full = || Err(ErrorCode::FileTableOVerflow);
    assert_eq!(
        open("full", O_RDWR | O_CREAT, 0o600, full, no_truncate),
        Err(ErrorCode::FileTableOVerflow)
    );
    assert_eq!(open("full", O_RDWR, 0, no_create, no_truncate), Err(ErrorCode::NoSuchEntry));

    // Reads, writes and seeks fail, also at the end of an empty object.
    let unsupported: Result<c_size_t, Fat32Error> = Err(Fat32Error::NotSupported);
    assert_eq!(vfs_read(writer, &mut [0; 1]), unsupported);
    assert_eq!(vfs_pread(writer, &mut [0; 1], 0), unsupported);
    assert_eq!(vfs_write(writer, b"x"), unsupported);
    assert_eq!(vfs_lseek(writer, 0, SEEK_END), Err(Fat32Error::NotSupported));

    let null: c_int = vfs_open("/dev/null", O_RDWR).expect("open null device");
    assert!(is_shared_memory(writer) && !is_shared_memory(null));
    assert_eq!(access(null), Err(ErrorCode::NoSuchDevice));
    assert_eq!(access(-1), Err(ErrorCode::BadFile));

    for fd in [writer, reader, null] {
        vfs_close(fd).expect("close descriptor");
    }
    assert!(take_released().is_empty(), "a linked object was destroyed");
    unlink("open").expect("unlink object");
    assert_eq!(take_released(), [MEMORY]);
    tear_down(&[pid]);
}

/// Tests that `ftruncate()` and `O_TRUNC` resize objects open for writing only.
#[test]
fn truncate_resizes_objects_open_for_writing() {
    let _guard = FORK_TEST_GUARD.lock();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x5302);
    set_up(pid);

    let writer: c_int = open("truncate", O_RDWR | O_CREAT, 0o600, create(MEMORY), no_truncate)
        .expect("create object");
    let reader: c_int =
        open("truncate", O_RDONLY, 0, no_create, no_truncate).expect("reopen object");
    let mut resized: Vec<(u32, u64)> = Vec::new();
    let resize = |memory: u32, size: u64| {
        resized.push((memory, size));
        Ok(())
    };
    truncate(writer, 8192, resize).expect("resize object");
    assert_eq!(resized, [(MEMORY, 8192)]);
    assert_eq!(fstat(reader).st_size, 8192);

    assert_eq!(truncate(reader, 0, no_resize), Err(ErrorCode::InvalidArgument));
    assert_eq!(truncate(writer, -1, no_resize), Err(ErrorCode::InvalidArgument));
    let too_large = |_memory: u32, _size: u64| Err(ErrorCode::FileTooLarge);
    assert_eq!(truncate(writer, 1 << 40, too_large), Err(ErrorCode::FileTooLarge));
    assert_eq!(fstat(writer).st_size, 8192);

    // `O_TRUNC` empties the object only if it is opened for reading and writing.
    let ignored: c_int =
        open("truncate", O_RDONLY | O_TRUNC, 0, no_create, no_truncate).expect("reopen object");
    assert_eq!(fstat(ignored).st_size, 8192);
    let mut emptied: Vec<u32> = Vec::new();
    let empty = |memory: u32| {
        emptied.push(memory);
        Ok(())
    };
    let truncated: c_int =
        open("truncate", O_RDWR | O_TRUNC, 0, no_create, empty).expect("truncate object");
    assert_eq!(emptied, [MEMORY]);
    assert_eq!(fstat(reader).st_size, 0);

    let null: c_int = vfs_open("/dev/null", O_RDWR).expect("open null device");
    assert_eq!(truncate(null, 0, no_resize), Err(ErrorCode::NoSuchDevice));
    for fd in [writer, reader, ignored, truncated, null] {
        vfs_close(fd).expect("close descriptor");
    }
    unlink("truncate").expect("unlink object");
    assert_eq!(take_released(), [MEMORY]);
    tear_down(&[pid]);
}

/// Tests that an object lives until its name is unlinked and its last description is dropped,
/// whatever drops it.
#[test]
fn objects_live_until_unlinked_and_closed() {
    let _guard = FORK_TEST_GUARD.lock();
    let parent: ProcessIdentifier = ProcessIdentifier::from(0x5303);
    let child: ProcessIdentifier = ProcessIdentifier::from(0x5304);
    set_up(parent);

    let fd: c_int = open("lifetime", O_RDWR | O_CREAT, 0o600, create(MEMORY), no_truncate)
        .expect("create object");
    let duplicate: c_int = vfs_dup(fd).expect("duplicate descriptor");
    vfs_fork_clone(parent, child).expect("fork descriptors");
    unlink("lifetime").expect("unlink object");
    assert_eq!(fstat(fd).st_nlink, 0);
    assert_eq!(unlink("lifetime"), Err(ErrorCode::NoSuchEntry));
    assert_eq!(open("lifetime", O_RDWR, 0, no_create, no_truncate), Err(ErrorCode::NoSuchEntry));

    // The name is free for another object.
    let other: c_int =
        open("lifetime", O_RDWR | O_CREAT | O_EXCL, 0o600, create(MEMORY + 1), no_truncate)
            .expect("create another object");
    assert_ne!(fstat(other).st_ino, fstat(fd).st_ino);

    vfs_close(fd).expect("close descriptor");
    vfs_close(duplicate).expect("close duplicate");
    tear_down(&[parent]);
    assert!(take_released().is_empty(), "an object that the child has open was destroyed");
    tear_down(&[child]);
    assert_eq!(take_released(), [MEMORY]);
    unlink("lifetime").expect("unlink another object");
    assert_eq!(take_released(), [MEMORY + 1]);
}

/// Tests that a call that finds no free descriptor changes nothing: it neither creates nor empties
/// an object.
#[test]
fn open_without_free_descriptor_changes_nothing() {
    let _guard = FORK_TEST_GUARD.lock();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x5305);
    set_up(pid);

    let fd: c_int = open("exhausted", O_RDWR | O_CREAT, 0o600, create(MEMORY), no_truncate)
        .expect("create object");
    truncate(fd, 8192, |_memory: u32, _size: u64| Ok(())).expect("resize object");
    let first: c_int = vfs_open("/dev/null", O_RDWR).expect("open null device");
    loop {
        match vfs_open("/dev/null", O_RDWR) {
            Ok(_) => {},
            Err(Fat32Error::TooManyOpenFiles) => break,
            Err(error) => panic!("failed to open null device: {error:?}"),
        }
    }
    let exhausted: Result<c_int, ErrorCode> = Err(ErrorCode::TooManyOpenFiles);
    assert_eq!(open("exhausted", O_RDWR | O_TRUNC, 0, no_create, no_truncate), exhausted);
    assert_eq!(open("other", O_RDWR | O_CREAT, 0o600, no_create, no_truncate), exhausted);
    assert_eq!(fstat(fd).st_size, 8192);

    vfs_close(first).expect("close descriptor");
    assert_eq!(open("other", O_RDWR, 0, no_create, no_truncate), Err(ErrorCode::NoSuchEntry));
    unlink("exhausted").expect("unlink object");
    tear_down(&[pid]);
    assert_eq!(take_released(), [MEMORY]);
}

/// Tests that a withdrawn descriptor leaves the record locks of its process in place, unlike a
/// closed one, and that the object outlives it through the others.
#[test]
fn withdrawn_descriptors_keep_record_locks() {
    let _guard = FORK_TEST_GUARD.lock();
    let pid: ProcessIdentifier = ProcessIdentifier::from(0x5306);
    set_up(pid);
    record_lock::take_closed();

    let fd: c_int = open("withdrawn", O_RDWR | O_CREAT, 0o600, create(MEMORY), no_truncate)
        .expect("create object");
    record_lock::lock_target(fd, None).expect("lock records");
    let lost: c_int = open("withdrawn", O_RDWR, 0, no_create, no_truncate).expect("reopen object");
    unlink("withdrawn").expect("unlink object");
    assert_eq!(withdraw(lost), Ok(()));
    assert_eq!(record_lock::take_closed(), [], "a withdrawn descriptor gave the record locks up");
    assert_eq!(access(lost), Err(ErrorCode::BadFile));
    assert_eq!(withdraw(lost), Err(ErrorCode::BadFile));
    assert!(take_released().is_empty(), "an object that a descriptor has open was destroyed");

    vfs_close(fd).expect("close descriptor");
    assert_eq!(record_lock::take_closed().len(), 1, "a closed descriptor kept the record locks");
    assert_eq!(take_released(), [MEMORY]);
    tear_down(&[pid]);
}
