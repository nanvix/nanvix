// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Namespace of POSIX shared-memory objects.
//!
//! The VFS daemon keeps the shared-memory objects here: their names, permission bits, sizes, and
//! the open file descriptions that refer to them. The memory of an object lives in a memory object
//! of the kernel, which the daemon creates, resizes, and destroys, and which this namespace knows
//! only by its identifier.
//!
//! Each `shm_open()` creates an open file description of an object, which holds the access mode,
//! and gives the process a descriptor for it, with `FD_CLOEXEC` set. The descriptors that `dup()`
//! and `fork()` make share the description, and `close()`, `dup2()`, `exec()`, and process exit
//! drop it with its last descriptor. An object lives until its name is unlinked and no description
//! refers to it. Its memory object is then reported by [`take_released()`], for the daemon to
//! destroy it: the pages that map the memory object keep their frames, so mappings outlive it.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    descriptor::{
        FdFlags,
        SharedMemoryHandle,
        VfsFileHandle,
    },
    fd::{
        alloc_fd_for,
        entry_arc,
        vfs_apply_umask,
        vfs_discard,
    },
    process::{
        OpenFile,
        VfsEntry,
    },
    time::wall_clock_secs,
};
use ::alloc::{
    collections::BTreeMap,
    string::{
        String,
        ToString,
    },
    vec::Vec,
};
use ::core::mem;
use ::spin::Mutex;
use ::sys::error::ErrorCode;
use ::sysapi::{
    fcntl::{
        file_access_mode::{
            O_ACCMODE,
            O_RDONLY,
            O_RDWR,
        },
        file_creation_flags::{
            O_CREAT,
            O_EXCL,
            O_TRUNC,
        },
    },
    ffi::c_int,
    sys_stat::file_mode::{
        S_IRWXG,
        S_IRWXO,
        S_IRWXU,
    },
    sys_types::{
        mode_t,
        off_t,
    },
};

//==================================================================================================
// Constants
//==================================================================================================

/// Permission bits that an object keeps.
const PERMISSION_BITS: mode_t = S_IRWXU | S_IRWXG | S_IRWXO;

//==================================================================================================
// Structures
//==================================================================================================

/// Memory object of a shared-memory descriptor, and the access that the descriptor gives to it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SharedMemoryAccess {
    /// Identifier of the memory object.
    pub memory: u32,
    /// Whether the descriptor is open for reading and writing, rather than for reading only.
    pub writable: bool,
}

/// Status of a shared-memory object, as `fstat()` reports it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct SharedMemoryStatus {
    /// Identifier of the object in the namespace, which no other object has had.
    pub(crate) id: u64,
    /// Permission bits of the object.
    pub(crate) mode: mode_t,
    /// Size of the object, in bytes.
    pub(crate) size: u64,
    /// Whether the name of the object is linked.
    pub(crate) linked: bool,
    /// Time of the creation of the object, in Unix seconds.
    pub(crate) created: i64,
    /// Time of the last change of the size of the object, in Unix seconds.
    pub(crate) modified: i64,
    /// Time of the last change of the status of the object, in Unix seconds.
    pub(crate) changed: i64,
}

/// Shared-memory object.
struct SharedMemoryObject {
    /// Identifier of the memory object that holds the memory of the object.
    memory: u32,
    /// Status of the object.
    status: SharedMemoryStatus,
    /// Number of open file descriptions that refer to the object.
    descriptions: usize,
}

/// Namespace of shared-memory objects.
struct SharedMemoryTable {
    /// Identifiers of the objects whose names are linked.
    names: BTreeMap<String, u64>,
    /// Objects, by identifier.
    objects: BTreeMap<u64, SharedMemoryObject>,
    /// Identifier of the next object.
    next_id: u64,
    /// Memory objects of the objects that were destroyed since the last [`take_released()`].
    released: Vec<u32>,
}

//==================================================================================================
// Global Variables
//==================================================================================================

/// Shared-memory objects of the system.
///
/// No other lock of the crate is taken while this one is held, as dropping a description takes it.
static SHARED_MEMORY: Mutex<SharedMemoryTable> = Mutex::new(SharedMemoryTable::new());

//==================================================================================================
// Implementations
//==================================================================================================

impl SharedMemoryTable {
    /// Creates an empty namespace.
    const fn new() -> Self {
        Self {
            names: BTreeMap::new(),
            objects: BTreeMap::new(),
            // Identifiers are reported as inode numbers, which are never zero.
            next_id: 1,
            released: Vec::new(),
        }
    }

    /// Adds a description of the object `name`, as [`open()`] describes, and returns the identifier
    /// of the object.
    fn open(
        &mut self,
        name: &str,
        oflag: c_int,
        mode: mode_t,
        create: impl FnOnce() -> Result<u32, ErrorCode>,
        truncate: impl FnOnce(u32) -> Result<(), ErrorCode>,
    ) -> Result<u64, ErrorCode> {
        let now: i64 = wall_clock_secs();
        let id: u64 = match self.names.get(name).copied() {
            Some(_) if (oflag & O_CREAT) != 0 && (oflag & O_EXCL) != 0 => {
                return Err(ErrorCode::EntryExists);
            },
            Some(id) => {
                if (oflag & O_TRUNC) != 0 && (oflag & O_ACCMODE) == O_RDWR {
                    let object: &mut SharedMemoryObject = self.object(id)?;
                    if object.status.size != 0 {
                        truncate(object.memory)?;
                        object.status.size = 0;
                    }
                    object.status.modified = now;
                    object.status.changed = now;
                }
                id
            },
            None if (oflag & O_CREAT) == 0 => return Err(ErrorCode::NoSuchEntry),
            None => {
                let memory: u32 = create()?;
                let id: u64 = self.next_id;
                self.next_id += 1;
                self.names.insert(name.to_string(), id);
                let status: SharedMemoryStatus = SharedMemoryStatus {
                    id,
                    mode,
                    size: 0,
                    linked: true,
                    created: now,
                    modified: now,
                    changed: now,
                };
                let object: SharedMemoryObject = SharedMemoryObject {
                    memory,
                    status,
                    descriptions: 0,
                };
                self.objects.insert(id, object);
                id
            },
        };
        self.object(id)?.descriptions += 1;
        Ok(id)
    }

    /// Removes the name `name`, and destroys its object if no description refers to it.
    fn unlink(&mut self, name: &str) -> Result<(), ErrorCode> {
        let id: u64 = self.names.remove(name).ok_or(ErrorCode::NoSuchEntry)?;
        let object: &mut SharedMemoryObject = self.object(id)?;
        object.status.linked = false;
        object.status.changed = wall_clock_secs();
        if object.descriptions == 0 {
            self.destroy(id);
        }
        Ok(())
    }

    /// Drops a description of object `id`, and destroys the object if its name is unlinked and no
    /// other description refers to it.
    fn release(&mut self, id: u64) {
        let Ok(object) = self.object(id) else {
            return;
        };
        object.descriptions = object.descriptions.saturating_sub(1);
        if object.descriptions == 0 && !object.status.linked {
            self.destroy(id);
        }
    }

    /// Destroys object `id`, and reports its memory object.
    fn destroy(&mut self, id: u64) {
        if let Some(object) = self.objects.remove(&id) {
            self.released.push(object.memory);
        }
    }

    /// Returns object `id`.
    fn object(&mut self, id: u64) -> Result<&mut SharedMemoryObject, ErrorCode> {
        self.objects.get_mut(&id).ok_or(ErrorCode::BadFile)
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Opens the shared-memory object `name` (without its leading slashes) for the current process, and
/// returns a descriptor of a new open file description of it, with `FD_CLOEXEC` set.
///
/// The access mode of `oflag` must be `O_RDONLY` or `O_RDWR`. With `O_CREAT`, an object that does
/// not exist is created empty, with the permission bits of `mode` that the file mode creation mask
/// of the process does not clear, and `create` creates the memory object that holds its memory.
/// With `O_EXCL`, an object that exists fails the call. With `O_TRUNC`, an object that exists and
/// is opened for reading and writing is emptied, and `truncate` empties its memory object. Other
/// flags are ignored.
///
/// # Errors
///
/// - [`ErrorCode::InvalidArgument`]: The access mode of `oflag` is neither `O_RDONLY` nor `O_RDWR`.
/// - [`ErrorCode::EntryExists`]: `oflag` has `O_CREAT` and `O_EXCL`, and the object exists.
/// - [`ErrorCode::NoSuchEntry`]: `oflag` lacks `O_CREAT`, and the object does not exist.
/// - [`ErrorCode::TooManyOpenFiles`]: The process has no free descriptor. The call then creates,
///   empties, and opens nothing.
/// - Any error of `create` or `truncate`.
pub fn open(
    name: &str,
    oflag: c_int,
    mode: mode_t,
    create: impl FnOnce() -> Result<u32, ErrorCode>,
    truncate: impl FnOnce(u32) -> Result<(), ErrorCode>,
) -> Result<c_int, ErrorCode> {
    let access: c_int = oflag & O_ACCMODE;
    if access != O_RDONLY && access != O_RDWR {
        return Err(ErrorCode::InvalidArgument);
    }
    let mode: mode_t = vfs_apply_umask(mode) & PERMISSION_BITS;
    let mut fd_flags: FdFlags = FdFlags::default();
    fd_flags.set_close_on_exec(true);
    // The namespace changes only once a descriptor is free for the new description.
    let description = || {
        let id: u64 = SHARED_MEMORY
            .lock()
            .open(name, oflag, mode, create, truncate)?;
        let handle: VfsFileHandle = VfsFileHandle::SharedMemory(SharedMemoryHandle::new(id));
        Ok(VfsEntry::new(handle, None, access))
    };
    alloc_fd_for(ErrorCode::TooManyOpenFiles, description, fd_flags)
}

/// Removes the name `name` (without its leading slashes) of a shared-memory object. The object is
/// destroyed once no description refers to it.
///
/// # Errors
///
/// - [`ErrorCode::NoSuchEntry`]: No object has this name.
pub fn unlink(name: &str) -> Result<(), ErrorCode> {
    SHARED_MEMORY.lock().unlink(name)
}

/// Withdraws descriptor `fd` of the current process, which [`open()`] returned, when the answer that
/// carries it cannot reach the thread that asked for it, so that a descriptor that no thread knows
/// of does not keep the object open. Unlike `close()`, it leaves the record locks of the process on
/// the object in place, as the process closed no descriptor that it knew of.
///
/// # Errors
///
/// - [`ErrorCode::BadFile`]: `fd` is not an open descriptor.
pub fn withdraw(fd: c_int) -> Result<(), ErrorCode> {
    vfs_discard(fd).map_err(|_| ErrorCode::BadFile)
}

/// Returns whether descriptor `fd` of the current process refers to a shared-memory object.
pub fn is_shared_memory(fd: c_int) -> bool {
    entry_arc(fd)
        .is_ok_and(|file: OpenFile| matches!(file.lock().handle, VfsFileHandle::SharedMemory(_)))
}

/// Returns the memory object of the shared-memory object of descriptor `fd` of the current process,
/// and the access that the descriptor gives to it.
///
/// # Errors
///
/// - [`ErrorCode::BadFile`]: `fd` is not an open descriptor.
/// - [`ErrorCode::NoSuchDevice`]: `fd` does not refer to a shared-memory object.
pub fn access(fd: c_int) -> Result<SharedMemoryAccess, ErrorCode> {
    let file: OpenFile = entry_arc(fd).map_err(|_| ErrorCode::BadFile)?;
    let entry = file.lock();
    let VfsFileHandle::SharedMemory(handle) = &entry.handle else {
        return Err(ErrorCode::NoSuchDevice);
    };
    let memory: u32 = SHARED_MEMORY.lock().object(handle.id())?.memory;
    Ok(SharedMemoryAccess {
        memory,
        writable: (entry.status_flags & O_ACCMODE) == O_RDWR,
    })
}

/// Sets the size of the shared-memory object of descriptor `fd` of the current process to `length`
/// bytes, which `resize` gives to its memory object first.
///
/// # Errors
///
/// - [`ErrorCode::BadFile`]: `fd` is not an open descriptor.
/// - [`ErrorCode::NoSuchDevice`]: `fd` does not refer to a shared-memory object.
/// - [`ErrorCode::InvalidArgument`]: `length` is negative, or `fd` is not open for writing.
/// - Any error of `resize`, which leaves the size unchanged.
pub fn truncate(
    fd: c_int,
    length: off_t,
    resize: impl FnOnce(u32, u64) -> Result<(), ErrorCode>,
) -> Result<(), ErrorCode> {
    let file: OpenFile = entry_arc(fd).map_err(|_| ErrorCode::BadFile)?;
    let entry = file.lock();
    let VfsFileHandle::SharedMemory(handle) = &entry.handle else {
        return Err(ErrorCode::NoSuchDevice);
    };
    let size: u64 = u64::try_from(length).map_err(|_| ErrorCode::InvalidArgument)?;
    if (entry.status_flags & O_ACCMODE) != O_RDWR {
        return Err(ErrorCode::InvalidArgument);
    }
    let mut table = SHARED_MEMORY.lock();
    let object: &mut SharedMemoryObject = table.object(handle.id())?;
    resize(object.memory, size)?;
    let now: i64 = wall_clock_secs();
    object.status.size = size;
    object.status.modified = now;
    object.status.changed = now;
    Ok(())
}

/// Returns the memory objects of the shared-memory objects that were destroyed since the last call,
/// for the caller to destroy them.
pub fn take_released() -> Vec<u32> {
    mem::take(&mut SHARED_MEMORY.lock().released)
}

/// Drops a description of object `id`, which loses its last descriptor.
pub(crate) fn release(id: u64) {
    SHARED_MEMORY.lock().release(id);
}

/// Returns the status of object `id`, if it exists.
pub(crate) fn status(id: u64) -> Option<SharedMemoryStatus> {
    SHARED_MEMORY
        .lock()
        .object(id)
        .ok()
        .map(|object| object.status)
}

//==================================================================================================
// Tests
//==================================================================================================

#[cfg(test)]
mod tests;
