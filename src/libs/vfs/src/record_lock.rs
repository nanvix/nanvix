// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Record locks of `fcntl()`.
//!
//! A record lock locks a range of bytes of a file for a process. Read locks of different processes
//! coexist, while a write lock conflicts with every lock of another process on its bytes. The locks
//! of a process never conflict with one another: a lock replaces the locks of its process on its
//! range, which it splits at its ends, and merges with the locks of the same kind that its process
//! holds next to it. A process gives its locks on a file up once it closes any of its descriptors of
//! the file, and all of them once it exits; `exec()` keeps them, and the child of `fork()` gets none.
//!
//! The VFS daemon keeps the locks in a [`RecordLockTable`], which knows a file by the key of its
//! `flock()` locks (see [`FileKey`]), and learns from [`take_closed()`] which descriptors the
//! processes that lock records closed, whatever closed them: `close()`, `dup2()`, or `exec()`, but
//! for the descriptors that the C library holds for its own use, which give up no lock (see
//! [`crate::fd::vfs_close_internal()`] and [`crate::fd::vfs_dup_internal()`]).
//! Record locks and `flock()` locks are independent of each other, as on Linux.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    fd::{
        description_access,
        entry_arc,
    },
    flock::{
        file_key,
        FileKey,
        FileLockWaiter,
    },
    parking,
    process::{
        current_pid,
        OpenFile,
        VfsEntry,
        PROCESSES,
    },
};
use ::alloc::{
    collections::{
        BTreeMap,
        BTreeSet,
        VecDeque,
    },
    vec::Vec,
};
use ::core::{
    cmp::Ordering,
    mem,
};
use ::fat32::Fat32Error;
use ::spin::Mutex;
use ::sys::{
    error::ErrorCode,
    pm::{
        ProcessIdentifier,
        ThreadIdentifier,
    },
};
use ::sysapi::{
    ffi::c_int,
    sys_types::off_t,
};

//==================================================================================================
// Constants
//==================================================================================================

/// Offset of the last byte of a range that extends to the end of its file, however far the file
/// grows.
pub const OFFSET_MAX: off_t = off_t::MAX;

/// Maximum number of record locks, over every file.
pub const RECORD_LOCKS_MAX: usize = 1024;

//==================================================================================================
// Structures
//==================================================================================================

/// Kind of a record lock.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecordKind {
    /// Read lock (`F_RDLCK`), which other processes may hold on the same bytes.
    Read,
    /// Write lock (`F_WRLCK`), which conflicts with every lock of another process on its bytes.
    Write,
}

/// Range of the bytes of a file, from its first byte to its last one.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ByteRange {
    /// Offset of the first byte.
    first: off_t,
    /// Offset of the last byte, [`OFFSET_MAX`] if the range extends to the end of its file.
    last: off_t,
}

/// Record lock of a process.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RecordLock {
    /// Process that holds the lock.
    pub owner: ProcessIdentifier,
    /// Kind of the lock.
    pub kind: RecordKind,
    /// Bytes that the lock locks.
    pub range: ByteRange,
}

/// File of a descriptor that locks records, with the offset of its open file description.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RecordTarget {
    /// File that the descriptor refers to.
    pub key: FileKey,
    /// Offset of the open file description of the descriptor.
    pub offset: off_t,
}

/// Descriptor that a process which locks records closed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ClosedDescriptor {
    /// Process that closed the descriptor.
    pub pid: ProcessIdentifier,
    /// Number of the descriptor.
    pub fd: c_int,
    /// File that the descriptor referred to.
    pub key: FileKey,
}

/// Request of `F_SETLKW` that waits for its lock.
struct Waiting {
    /// Thread of the request.
    waiter: FileLockWaiter,
    /// Descriptor through which the request locks its file.
    fd: c_int,
    /// Lock that the request sets.
    lock: RecordLock,
}

/// Record locks of a file.
#[derive(Default)]
struct FileRecords {
    /// Locks of the file, by owner and then by offset.
    locks: Vec<RecordLock>,
    /// Requests that wait for a lock, in arrival order.
    waiters: VecDeque<Waiting>,
}

/// Record locks of `fcntl()`, by file.
///
/// A request sets its lock at once unless the lock conflicts with the lock of another process;
/// otherwise it fails, or it waits unless that would deadlock (see [`RecordLockTable::wait()`]).
/// Each time locks are given up, the caller grants the waiting requests that no longer conflict, in
/// arrival order (see [`RecordLockTable::grant_next()`]), so every request that waits conflicts
/// with a lock.
#[derive(Default)]
pub struct RecordLockTable {
    /// Locks of each file that has locks or waiting requests.
    files: BTreeMap<FileKey, FileRecords>,
    /// Number of the locks of every file.
    count: usize,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl ByteRange {
    /// Returns the range of `len` bytes at offset `start`, as `struct flock` gives it: a positive
    /// length counts the bytes from `start` on, a negative one the bytes before `start`, and zero
    /// extends the range to the end of the file, however far the file grows.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::InvalidArgument`]: The range starts before the start of the file.
    /// - [`ErrorCode::ValueOverflow`]: The range ends past [`OFFSET_MAX`].
    pub fn new(start: off_t, len: off_t) -> Result<Self, ErrorCode> {
        if start < 0 {
            return Err(ErrorCode::InvalidArgument);
        }
        match len.cmp(&0) {
            Ordering::Greater => {
                let last: off_t = start.checked_add(len - 1).ok_or(ErrorCode::ValueOverflow)?;
                Ok(Self { first: start, last })
            },
            Ordering::Equal => Ok(Self {
                first: start,
                last: OFFSET_MAX,
            }),
            Ordering::Less => {
                // Neither `start` nor `first` is negative, so neither difference overflows.
                let first: off_t = start + len;
                if first < 0 {
                    return Err(ErrorCode::InvalidArgument);
                }
                Ok(Self {
                    first,
                    last: start - 1,
                })
            },
        }
    }

    /// Returns the offset of the first byte of the range.
    pub fn start(&self) -> off_t {
        self.first
    }

    /// Returns the number of the bytes of the range as `struct flock` gives it: zero if the range
    /// extends to the end of its file.
    pub fn length(&self) -> off_t {
        if self.last == OFFSET_MAX {
            0
        } else {
            self.last - self.first + 1
        }
    }

    /// Returns whether the range shares a byte with `other`.
    fn overlaps(&self, other: &Self) -> bool {
        self.first <= other.last && other.first <= self.last
    }

    /// Returns whether the range shares a byte with `other` or ends right next to it.
    fn touches(&self, other: &Self) -> bool {
        self.first <= other.last.saturating_add(1) && other.first <= self.last.saturating_add(1)
    }
}

impl RecordLock {
    /// Returns whether the lock conflicts with `other`: whether they belong to different processes,
    /// share a byte, and either is a write lock.
    fn conflicts_with(&self, other: &Self) -> bool {
        self.owner != other.owner
            && self.range.overlaps(&other.range)
            && (self.kind == RecordKind::Write || other.kind == RecordKind::Write)
    }
}

impl FileRecords {
    /// Returns the lock that conflicts with `lock` and starts first, if any.
    fn conflict(&self, lock: &RecordLock) -> Option<&RecordLock> {
        self.locks
            .iter()
            .filter(|held| held.conflicts_with(lock))
            .min_by_key(|held| held.range.first)
    }

    /// Returns the locks of the file once `owner` holds a lock of `kind` on `range`, or none if
    /// `kind` is `None`, instead of the locks that it holds there.
    fn locked(
        &self,
        owner: ProcessIdentifier,
        kind: Option<RecordKind>,
        range: ByteRange,
    ) -> Vec<RecordLock> {
        let mut locks: Vec<RecordLock> = Vec::with_capacity(self.locks.len() + 2);
        let mut merged: ByteRange = range;
        for &held in &self.locks {
            if held.owner != owner {
                locks.push(held);
            } else if Some(held.kind) == kind && held.range.touches(&range) {
                // The locks of a process are disjoint, and those of a kind do not touch, so the
                // locks that the new one absorbs touch no other lock of their kind.
                merged.first = merged.first.min(held.range.first);
                merged.last = merged.last.max(held.range.last);
            } else if held.range.overlaps(&range) {
                // Keep the bytes of the lock on either side of the range.
                if held.range.first < range.first {
                    let left: ByteRange = ByteRange {
                        first: held.range.first,
                        last: range.first - 1,
                    };
                    locks.push(RecordLock {
                        range: left,
                        ..held
                    });
                }
                if held.range.last > range.last {
                    let right: ByteRange = ByteRange {
                        first: range.last + 1,
                        last: held.range.last,
                    };
                    locks.push(RecordLock {
                        range: right,
                        ..held
                    });
                }
            } else {
                locks.push(held);
            }
        }
        if let Some(kind) = kind {
            locks.push(RecordLock {
                owner,
                kind,
                range: merged,
            });
        }
        locks.sort_by_key(|lock| (lock.owner, lock.range.first));
        locks
    }

    /// Returns whether the file has neither locks nor waiting requests.
    fn is_empty(&self) -> bool {
        self.locks.is_empty() && self.waiters.is_empty()
    }
}

impl RecordLockTable {
    /// Creates a table that has no locks.
    pub const fn new() -> Self {
        Self {
            files: BTreeMap::new(),
            count: 0,
        }
    }

    /// Returns the lock of another process on file `key` that conflicts with `lock` and starts
    /// first, if any, which is the lock that `F_GETLK` reports.
    pub fn conflict(&self, key: FileKey, lock: &RecordLock) -> Option<RecordLock> {
        self.files.get(&key)?.conflict(lock).copied()
    }

    /// Sets `lock` on file `key`, instead of the locks that its owner holds on its range. The
    /// caller must then grant the requests that the replaced locks held up (see
    /// [`RecordLockTable::grant_next()`]).
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::TryAgain`]: The lock conflicts with the lock of another process.
    /// - [`ErrorCode::LockNotAvailable`]: The table would hold more than [`RECORD_LOCKS_MAX`] locks.
    ///
    /// The locks of the owner stay as they were if this fails.
    pub fn lock(&mut self, key: FileKey, lock: RecordLock) -> Result<(), ErrorCode> {
        self.set(key, lock.owner, Some(lock.kind), lock.range, |_| true)
    }

    /// Removes the locks of `owner` on `range` of file `key`. The caller must then grant the
    /// requests that the removed locks held up (see [`RecordLockTable::grant_next()`]).
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::LockNotAvailable`]: The range splits a lock in two, and the table would hold
    ///   more than [`RECORD_LOCKS_MAX`] locks. The locks of the owner stay as they were.
    pub fn unlock(
        &mut self,
        key: FileKey,
        owner: ProcessIdentifier,
        range: ByteRange,
    ) -> Result<(), ErrorCode> {
        self.set(key, owner, None, range, |_| true)
    }

    /// Sets a lock of `kind` for `owner` on `range` of file `key`, as [`RecordLockTable::lock()`]
    /// does, or removes the locks of `owner` on `range` if `kind` is `None`, as
    /// [`RecordLockTable::unlock()`] does, and returns the outcome, which `deliver` answers the
    /// thread of the request with first. The table changes no lock if `deliver` returns that the
    /// thread did not get the answer, as no thread would know of the change.
    pub fn set(
        &mut self,
        key: FileKey,
        owner: ProcessIdentifier,
        kind: Option<RecordKind>,
        range: ByteRange,
        deliver: impl FnOnce(Result<(), ErrorCode>) -> bool,
    ) -> Result<(), ErrorCode> {
        if let Some(kind) = kind {
            let lock: RecordLock = RecordLock { owner, kind, range };
            if self.conflict(key, &lock).is_some() {
                deliver(Err(ErrorCode::TryAgain));
                return Err(ErrorCode::TryAgain);
            }
        }
        self.update(key, owner, kind, range, deliver)
    }

    /// Queues the request of `waiter` to set `lock`, whose owner is the process of `waiter`, on file
    /// `key` through descriptor `fd`, until it conflicts with no lock of another process. The
    /// caller must then grant the requests that conflict with no lock (see
    /// [`RecordLockTable::grant_next()`]), which grants this one at once if it conflicts with none.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::Deadlock`]: The lock conflicts with the lock of a process that waits, through
    ///   the locks of other processes or not, for a lock of the owner of the request. As on Linux,
    ///   the threads of a process count as one: the owner waits if any of its threads does.
    /// - [`ErrorCode::LockNotAvailable`]: The lock conflicts with a lock, and the table holds a
    ///   request of the thread of `waiter` with its identifier, or as many requests of the thread as
    ///   it may (see [`parking::admit()`]).
    pub fn wait(
        &mut self,
        key: FileKey,
        lock: RecordLock,
        waiter: FileLockWaiter,
        fd: c_int,
    ) -> Result<(), ErrorCode> {
        // Only a request that waits counts against the bound on the waits of its thread.
        if self.conflict(key, &lock).is_some() {
            if self.deadlocks(key, &lock) {
                return Err(ErrorCode::Deadlock);
            }
            let waiting = self.files.values().flat_map(|file| &file.waiters);
            parking::admit(
                waiting.map(|waiting| {
                    (waiting.waiter.pid, waiting.waiter.tid, waiting.waiter.request_id)
                }),
                waiter.pid,
                waiter.tid,
                waiter.request_id,
            )
            .map_err(|_| ErrorCode::LockNotAvailable)?;
        }
        self.files
            .entry(key)
            .or_default()
            .waiters
            .push_back(Waiting { waiter, fd, lock });
        Ok(())
    }

    /// Withdraws the first request that waits for file `key` and conflicts with no lock, if any,
    /// and returns its thread, which `deliver` answers with the outcome of the request: success, or
    /// [`ErrorCode::LockNotAvailable`] if the table would hold more than [`RECORD_LOCKS_MAX`] locks.
    /// The table sets the lock only if `deliver` returns that the thread got the answer, so that no
    /// lock is set for a thread that is gone, or that terminates before the answer reaches it.
    ///
    /// The caller must call this again until it returns `None`.
    pub fn grant_next(
        &mut self,
        key: FileKey,
        mut deliver: impl FnMut(FileLockWaiter, Result<(), ErrorCode>) -> bool,
    ) -> Option<FileLockWaiter> {
        let file: &mut FileRecords = self.files.get_mut(&key)?;
        let index: usize = file
            .waiters
            .iter()
            .position(|waiting| file.conflict(&waiting.lock).is_none())?;
        let waiting: Waiting = file.waiters.remove(index)?;
        let lock: RecordLock = waiting.lock;
        let answer = |outcome: Result<(), ErrorCode>| deliver(waiting.waiter, outcome);
        // The thread of the request gets the outcome from `deliver`.
        let _outcome: Result<(), ErrorCode> =
            self.update(key, lock.owner, Some(lock.kind), lock.range, answer);
        Some(waiting.waiter)
    }

    /// Withdraws the waiting request of `waiter`, and returns whether it waited.
    pub fn cancel(&mut self, waiter: FileLockWaiter) -> bool {
        let file: Option<FileKey> = self.files.iter_mut().find_map(|(&key, file)| {
            let index: usize = file
                .waiters
                .iter()
                .position(|waiting| waiting.waiter == waiter)?;
            file.waiters.remove(index);
            Some(key)
        });
        if let Some(key) = file {
            self.prune(key);
        }
        file.is_some()
    }

    /// Gives up the locks of process `pid` on file `key`, which the process closed descriptor `fd`
    /// of, and withdraws the requests of the process that wait through that descriptor, whose
    /// threads are returned. The caller must then grant the requests that the locks held up (see
    /// [`RecordLockTable::grant_next()`]).
    pub fn close(
        &mut self,
        pid: ProcessIdentifier,
        fd: c_int,
        key: FileKey,
    ) -> Vec<FileLockWaiter> {
        let mut orphans: Vec<FileLockWaiter> = Vec::new();
        if let Some(file) = self.files.get_mut(&key) {
            let held: usize = file.locks.len();
            file.locks.retain(|lock| lock.owner != pid);
            self.count -= held - file.locks.len();
            file.waiters.retain(|waiting| {
                if waiting.waiter.pid != pid || waiting.fd != fd {
                    return true;
                }
                orphans.push(waiting.waiter);
                false
            });
        }
        self.prune(key);
        orphans
    }

    /// Gives up the locks of process `pid`, which exited, and withdraws its waiting requests.
    /// Returns the files that it held locks on, whose waiting requests the caller must then grant
    /// (see [`RecordLockTable::grant_next()`]).
    pub fn release_pid(&mut self, pid: ProcessIdentifier) -> Vec<FileKey> {
        let mut released: Vec<FileKey> = Vec::new();
        for (&key, file) in self.files.iter_mut() {
            let held: usize = file.locks.len();
            file.locks.retain(|lock| lock.owner != pid);
            if file.locks.len() != held {
                self.count -= held - file.locks.len();
                released.push(key);
            }
            file.waiters.retain(|waiting| waiting.waiter.pid != pid);
        }
        self.files.retain(|_, file| !file.is_empty());
        released
    }

    /// Withdraws the waiting requests of the threads of process `pid`, which `exec()` ended. A
    /// waiting request holds up no other, so this grants nothing.
    pub fn purge_pid(&mut self, pid: ProcessIdentifier) {
        self.drop_waits(|waiter| waiter.pid == pid);
    }

    /// Withdraws the waiting requests of thread `tid` of process `pid`, which terminated.
    pub fn purge_tid(&mut self, pid: ProcessIdentifier, tid: ThreadIdentifier) {
        self.drop_waits(|waiter| waiter.pid == pid && waiter.tid == tid);
    }

    /// Withdraws the waiting requests of the threads that `dropped` selects.
    fn drop_waits(&mut self, dropped: impl Fn(&FileLockWaiter) -> bool) {
        for file in self.files.values_mut() {
            file.waiters.retain(|waiting| !dropped(&waiting.waiter));
        }
        self.files.retain(|_, file| !file.is_empty());
    }

    /// Returns whether a request of the owner of `lock` that waits for it on file `key` would
    /// deadlock: whether a process that holds a lock which `lock` conflicts with waits for the
    /// owner, through the processes whose locks hold up its own requests.
    fn deadlocks(&self, key: FileKey, lock: &RecordLock) -> bool {
        let blockers = |file: &FileRecords, lock: &RecordLock| -> Vec<ProcessIdentifier> {
            let conflicts = file.locks.iter().filter(|held| held.conflicts_with(lock));
            conflicts.map(|held| held.owner).collect()
        };
        let mut owners: Vec<ProcessIdentifier> = match self.files.get(&key) {
            Some(file) => blockers(file, lock),
            None => return false,
        };
        let mut visited: BTreeSet<ProcessIdentifier> = BTreeSet::new();
        while let Some(owner) = owners.pop() {
            if owner == lock.owner {
                return true;
            }
            if !visited.insert(owner) {
                continue;
            }
            for file in self.files.values() {
                for waiting in file
                    .waiters
                    .iter()
                    .filter(|waiting| waiting.lock.owner == owner)
                {
                    owners.extend(blockers(file, &waiting.lock));
                }
            }
        }
        false
    }

    /// Replaces the locks of `owner` on `range` of file `key` with a lock of `kind`, or with none
    /// if `kind` is `None`, if `deliver` answers the thread of the request with the outcome, which
    /// this returns.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::LockNotAvailable`]: The table would hold more than [`RECORD_LOCKS_MAX`] locks.
    fn update(
        &mut self,
        key: FileKey,
        owner: ProcessIdentifier,
        kind: Option<RecordKind>,
        range: ByteRange,
        deliver: impl FnOnce(Result<(), ErrorCode>) -> bool,
    ) -> Result<(), ErrorCode> {
        let file: &mut FileRecords = self.files.entry(key).or_default();
        let locks: Vec<RecordLock> = file.locked(owner, kind, range);
        let count: usize = self.count - file.locks.len() + locks.len();
        let outcome: Result<(), ErrorCode> = if count > RECORD_LOCKS_MAX {
            Err(ErrorCode::LockNotAvailable)
        } else {
            Ok(())
        };
        if deliver(outcome) && outcome.is_ok() {
            file.locks = locks;
            self.count = count;
        }
        self.prune(key);
        outcome
    }

    /// Drops the record of file `key` if it has neither locks nor waiting requests.
    fn prune(&mut self, key: FileKey) {
        if self.files.get(&key).is_some_and(FileRecords::is_empty) {
            self.files.remove(&key);
        }
    }
}

//==================================================================================================
// Global Variables
//==================================================================================================

/// Descriptors that the processes which lock records closed, in that order.
///
/// It is the innermost lock of the crate: it is only taken to move descriptors in or out.
static CLOSED: Mutex<Vec<ClosedDescriptor>> = Mutex::new(Vec::new());

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Returns the file of descriptor `fd` of the current process, with the offset of its open file
/// description, which must permit the locks of `kind`, if any. From then on, the descriptors that
/// the process closes are reported by [`take_closed()`].
///
/// # Errors
///
/// - [`Fat32Error::InvalidFd`]: The process has no descriptor `fd`, or its description does not
///   permit reads and `kind` is a read lock, or writes and `kind` is a write lock.
/// - [`Fat32Error::NotSupported`]: The descriptor refers to a file that has no key (see
///   [`crate::flock::lock_target()`]).
pub fn lock_target(fd: c_int, kind: Option<RecordKind>) -> Result<RecordTarget, Fat32Error> {
    let file: OpenFile = entry_arc(fd)?;
    let target: RecordTarget = {
        let entry: ::spin::MutexGuard<'_, VfsEntry> = file.lock();
        let (readable, writable): (bool, bool) = description_access(&entry);
        let permitted: bool = match kind {
            Some(RecordKind::Read) => readable,
            Some(RecordKind::Write) => writable,
            None => true,
        };
        if !permitted {
            return Err(Fat32Error::InvalidFd);
        }
        RecordTarget {
            key: file_key(&entry)?,
            offset: entry.virtual_pos,
        }
    };
    if let Some(state) = PROCESSES.lock().get_mut(&current_pid()) {
        state.record_locks = true;
    }
    Ok(target)
}

/// Returns the descriptors that the processes which lock records closed since the last call, in
/// that order.
pub fn take_closed() -> Vec<ClosedDescriptor> {
    mem::take(&mut *CLOSED.lock())
}

/// Records that process `pid`, which locks records, closed descriptor `fd` of the open file
/// description `file`, if the description refers to a file that has a key.
pub(crate) fn closed(pid: ProcessIdentifier, fd: c_int, file: &OpenFile) {
    let key: Result<FileKey, Fat32Error> = file_key(&file.lock());
    if let Ok(key) = key {
        CLOSED.lock().push(ClosedDescriptor { pid, fd, key });
    }
}

//==================================================================================================
// Tests
//==================================================================================================

#[cfg(test)]
mod tests;
