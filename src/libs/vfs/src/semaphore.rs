// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Namespace of POSIX named semaphores.
//!
//! The VFS daemon keeps every named semaphore here: its value, the threads that wait for it, and
//! the processes that have it open. A process names a semaphore that it has open by the address of
//! the `sem_t` that `sem_open()` returned to it, as the kernel names a mutex by its address, so the
//! C library keeps no table of its own.
//!
//! Each `sem_open()` adds a reference of the process to the semaphore, and each `sem_close()`
//! releases one. `fork()` copies the references of the parent to the child, while `exec()` and
//! process exit release all the references of the process. A semaphore lives until its name is
//! unlinked and no process has it open: the processes that have it open keep using it after
//! `sem_unlink()`.

//==================================================================================================
// Imports
//==================================================================================================

use crate::parking;
use ::alloc::{
    collections::{
        BTreeMap,
        VecDeque,
    },
    string::{
        String,
        ToString,
    },
    vec::Vec,
};
use ::sys::{
    error::ErrorCode,
    ipc::RequestIdentifier,
    pm::{
        ProcessIdentifier,
        ThreadIdentifier,
    },
};
use ::sysapi::{
    fcntl::file_creation_flags::{
        O_CREAT,
        O_EXCL,
    },
    ffi::c_int,
    limits::SEM_VALUE_MAX,
};

//==================================================================================================
// Constants
//==================================================================================================

/// Maximum number of named semaphores, including the unlinked ones that are still open.
pub const SEMAPHORES_MAX: usize = 1024;

//==================================================================================================
// Structures
//==================================================================================================

/// Thread that waits for a named semaphore in `sem_wait()`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SemaphoreWaiter {
    /// Process of the thread.
    pub pid: ProcessIdentifier,
    /// Waiting thread.
    pub tid: ThreadIdentifier,
    /// Identifier of the wait request.
    pub request_id: RequestIdentifier,
}

/// Named semaphore.
struct Semaphore {
    /// Whether the name of the semaphore is linked.
    linked: bool,
    /// Value of the semaphore.
    value: u32,
    /// Number of processes that have the semaphore open.
    openers: usize,
    /// Threads that wait for the semaphore, in arrival order.
    waiters: VecDeque<SemaphoreWaiter>,
}

/// Named semaphore that a process has open.
#[derive(Clone, Copy, Debug)]
struct OpenSemaphore {
    /// Identifier of the semaphore.
    id: u64,
    /// Number of `sem_open()` calls of the process that no `sem_close()` released.
    references: u32,
}

/// Namespace of named semaphores.
#[derive(Default)]
pub struct SemaphoreTable {
    /// Identifiers of the semaphores whose names are linked.
    names: BTreeMap<String, u64>,
    /// Semaphores, by identifier, which is never reused.
    semaphores: BTreeMap<u64, Semaphore>,
    /// Semaphores that each process has open, by the address of their `sem_t` in the process.
    processes: BTreeMap<ProcessIdentifier, BTreeMap<u64, OpenSemaphore>>,
    /// Identifier of the next semaphore.
    next_id: u64,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl SemaphoreTable {
    /// Creates an empty namespace.
    pub const fn new() -> Self {
        Self {
            names: BTreeMap::new(),
            semaphores: BTreeMap::new(),
            processes: BTreeMap::new(),
            next_id: 0,
        }
    }

    /// Opens the semaphore `name` (without its leading slashes) for `pid`, creating it with the
    /// value `value` if `oflag` has `O_CREAT`. `address` is the `sem_t` that the process offers
    /// for it.
    ///
    /// Returns the address at which the process has the semaphore open: the address of an earlier
    /// open that it did not close, or `address`.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::EntryExists`]: `oflag` has `O_CREAT` and `O_EXCL`, and the semaphore exists.
    /// - [`ErrorCode::NoSuchEntry`]: `oflag` lacks `O_CREAT`, and the semaphore does not exist.
    /// - [`ErrorCode::InvalidArgument`]: `value` exceeds `SEM_VALUE_MAX`, or the process uses
    ///   `address` for another semaphore.
    /// - [`ErrorCode::NoSpaceOnDevice`]: There are too many semaphores to create one.
    /// - [`ErrorCode::TooManyOpenFiles`]: The process opened the semaphore too many times.
    pub fn open(
        &mut self,
        pid: ProcessIdentifier,
        name: &str,
        oflag: c_int,
        value: u32,
        address: u64,
    ) -> Result<u64, ErrorCode> {
        let create: bool = (oflag & O_CREAT) != 0;
        let existing: Option<u64> = self.names.get(name).copied();
        match existing {
            Some(_) if create && (oflag & O_EXCL) != 0 => return Err(ErrorCode::EntryExists),
            None if !create => return Err(ErrorCode::NoSuchEntry),
            None if value > SEM_VALUE_MAX as u32 => return Err(ErrorCode::InvalidArgument),
            None if self.semaphores.len() >= SEMAPHORES_MAX => {
                return Err(ErrorCode::NoSpaceOnDevice);
            },
            _ => {},
        }

        let opened: &mut BTreeMap<u64, OpenSemaphore> = self.processes.entry(pid).or_default();
        // A process that has the semaphore open already gets the same address again.
        if let Some((&known, open)) = opened
            .iter_mut()
            .find(|(_, open)| Some(open.id) == existing)
        {
            open.references = open
                .references
                .checked_add(1)
                .ok_or(ErrorCode::TooManyOpenFiles)?;
            return Ok(known);
        }
        if opened.contains_key(&address) {
            return Err(ErrorCode::InvalidArgument);
        }

        let id: u64 = existing.unwrap_or_else(|| {
            let id: u64 = self.next_id;
            self.next_id += 1;
            self.names.insert(name.to_string(), id);
            let semaphore: Semaphore = Semaphore {
                linked: true,
                value,
                openers: 0,
                waiters: VecDeque::new(),
            };
            self.semaphores.insert(id, semaphore);
            id
        });
        opened.insert(address, OpenSemaphore { id, references: 1 });
        if let Some(semaphore) = self.semaphores.get_mut(&id) {
            semaphore.openers += 1;
        }
        Ok(address)
    }

    /// Releases a reference of `pid` to the semaphore that it has open at `address`.
    ///
    /// Returns whether the process released its last reference, and the threads that still waited
    /// for the semaphore if that destroyed it.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::InvalidArgument`]: The process has no semaphore open at `address`.
    pub fn close(
        &mut self,
        pid: ProcessIdentifier,
        address: u64,
    ) -> Result<(bool, Vec<SemaphoreWaiter>), ErrorCode> {
        let opened: &mut BTreeMap<u64, OpenSemaphore> = self
            .processes
            .get_mut(&pid)
            .ok_or(ErrorCode::InvalidArgument)?;
        let open: &mut OpenSemaphore =
            opened.get_mut(&address).ok_or(ErrorCode::InvalidArgument)?;
        open.references -= 1;
        let mut orphans: Vec<SemaphoreWaiter> = Vec::new();
        if open.references > 0 {
            return Ok((false, orphans));
        }
        let id: u64 = open.id;
        opened.remove(&address);
        self.drop_opener(id, &mut orphans);
        Ok((true, orphans))
    }

    /// Removes the name `name` (without its leading slashes). The semaphore is destroyed once no
    /// process has it open, and the threads that still wait for it then are returned.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::NoSuchEntry`]: No semaphore has this name.
    pub fn unlink(&mut self, name: &str) -> Result<Vec<SemaphoreWaiter>, ErrorCode> {
        let id: u64 = self.names.remove(name).ok_or(ErrorCode::NoSuchEntry)?;
        let mut orphans: Vec<SemaphoreWaiter> = Vec::new();
        if let Some(semaphore) = self.semaphores.get_mut(&id) {
            semaphore.linked = false;
            if semaphore.openers == 0 {
                self.destroy(id, &mut orphans);
            }
        }
        Ok(orphans)
    }

    /// Decrements the semaphore that `pid` has open at `address` and returns `true` if its value is
    /// positive. Otherwise, queues `waiter` until a post hands the semaphore over, and returns
    /// `false`.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::InvalidArgument`]: The process has no semaphore open at `address`.
    /// - [`ErrorCode::TryAgain`]: The value of the semaphore is zero, and there is no `waiter`.
    /// - [`ErrorCode::ResourceBusy`]: The value of the semaphore is zero, and the semaphores hold a
    ///   wait of the thread of `waiter` with its identifier, or as many waits of the thread as they
    ///   may (see [`parking::admit()`]).
    pub fn wait(
        &mut self,
        pid: ProcessIdentifier,
        address: u64,
        waiter: Option<SemaphoreWaiter>,
    ) -> Result<bool, ErrorCode> {
        let semaphore: &mut Semaphore = self.lookup(pid, address)?;
        if semaphore.value > 0 {
            semaphore.value -= 1;
            return Ok(true);
        }
        let waiter: SemaphoreWaiter = waiter.ok_or(ErrorCode::TryAgain)?;
        self.admit(waiter)?;
        self.lookup(pid, address)?.waiters.push_back(waiter);
        Ok(false)
    }

    /// Posts the semaphore that `pid` has open at `address`: hands it over to its first waiter,
    /// which is returned, or increments its value. The caller must post again if it cannot wake the
    /// returned waiter up.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::InvalidArgument`]: The process has no semaphore open at `address`.
    /// - [`ErrorCode::ValueOverflow`]: The value of the semaphore is `SEM_VALUE_MAX`.
    pub fn post(
        &mut self,
        pid: ProcessIdentifier,
        address: u64,
    ) -> Result<Option<SemaphoreWaiter>, ErrorCode> {
        let semaphore: &mut Semaphore = self.lookup(pid, address)?;
        if let Some(waiter) = semaphore.waiters.pop_front() {
            return Ok(Some(waiter));
        }
        if semaphore.value >= SEM_VALUE_MAX as u32 {
            return Err(ErrorCode::ValueOverflow);
        }
        semaphore.value += 1;
        Ok(None)
    }

    /// Returns the value of the semaphore that `pid` has open at `address`.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::InvalidArgument`]: The process has no semaphore open at `address`.
    pub fn value(&mut self, pid: ProcessIdentifier, address: u64) -> Result<u32, ErrorCode> {
        Ok(self.lookup(pid, address)?.value)
    }

    /// Removes `waiter` from the semaphore that it waits for, and returns whether it still waited.
    pub fn cancel(&mut self, waiter: SemaphoreWaiter) -> bool {
        for semaphore in self.semaphores.values_mut() {
            if let Some(index) = semaphore
                .waiters
                .iter()
                .position(|queued| *queued == waiter)
            {
                semaphore.waiters.remove(index);
                return true;
            }
        }
        false
    }

    /// Gives `child` the semaphores that its parent `parent` has open, at the same addresses.
    pub fn fork(&mut self, parent: ProcessIdentifier, child: ProcessIdentifier) {
        let Some(inherited) = self.processes.get(&parent).cloned() else {
            return;
        };
        let opened: &mut BTreeMap<u64, OpenSemaphore> = self.processes.entry(child).or_default();
        for (address, open) in inherited {
            if opened.contains_key(&address) {
                continue;
            }
            opened.insert(address, open);
            if let Some(semaphore) = self.semaphores.get_mut(&open.id) {
                semaphore.openers += 1;
            }
        }
    }

    /// Closes every semaphore that `pid` has open and drops the waits of its threads, as `exec()`
    /// and process exit require. Returns the threads that still waited for a destroyed semaphore.
    pub fn release_process(&mut self, pid: ProcessIdentifier) -> Vec<SemaphoreWaiter> {
        for semaphore in self.semaphores.values_mut() {
            semaphore.waiters.retain(|waiter| waiter.pid != pid);
        }
        let mut orphans: Vec<SemaphoreWaiter> = Vec::new();
        for open in self.processes.remove(&pid).unwrap_or_default().values() {
            self.drop_opener(open.id, &mut orphans);
        }
        orphans
    }

    /// Drops the waits of thread `tid` of process `pid`, which terminated while its siblings keep
    /// running, so their semaphores stay open.
    ///
    /// A semaphore that has waiters has the value zero, so dropping a wait lets no other waiter
    /// proceed.
    pub fn purge_tid(&mut self, pid: ProcessIdentifier, tid: ThreadIdentifier) {
        for semaphore in self.semaphores.values_mut() {
            semaphore
                .waiters
                .retain(|waiter| waiter.pid != pid || waiter.tid != tid);
        }
    }

    /// Returns the semaphore that `pid` has open at `address`.
    fn lookup(
        &mut self,
        pid: ProcessIdentifier,
        address: u64,
    ) -> Result<&mut Semaphore, ErrorCode> {
        let id: u64 = self
            .processes
            .get(&pid)
            .and_then(|opened| opened.get(&address))
            .ok_or(ErrorCode::InvalidArgument)?
            .id;
        self.semaphores
            .get_mut(&id)
            .ok_or(ErrorCode::InvalidArgument)
    }

    /// Checks whether `waiter` may wait (see [`parking::admit()`]): the waits of its thread for
    /// every semaphore count alike.
    fn admit(&self, waiter: SemaphoreWaiter) -> Result<(), ErrorCode> {
        parking::admit(
            self.semaphores
                .values()
                .flat_map(|semaphore| &semaphore.waiters)
                .map(|queued| (queued.pid, queued.tid, queued.request_id)),
            waiter.pid,
            waiter.tid,
            waiter.request_id,
        )
    }

    /// Accounts for a process that closed semaphore `id`, which is destroyed if it is unlinked and
    /// no process has it open.
    fn drop_opener(&mut self, id: u64, orphans: &mut Vec<SemaphoreWaiter>) {
        if let Some(semaphore) = self.semaphores.get_mut(&id) {
            semaphore.openers -= 1;
            if semaphore.openers == 0 && !semaphore.linked {
                self.destroy(id, orphans);
            }
        }
    }

    /// Destroys semaphore `id`, collecting the threads that still wait for it.
    fn destroy(&mut self, id: u64, orphans: &mut Vec<SemaphoreWaiter>) {
        if let Some(semaphore) = self.semaphores.remove(&id) {
            orphans.extend(semaphore.waiters);
        }
    }
}

//==================================================================================================
// Tests
//==================================================================================================

#[cfg(test)]
mod tests;
