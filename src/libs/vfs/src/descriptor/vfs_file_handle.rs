// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Backend-neutral VFS descriptor handle.

//==================================================================================================
// Imports
//==================================================================================================

use super::{
    ConsoleHandle,
    DirectReadHandle,
    DirectoryHandle,
    HostFsHandle,
    NullHandle,
    SharedMemoryHandle,
    SocketHandle,
    TerminalHandle,
};
use crate::{
    filesystem::{
        File,
        ReadOnlyFile,
    },
    pipe::PipeEnd,
    pty::PtyEnd,
    state,
};
use ::fat32::Fat32Error;
use ::sysapi::{
    ffi::c_int,
    sys_types::off_t,
};

//==================================================================================================
// Enumerations
//==================================================================================================

/// An open file handle managed by the VFS.
///
/// Each variant corresponds to a concrete filesystem backend or an
/// optimization path. The VFS FD table stores these handles and
/// dispatches operations to the appropriate variant.
pub enum VfsFileHandle {
    /// File opened through the FAT32 backend.
    Fat32(File),
    /// File opened for reading from a permanent mount of a read-only FAT32 filesystem. It cannot be
    /// written, and it is not counted as an open file.
    Fat32ReadOnly(ReadOnlyFile),
    /// Zero-copy direct memory read of a contiguous file of a permanent mount. It cannot be
    /// written, and it is not counted as an open file.
    DirectRead(DirectReadHandle),
    /// Open directory handle for `readdir()`/`getdents()` operations.
    Directory(DirectoryHandle),
    /// Remote file opened through the host filesystem daemon (hostfsd).
    /// Operations on this handle must be forwarded via IKC by the caller (vfsd).
    HostFs(HostFsHandle),
    /// The null device.
    Null(NullHandle),
    /// One end of a POSIX unnamed pipe.
    Pipe(PipeEnd),
    /// Routing token for a console stream (stdin/stdout/stderr).
    Console(ConsoleHandle),
    /// An opened named terminal device.
    Terminal(TerminalHandle),
    /// The master or the slave of a pseudo-terminal pair.
    Pty(PtyEnd),
    /// Routing token for a socket, holding the descriptor assigned by `networkd`.
    Socket(SocketHandle),
    /// Open file description of a POSIX shared-memory object, which processes map rather than read
    /// or write.
    SharedMemory(SharedMemoryHandle),
}

//==================================================================================================
// Implementations
//==================================================================================================

impl VfsFileHandle {
    /// Reads data from the file.
    pub fn read(&mut self, buf: &mut [u8]) -> Result<usize, Fat32Error> {
        match self {
            VfsFileHandle::Fat32(file) => file.read(buf),
            VfsFileHandle::Fat32ReadOnly(file) => file.read(buf),
            VfsFileHandle::DirectRead(handle) => state::with_storage_lock(|| Ok(handle.read(buf))),
            VfsFileHandle::Directory(_) => Err(Fat32Error::NotSupported),
            VfsFileHandle::HostFs(_) => Err(Fat32Error::NotSupported),
            VfsFileHandle::Null(handle) => handle.read(),
            VfsFileHandle::Pipe(_) => Err(Fat32Error::NotSupported),
            VfsFileHandle::Console(_)
            | VfsFileHandle::Terminal(_)
            | VfsFileHandle::Pty(_)
            | VfsFileHandle::Socket(_)
            | VfsFileHandle::SharedMemory(_) => Err(Fat32Error::NotSupported),
        }
    }

    /// Writes data to the file.
    pub fn write(&mut self, buf: &[u8]) -> Result<usize, Fat32Error> {
        match self {
            VfsFileHandle::Fat32(file) => file.write(buf),
            VfsFileHandle::Fat32ReadOnly(_) | VfsFileHandle::DirectRead(_) => {
                Err(Fat32Error::ReadOnly)
            },
            VfsFileHandle::Directory(_) => Err(Fat32Error::NotSupported),
            VfsFileHandle::HostFs(_) => Err(Fat32Error::NotSupported),
            VfsFileHandle::Null(handle) => handle.write(buf),
            VfsFileHandle::Pipe(_) => Err(Fat32Error::NotSupported),
            VfsFileHandle::Console(_)
            | VfsFileHandle::Terminal(_)
            | VfsFileHandle::Pty(_)
            | VfsFileHandle::Socket(_)
            | VfsFileHandle::SharedMemory(_) => Err(Fat32Error::NotSupported),
        }
    }

    /// Seeks to a position in the file.
    pub fn seek(&mut self, offset: off_t, whence: c_int) -> Result<off_t, Fat32Error> {
        match self {
            VfsFileHandle::Fat32(file) => {
                let pos: u64 = file.seek(whence, offset)?;
                Ok(pos as off_t)
            },
            VfsFileHandle::Fat32ReadOnly(file) => {
                let pos: u64 = file.seek(whence, offset)?;
                Ok(pos as off_t)
            },
            VfsFileHandle::DirectRead(handle) => handle.seek(offset, whence),
            VfsFileHandle::Directory(_) => Err(Fat32Error::NotSupported),
            VfsFileHandle::HostFs(_) => Err(Fat32Error::NotSupported),
            VfsFileHandle::Null(handle) => handle.seek(whence),
            VfsFileHandle::Pipe(_) => Err(Fat32Error::NotSupported),
            VfsFileHandle::Console(_)
            | VfsFileHandle::Terminal(_)
            | VfsFileHandle::Pty(_)
            | VfsFileHandle::Socket(_)
            | VfsFileHandle::SharedMemory(_) => Err(Fat32Error::NotSupported),
        }
    }

    /// Returns the file size in bytes.
    pub fn size(&mut self) -> Result<u64, Fat32Error> {
        match self {
            VfsFileHandle::Fat32(file) => file.size(),
            VfsFileHandle::Fat32ReadOnly(file) => file.size(),
            VfsFileHandle::DirectRead(handle) => Ok(handle.size() as u64),
            VfsFileHandle::Directory(_) => Ok(0),
            VfsFileHandle::HostFs(_) => Ok(0),
            VfsFileHandle::Null(_) => Ok(0),
            VfsFileHandle::Pipe(_) => Ok(0),
            VfsFileHandle::Console(_)
            | VfsFileHandle::Terminal(_)
            | VfsFileHandle::Pty(_)
            | VfsFileHandle::Socket(_) => Ok(0),
            // A shared-memory object is mapped rather than read or written, so it has no file size
            // that reads and writes could stop at; `vfs_fstat()` reports its size.
            VfsFileHandle::SharedMemory(_) => Err(Fat32Error::NotSupported),
        }
    }

    /// Returns whether this handle is a directory.
    pub fn is_dir(&self) -> bool {
        match self {
            VfsFileHandle::Directory(_) => true,
            VfsFileHandle::HostFs(handle) => handle.is_dir(),
            _ => false,
        }
    }

    /// Rewinds a directory handle to the first entry of its directory.
    ///
    /// The next read of the directory lists its current contents from the start. Other handles are
    /// left untouched.
    pub fn rewind_directory(&mut self) {
        match self {
            VfsFileHandle::Directory(directory) => directory.rewind(),
            // vfsd keeps the listing cursor of a host directory, and hostfsd lists the directory
            // again when a listing restarts at its first entry.
            VfsFileHandle::HostFs(handle) if handle.is_dir() => handle.set_readdir_offset(0),
            _ => {},
        }
    }

    /// Returns whether this handle can only read.
    ///
    /// Such a handle fails every write with [`Fat32Error::ReadOnly`], whatever the access mode of
    /// the descriptor that holds it, so a caller that is about to write may fail right away. A
    /// [`VfsFileHandle::Fat32`] handle is not one, even if it was opened for reading only: it
    /// checks its own access mode when it is written.
    pub fn is_read_only(&self) -> bool {
        matches!(self, VfsFileHandle::Fat32ReadOnly(_) | VfsFileHandle::DirectRead(_))
    }

    /// Returns whether this handle is backed by the host filesystem.
    pub fn is_hostfs(&self) -> bool {
        matches!(self, VfsFileHandle::HostFs(_))
    }

    /// Returns the remote FD if this is a HostFs handle.
    pub fn hostfs_remote_fd(&self) -> Option<i32> {
        match self {
            VfsFileHandle::HostFs(handle) => Some(handle.remote_fd()),
            _ => None,
        }
    }

    /// Returns the pipe end if this handle is one end of a pipe.
    pub fn pipe_end(&self) -> Option<&PipeEnd> {
        match self {
            VfsFileHandle::Pipe(end) => Some(end),
            _ => None,
        }
    }
}
