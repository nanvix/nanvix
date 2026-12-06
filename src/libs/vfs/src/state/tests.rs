// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use crate::{
    filesystem::{
        self,
        File,
        VfsResolvedPath,
    },
    path::AnchoredPath,
    tests::{
        init_vfs,
        FORK_TEST_GUARD,
    },
};
use ::spin::MutexGuard;
use ::std::{
    sync::{
        atomic::{
            AtomicBool,
            AtomicUsize,
            Ordering,
        },
        Arc,
        Barrier,
    },
    thread::{
        self,
        JoinHandle,
    },
    time::Duration,
};
use ::sysapi::fcntl::atflags::AT_FDCWD;

// -- Open and unmount race tests ---------------------------------------------

/// Mount that is unmounted while a file is opened from it.
const RACE_MOUNT: &str = "/unmount-race";

/// File that is opened from [`RACE_MOUNT`] while the mount is unmounted.
const RACE_FILE: &str = "/unmount-race/unmount-race.txt";

/// Number of times that the open and the unmount race.
const RACE_ROUNDS: usize = 32;

/// Time for which the VFS lock stays held once both racing threads are about to take it.
const RACE_START_DELAY: Duration = Duration::from_millis(1);

/// Tests that a file cannot be opened from a mount while the mount is being unmounted.
///
/// An open of a file and an unmount of its mount race for the VFS lock: both start while the test
/// holds the lock, so both wait for it, and either one may take it first. They must not both
/// succeed. Either the file is counted as open before the unmount checks that the mount has no open
/// files, and the unmount fails, or the mount is removed before the file is opened, and the open
/// fails. The race is run several times, so that both orders are likely to occur.
#[test]
fn open_and_unmount_of_a_mount_never_both_succeed() {
    // Adding and removing mounts clears the caches of the mount table, which other tests inspect.
    let _guard = FORK_TEST_GUARD.lock();
    init_vfs();
    for round in 0..RACE_ROUNDS {
        race_open_against_unmount(round);
    }
}

/// Runs one round of [`open_and_unmount_of_a_mount_never_both_succeed()`].
fn race_open_against_unmount(round: usize) {
    create_mount(RACE_MOUNT, MIN_FAT_SIZE).expect("create mount");
    let created: File = filesystem::open(&resolve(RACE_FILE), false, true, true, false, false)
        .expect("create file");
    drop(created);

    // Resolve the path up front, so that the open only takes the VFS lock to open the file.
    let path: VfsResolvedPath = resolve(RACE_FILE);
    let ready: Arc<AtomicUsize> = Arc::new(AtomicUsize::new(0));
    let unmounted: Arc<AtomicBool> = Arc::new(AtomicBool::new(false));
    let finished: Arc<Barrier> = Arc::new(Barrier::new(2));

    let lock: MutexGuard<'_, _> = VFS_STATE.lock();
    let opener: JoinHandle<Result<(), Fat32Error>> = thread::spawn({
        let ready: Arc<AtomicUsize> = Arc::clone(&ready);
        let unmounted: Arc<AtomicBool> = Arc::clone(&unmounted);
        let finished: Arc<Barrier> = Arc::clone(&finished);
        move || {
            ready.fetch_add(1, Ordering::SeqCst);
            let file: Result<File, Fat32Error> =
                filesystem::open(&path, true, false, false, false, false);
            // Keep the file open until the unmount is over.
            finished.wait();
            let file: File = file?;
            if unmounted.load(Ordering::SeqCst) {
                // The filesystem of the file is gone, so closing the file would access freed memory.
                ::core::mem::forget(file);
            }
            Ok(())
        }
    });
    let unmounter: JoinHandle<Result<(), Fat32Error>> = thread::spawn({
        let ready: Arc<AtomicUsize> = Arc::clone(&ready);
        let unmounted: Arc<AtomicBool> = Arc::clone(&unmounted);
        let finished: Arc<Barrier> = Arc::clone(&finished);
        move || {
            ready.fetch_add(1, Ordering::SeqCst);
            let result: Result<(), Fat32Error> = unmount(RACE_MOUNT);
            unmounted.store(result.is_ok(), Ordering::SeqCst);
            finished.wait();
            result
        }
    });

    // Release the lock once both threads have had the time to reach it.
    while ready.load(Ordering::SeqCst) < 2 {
        thread::yield_now();
    }
    thread::sleep(RACE_START_DELAY);
    drop(lock);

    let opened: Result<(), Fat32Error> = opener.join().expect("join opener");
    let unmounted: Result<(), Fat32Error> = unmounter.join().expect("join unmounter");
    match (opened, unmounted) {
        // The file was counted as open first, so the mount could not be unmounted.
        (Ok(()), Err(Fat32Error::FileLocked)) => {
            unmount(RACE_MOUNT).expect("unmount once the file is closed");
        },
        // The mount was removed first, so the file could not be opened.
        (Err(Fat32Error::NotFound), Ok(())) => {},
        (Ok(()), Ok(())) => {
            panic!("round {round}: {RACE_MOUNT} was unmounted while {RACE_FILE} was being opened")
        },
        outcome => panic!("round {round}: unexpected outcome of the race: {outcome:?}"),
    }
}

/// Resolves an absolute path.
fn resolve(path: &str) -> VfsResolvedPath {
    let path: AnchoredPath = AnchoredPath::new(AT_FDCWD, String::from(path)).expect("anchor path");
    VfsResolvedPath::new(path).expect("resolve path")
}
