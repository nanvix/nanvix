// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Files and owners of the `flock()` locks.
//!
//! A `flock()` lock belongs to an open file description: the descriptors that `dup()` and `fork()`
//! make share it, and it lasts until the description releases it, or until the description loses
//! its last descriptor. The VFS daemon keeps the locks. It names the file that a descriptor refers
//! to, and the description of the descriptor, by the [`LockTarget`] of the descriptor, and it learns
//! from [`take_released()`] which locked descriptions lost their last descriptor, whatever dropped
//! it: `close()`, `dup2()`, `exec()`, or process exit.
//!
//! A named file is known by its identity (see [`crate::identity`]), a file of the host mounts by the
//! identifier that hostfsd reports for it as it opens it, and any other file by the device and inode
//! numbers that `fstat()` reports for it.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    descriptor::{
        ConsoleStream,
        TerminalDevice,
        VfsFileHandle,
    },
    fd::entry_arc,
    identifiers::{
        ConsoleInodeId,
        DevFsInodeId,
        FilesystemDeviceId,
    },
    process::{
        OpenFile,
        VfsEntry,
    },
};
use ::alloc::vec::Vec;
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
use ::sysapi::{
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
fn file_key(entry: &VfsEntry) -> Result<FileKey, Fat32Error> {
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
        // Every directory but that of devfs is a named file.
        VfsFileHandle::Directory(_) => (FilesystemDeviceId::DevFs, DevFsInodeId::Directory.into()),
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
