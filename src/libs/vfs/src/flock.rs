// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Files, owners, and table of the `flock()` locks.
//!
//! A `flock()` lock belongs to an open file description: the descriptors that `dup()` and `fork()`
//! make share it, and it lasts until the description releases it, or until the description loses
//! its last descriptor. The VFS daemon keeps the locks in a [`FileLockTable`]. It names the file
//! that a descriptor refers to, and the description of the descriptor, by the [`LockTarget`] of the
//! descriptor, and it learns from [`take_released()`] which locked descriptions lost their last
//! descriptor, whatever dropped it: `close()`, `dup2()`, `exec()`, or process exit.
//!
//! A named file is known by its identity (see [`crate::identity`]), a file of the host mounts by the
//! identifier that hostfsd reports for it as it opens it, and any other file by the device and inode
//! numbers that `fstat()` reports for it. The record locks of `fcntl()` know their files by the same
//! keys (see [`crate::record_lock`]).

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    descriptor::{
        ConsoleStream,
        TerminalDevice,
        VfsFileHandle,
    },
    devfs::{
        self,
        DevicePath,
    },
    fd::entry_arc,
    identifiers::{
        pts_inode,
        ConsoleInodeId,
        DevFsInodeId,
        FilesystemDeviceId,
    },
    parking,
    path::AnchoredPath,
    process::{
        OpenFile,
        VfsEntry,
    },
    pty::PtySide,
};
use ::alloc::{
    collections::{
        BTreeMap,
        VecDeque,
    },
    string::String,
    vec::Vec,
};
use ::core::{
    mem,
    sync::atomic::{
        AtomicU64,
        Ordering,
    },
};
use ::fat32::Fat32Error;
use ::hostfs_api::HostFileId;
use ::spin::Mutex;
use ::sys::{
    error::ErrorCode,
    ipc::RequestIdentifier,
    pm::{
        ProcessIdentifier,
        ThreadIdentifier,
    },
};
use ::sysapi::{
    fcntl::atflags::AT_FDCWD,
    ffi::c_int,
    sys_types::{
        dev_t,
        ino_t,
    },
};

//==================================================================================================
// Structures
//==================================================================================================

/// File that a lock applies to.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum FileKey {
    /// A named file, by its identity.
    Named(u64),
    /// A file of the host mounts, by the identifier that hostfsd reports for it.
    Host(HostFileId),
    /// Any other file, by the device and inode numbers that `fstat()` reports for it.
    Node(dev_t, ino_t),
}

/// Open file description that the `flock()` locks know, with the file that it refers to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LockTarget {
    /// File that the description refers to.
    pub key: FileKey,
    /// Identifier of the description, which no other description has had.
    pub description: u64,
}

/// Kind of a `flock()` lock.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LockKind {
    /// Shared lock (`LOCK_SH`), which other descriptions may hold along with it.
    Shared,
    /// Exclusive lock (`LOCK_EX`), which no other description may hold along with it.
    Exclusive,
}

/// Lock that the table granted to a request, which the caller takes back with
/// [`FileLockTable::revert()`] if the thread of the request is gone.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Grant {
    /// Lock target of the request.
    pub target: LockTarget,
    /// Kind of the lock that the description held before, if any, which another request of the
    /// description may have got.
    previous: Option<LockKind>,
}

/// Thread whose `flock()` waits for a lock.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FileLockWaiter {
    /// Process of the thread.
    pub pid: ProcessIdentifier,
    /// Waiting thread.
    pub tid: ThreadIdentifier,
    /// Identifier of the waiting request.
    pub request_id: RequestIdentifier,
}

/// Request that waits for a lock.
struct Waiting {
    /// Thread of the request.
    waiter: FileLockWaiter,
    /// Description that requests the lock.
    description: u64,
    /// Kind of the lock.
    kind: LockKind,
}

/// Number of the requests of a description that wait, by kind.
#[derive(Clone, Copy, Default, Eq, PartialEq)]
struct WaitingKinds {
    /// Number of the requests that wait for a shared lock.
    shared: usize,
    /// Number of the requests that wait for an exclusive lock.
    exclusive: usize,
}

/// Locks of a file.
#[derive(Default)]
struct FileLocks {
    /// Kind of the lock that each description holds.
    holders: BTreeMap<u64, LockKind>,
    /// Requests that wait for a lock, in arrival order.
    waiters: VecDeque<Waiting>,
    /// Number of the requests that wait, by description.
    waiting: BTreeMap<u64, WaitingKinds>,
}

/// Locks of `flock()`, by file.
///
/// A description holds at most one lock on its file, shared or exclusive. A request is granted at
/// once unless it conflicts with the lock of another description, whatever requests wait, as on
/// Linux; otherwise it waits, or fails for `LOCK_NB`. A request for the other kind of lock than the
/// one that its description holds gives that lock up first, so a waiting request may get the file
/// in between, as on Linux. Each time a lock is given up, the caller grants the waiting requests
/// that no longer conflict, in arrival order (see [`FileLockTable::grant_next()`]), so every
/// request that waits conflicts with a lock.
#[derive(Default)]
pub struct FileLockTable {
    /// Locks of each file that has locks or waiting requests.
    files: BTreeMap<FileKey, FileLocks>,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl WaitingKinds {
    /// Returns the number of the requests that wait for a lock of `kind`.
    fn of(&mut self, kind: LockKind) -> &mut usize {
        match kind {
            LockKind::Shared => &mut self.shared,
            LockKind::Exclusive => &mut self.exclusive,
        }
    }
}

impl FileLocks {
    /// Queues `waiting` behind the requests that wait.
    fn push(&mut self, waiting: Waiting) {
        *self
            .waiting
            .entry(waiting.description)
            .or_default()
            .of(waiting.kind) += 1;
        self.waiters.push_back(waiting);
    }

    /// Withdraws the waiting request at `index`, if any, and returns it.
    fn take(&mut self, index: usize) -> Option<Waiting> {
        let waiting: Waiting = self.waiters.remove(index)?;
        if let Some(kinds) = self.waiting.get_mut(&waiting.description) {
            let count: &mut usize = kinds.of(waiting.kind);
            *count = count.saturating_sub(1);
            if *kinds == WaitingKinds::default() {
                self.waiting.remove(&waiting.description);
            }
        }
        Some(waiting)
    }

    /// Withdraws the waiting requests that `keep` does not select.
    fn retain(&mut self, keep: impl FnMut(&Waiting) -> bool) {
        self.waiters.retain(keep);
        self.waiting.clear();
        for waiting in &self.waiters {
            *self
                .waiting
                .entry(waiting.description)
                .or_default()
                .of(waiting.kind) += 1;
        }
    }

    /// Returns whether a request of description `holder` waits for the other kind of lock than
    /// `held`, the one that the description holds, which the request converts.
    fn converts(&self, holder: u64, held: LockKind) -> bool {
        self.waiting.get(&holder).is_some_and(|kinds| match held {
            LockKind::Shared => kinds.exclusive > 0,
            LockKind::Exclusive => kinds.shared > 0,
        })
    }

    /// Returns whether a lock of `kind` for `description` conflicts with the lock of another
    /// description.
    fn conflicts(&self, description: u64, kind: LockKind) -> bool {
        self.conflicts_with(description, kind, |_, _| false)
    }

    /// Returns whether the request `waiting` conflicts with no lock, once the descriptions of
    /// `converted` give their locks up.
    fn admits(&self, waiting: &Waiting, converted: &BTreeMap<u64, LockKind>) -> bool {
        let converts = |holder: u64, _: LockKind| converted.contains_key(&holder);
        !self.conflicts_with(waiting.description, waiting.kind, converts)
    }

    /// Returns whether a lock of `kind` for `description` conflicts with the lock of another
    /// description that `ignored` does not select, by description and lock.
    fn conflicts_with(
        &self,
        description: u64,
        kind: LockKind,
        ignored: impl Fn(u64, LockKind) -> bool,
    ) -> bool {
        // An exclusive lock is the only lock of its file, so a shared lock conflicts with no lock
        // of a file that has several.
        if kind == LockKind::Shared && self.holders.len() > 1 {
            return false;
        }
        self.holders.iter().any(|(&holder, &held)| {
            holder != description
                && !ignored(holder, held)
                && (kind == LockKind::Exclusive || held == LockKind::Exclusive)
        })
    }

    /// Returns the position of the waiting request to grant next, if any, with the locks that the
    /// requests that wait convert for it, by description, if it needs them (see
    /// [`FileLockTable::grant_next()`]).
    fn next_grant(&self) -> Option<(usize, BTreeMap<u64, LockKind>)> {
        let unconverted: BTreeMap<u64, LockKind> = BTreeMap::new();
        let first: Option<usize> = self
            .waiters
            .iter()
            .position(|waiting| self.admits(waiting, &unconverted));
        // The first request that may get its lock as is goes next, unless an earlier one may once
        // the requests that wait convert the locks of their descriptions.
        let blocked: usize = first.unwrap_or(self.waiters.len());
        let converts = |holder: u64, held: LockKind| self.converts(holder, held);
        if !self
            .waiters
            .iter()
            .take(blocked)
            .any(|waiting| !self.conflicts_with(waiting.description, waiting.kind, converts))
        {
            return first.map(|index| (index, unconverted));
        }
        // The lock of the other kind that each description that waits holds, by description.
        let converted: BTreeMap<u64, LockKind> = self
            .holders
            .iter()
            .filter(|&(&holder, &held)| self.converts(holder, held))
            .map(|(&holder, &held)| (holder, held))
            .collect();
        // That request needs them, as it comes before the first one that may get its lock as is.
        let index: usize = self
            .waiters
            .iter()
            .position(|waiting| self.admits(waiting, &converted))?;
        // The shared request that converts the exclusive lock of its description, which may get
        // its lock as is, goes first, if any.
        let converting: Option<usize> = self.waiters.iter().position(|waiting| {
            waiting.kind == LockKind::Shared
                && converted.get(&waiting.description) == Some(&LockKind::Exclusive)
                && self.admits(waiting, &unconverted)
        });
        Some(match converting {
            Some(converting) => (converting, unconverted),
            None => (index, converted),
        })
    }

    /// Returns whether the file has neither locks nor waiting requests.
    fn is_empty(&self) -> bool {
        self.holders.is_empty() && self.waiters.is_empty()
    }
}

impl FileLockTable {
    /// Creates a table that has no locks.
    pub const fn new() -> Self {
        Self {
            files: BTreeMap::new(),
        }
    }

    /// Locks the file of `target` for its description with a lock of `kind`, which replaces the
    /// lock that the description holds, if any. Returns the grant of the lock if the description
    /// holds it, or `None` if `waiter` waits for it. The caller must then grant the requests that a
    /// replaced lock held up (see [`FileLockTable::grant_next()`]).
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::TryAgain`]: The lock conflicts with the lock of another description, and
    ///   there is no `waiter`.
    /// - [`ErrorCode::LockNotAvailable`]: The lock conflicts with the lock of another description,
    ///   and the table holds a request of the thread of `waiter` with its identifier, or as many
    ///   requests of the thread as it may (see [`parking::admit()`]).
    ///
    /// The description holds no lock on the file if this fails.
    pub fn lock(
        &mut self,
        target: LockTarget,
        kind: LockKind,
        waiter: Option<FileLockWaiter>,
    ) -> Result<Option<Grant>, ErrorCode> {
        let file: &mut FileLocks = self.files.entry(target.key).or_default();
        let previous: Option<LockKind> = file.holders.remove(&target.description);
        if previous == Some(kind) || !file.conflicts(target.description, kind) {
            file.holders.insert(target.description, kind);
            return Ok(Some(Grant { target, previous }));
        }
        // Only a request that waits counts against the bound on the waits of its thread.
        let admitted: Result<FileLockWaiter, ErrorCode> = match waiter {
            Some(waiter) => self.admit(waiter).map(|()| waiter),
            None => Err(ErrorCode::TryAgain),
        };
        let waiter: FileLockWaiter = match admitted {
            Ok(waiter) => waiter,
            Err(error) => {
                self.prune(target.key);
                return Err(error);
            },
        };
        if let Some(file) = self.files.get_mut(&target.key) {
            let description: u64 = target.description;
            file.push(Waiting {
                waiter,
                description,
                kind,
            });
        }
        Ok(None)
    }

    /// Gives up the lock that the description of `target` holds on its file, if any. The caller
    /// must then grant the requests that the lock held up (see [`FileLockTable::grant_next()`]).
    pub fn unlock(&mut self, target: LockTarget) {
        if let Some(file) = self.files.get_mut(&target.key) {
            file.holders.remove(&target.description);
        }
        self.prune(target.key);
    }

    /// Takes a lock back that the caller could not hand to the thread of its request, as the
    /// thread is gone: the description holds the lock that it held before the grant, if any.
    pub fn revert(&mut self, grant: Grant) {
        let target: LockTarget = grant.target;
        if let Some(file) = self.files.get_mut(&target.key) {
            match grant.previous {
                Some(kind) => file.holders.insert(target.description, kind),
                None => file.holders.remove(&target.description),
            };
        }
        self.prune(target.key);
    }

    /// Grants the lock of the first request that waits for file `key` and conflicts with no lock
    /// once the requests that wait convert the locks of their descriptions, and returns the thread
    /// and the grant of the request.
    ///
    /// The requests that wait convert the locks of their descriptions as on Linux, where a request
    /// that is retried gives the lock of its description up first: a description that waits for one
    /// kind of lock gives up the other kind, which another of its requests got meanwhile. They do
    /// only if the request that is granted needs it. Otherwise, these locks could hold the requests
    /// that wait up forever, or let a request get its lock before an earlier one that they alone
    /// hold up. A request that needs an exclusive lock to become a shared one comes after the shared
    /// request of that description that converts it, if that request may get its lock as is, so that
    /// taking back the grant of that request restores the exclusive lock before any other grant
    /// depends on the conversion.
    ///
    /// The caller must answer the thread, or take the lock back with [`FileLockTable::revert()`]
    /// if the thread is gone, and then call this again until it returns `None`.
    pub fn grant_next(&mut self, key: FileKey) -> Option<(FileLockWaiter, Grant)> {
        let file: &mut FileLocks = self.files.get_mut(&key)?;
        let (index, converted): (usize, BTreeMap<u64, LockKind>) = file.next_grant()?;
        for description in converted.keys() {
            file.holders.remove(description);
        }
        let waiting: Waiting = file.take(index)?;
        let description: u64 = waiting.description;
        // The lock that the conversion gave up is the one that a revert restores.
        let previous: Option<LockKind> = file
            .holders
            .insert(description, waiting.kind)
            .or_else(|| converted.get(&description).copied());
        let target: LockTarget = LockTarget { key, description };
        Some((waiting.waiter, Grant { target, previous }))
    }

    /// Withdraws the waiting request of `waiter`, and returns whether it waited.
    pub fn cancel(&mut self, waiter: FileLockWaiter) -> bool {
        let file: Option<FileKey> = self.files.iter_mut().find_map(|(&key, file)| {
            let index: usize = file
                .waiters
                .iter()
                .position(|waiting| waiting.waiter == waiter)?;
            file.take(index);
            Some(key)
        });
        if let Some(key) = file {
            self.prune(key);
        }
        file.is_some()
    }

    /// Gives up the lock of the description of `target`, which lost its last descriptor, and
    /// withdraws its waiting requests, whose threads are returned. The caller must then grant the
    /// requests that the lock held up (see [`FileLockTable::grant_next()`]).
    pub fn release(&mut self, target: LockTarget) -> Vec<FileLockWaiter> {
        let mut orphans: Vec<FileLockWaiter> = Vec::new();
        if let Some(file) = self.files.get_mut(&target.key) {
            file.holders.remove(&target.description);
            file.retain(|waiting| {
                if waiting.description != target.description {
                    return true;
                }
                orphans.push(waiting.waiter);
                false
            });
        }
        self.prune(target.key);
        orphans
    }

    /// Withdraws the waiting requests of the threads of process `pid`, which `exec()` or exit
    /// ended. A waiting request holds up no other, so this grants nothing.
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
            file.retain(|waiting| !dropped(&waiting.waiter));
        }
        self.files.retain(|_, file| !file.is_empty());
    }

    /// Checks whether `waiter` may wait (see [`parking::admit()`]): the requests of its thread that
    /// wait for any file count alike.
    fn admit(&self, waiter: FileLockWaiter) -> Result<(), ErrorCode> {
        let waiting = self.files.values().flat_map(|file| &file.waiters);
        parking::admit(
            waiting
                .map(|waiting| (waiting.waiter.pid, waiting.waiter.tid, waiting.waiter.request_id)),
            waiter.pid,
            waiter.tid,
            waiter.request_id,
        )
        .map_err(|_| ErrorCode::LockNotAvailable)
    }

    /// Drops the record of file `key` if it has neither locks nor waiting requests.
    fn prune(&mut self, key: FileKey) {
        if self.files.get(&key).is_some_and(FileLocks::is_empty) {
            self.files.remove(&key);
        }
    }
}

//==================================================================================================
// Global Variables
//==================================================================================================

/// Identifier of the next description that the locks know.
static NEXT_DESCRIPTION: AtomicU64 = AtomicU64::new(0);

/// Lock targets of the descriptions that lost their last descriptor, in that order.
///
/// It is the innermost lock of the crate: it is only taken to move targets in or out.
static RELEASED: Mutex<Vec<LockTarget>> = Mutex::new(Vec::new());

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Returns the lock target of descriptor `fd` of the current process, so that the description of
/// the descriptor is reported by [`take_released()`] once it loses its last descriptor.
///
/// # Errors
///
/// - [`Fat32Error::InvalidFd`]: The process has no descriptor `fd`.
/// - [`Fat32Error::NotSupported`]: The descriptor refers to a file of the host mounts that hostfsd
///   could not identify, or to a named file that has no identity, as it happens only if it was
///   opened before the VFS was initialized.
pub fn lock_target(fd: c_int) -> Result<LockTarget, Fat32Error> {
    let file: OpenFile = entry_arc(fd)?;
    let mut entry: ::spin::MutexGuard<'_, VfsEntry> = file.lock();
    if let Some(target) = entry.lock_target {
        return Ok(target);
    }
    let target: LockTarget = LockTarget {
        key: file_key(&entry)?,
        description: NEXT_DESCRIPTION.fetch_add(1, Ordering::Relaxed),
    };
    entry.lock_target = Some(target);
    Ok(target)
}

/// Returns the lock targets of the descriptions that lost their last descriptor since the last
/// call, in that order.
pub fn take_released() -> Vec<LockTarget> {
    mem::take(&mut *RELEASED.lock())
}

/// Records that the description of `target` lost its last descriptor.
pub(crate) fn release(target: LockTarget) {
    RELEASED.lock().push(target);
}

/// Returns the file that an open file description refers to.
pub(crate) fn file_key(entry: &VfsEntry) -> Result<FileKey, Fat32Error> {
    if let Some(file) = &entry.file {
        return Ok(FileKey::Named(file.value()));
    }
    let (device, inode): (FilesystemDeviceId, ino_t) = match &entry.handle {
        VfsFileHandle::Pipe(end) => (FilesystemDeviceId::PipeFs, end.pipe_id()),
        VfsFileHandle::Socket(handle) => (FilesystemDeviceId::SockFs, handle.socket_id()),
        VfsFileHandle::SharedMemory(handle) => (FilesystemDeviceId::ShmFs, handle.id()),
        VfsFileHandle::Console(handle) => {
            let inode: ConsoleInodeId = match handle.stream() {
                ConsoleStream::Stdin => ConsoleInodeId::Stdin,
                ConsoleStream::Stdout => ConsoleInodeId::Stdout,
                ConsoleStream::Stderr => ConsoleInodeId::Stderr,
            };
            (FilesystemDeviceId::Console, inode.into())
        },
        VfsFileHandle::Null(_) => (FilesystemDeviceId::DevFs, DevFsInodeId::Null.into()),
        VfsFileHandle::Terminal(handle) => {
            let inode: DevFsInodeId = match handle.device() {
                TerminalDevice::Tty => DevFsInodeId::Tty,
                TerminalDevice::Console => DevFsInodeId::Console,
            };
            (FilesystemDeviceId::DevFs, inode.into())
        },
        VfsFileHandle::Pty(end) => match end.side() {
            PtySide::Master => (FilesystemDeviceId::DevFs, DevFsInodeId::Ptmx.into()),
            PtySide::Slave => (FilesystemDeviceId::DevFs, pts_inode(end.index())),
        },
        // Every directory but those of devfs is a named file, so this one is `/dev` or `/dev/pts`,
        // known by the inode that `fstat()` reports for it.
        VfsFileHandle::Directory(directory) => {
            let path: AnchoredPath = AnchoredPath::new(AT_FDCWD, String::from(directory.path()))?;
            let device: DevicePath =
                devfs::resolve_anchored(path)?.ok_or(Fat32Error::NotSupported)?;
            (FilesystemDeviceId::DevFs, devfs::posix_stat(device)?.st_ino)
        },
        VfsFileHandle::HostFs(handle) => {
            return handle
                .id()
                .map(FileKey::Host)
                .ok_or(Fat32Error::NotSupported);
        },
        VfsFileHandle::Fat32(_)
        | VfsFileHandle::Fat32ReadOnly(_)
        | VfsFileHandle::DirectRead(_) => {
            return Err(Fat32Error::NotSupported);
        },
    };
    Ok(FileKey::Node(device.into(), inode))
}

//==================================================================================================
// Tests
//==================================================================================================

#[cfg(test)]
mod tests;
