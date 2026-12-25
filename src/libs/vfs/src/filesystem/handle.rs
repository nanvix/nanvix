// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Open FAT filesystem file handles.
//!
//! This module provides [`File`], which can read and write and which is counted as open, and
//! [`ReadOnlyFile`], which can only read and which is not counted as open.

//==================================================================================================
// Imports
//==================================================================================================

use super::{
    OpenFileId,
    Stat,
};
use crate::{
    mount::MountId,
    state,
};
use ::alloc::vec::Vec;
use ::core::mem::ManuallyDrop;
use ::fat32::{
    Fat32Error,
    ReadOnlyFatFile,
    SeekFrom,
};
use ::sysapi::unistd::file_seek;

//==================================================================================================
// Structures
//==================================================================================================

/// An open file handle on a FAT filesystem.
///
/// Provides POSIX-like read, write, and seek operations.
///
/// The handles of a file share one FAT file, which the VFS keeps in its table of open files, so
/// that each sees what the others write; each keeps its own position and access mode.
///
/// # Lifetime
///
/// The `'static` lifetime on the shared `FatFile` is safe because the
/// FAT filesystem outlives the handles: a permanent mount is never
/// removed, and any other mount is not removed while it counts the
/// file as open, which it does from the moment that the file is
/// opened until its last handle is dropped.
///
/// # Description
///
/// ```ignore
/// use vfs;
///
/// let mut file = vfs::open("/data/hello.txt")?;
/// let mut buf = [0u8; 256];
/// let n = file.read(&mut buf)?;
/// ```
pub struct File {
    /// The open file, whose FAT file the handles of the file share.
    id: OpenFileId,
    /// The mount that the file is opened from.
    mount_id: MountId,
    /// Whether this handle can read.
    can_read: bool,
    /// Whether this handle can write.
    can_write: bool,
    /// The position of this handle in the file.
    position: u64,
}

/// An open file handle on a permanent mount of a read-only FAT filesystem.
///
/// Provides POSIX-like read and seek operations. It is the counterpart of [`File`] for files that
/// can only be read, and it differs from it in two ways:
///
/// - It has no write or truncate methods, so a write cannot even be attempted, and its reads do not
///   check what the file was opened for.
/// - It is not counted as an open file, because the mount that it is opened from is permanent and
///   so is never unmounted.
///
/// # Lifetime
///
/// The `'static` lifetime on the inner `ReadOnlyFatFile` is safe for the same reason that it is for
/// [`File`]: the FAT filesystem outlives the handle. A permanent mount is never removed, which is
/// what makes counting the open files of the mount unnecessary. See
/// [`open_readonly_locked()`](super::open_readonly_locked).
pub struct ReadOnlyFile {
    /// The underlying read-only FAT file handle.
    inner: ManuallyDrop<ReadOnlyFatFile<'static>>,
    /// The mount that the file is opened from.
    mount_id: MountId,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl File {
    /// Creates a handle of an open file.
    ///
    /// # Parameters
    ///
    /// - `id`: The open file, which counts this handle.
    /// - `mount_id`: The mount that the file is opened from.
    /// - `can_read`: Whether the handle can read.
    /// - `can_write`: Whether the handle can write.
    pub(super) fn new(id: OpenFileId, mount_id: MountId, can_read: bool, can_write: bool) -> Self {
        Self {
            id,
            mount_id,
            can_read,
            can_write,
            position: 0,
        }
    }

    /// Returns the mount that the file is opened from.
    pub(crate) fn mount_id(&self) -> MountId {
        self.mount_id
    }

    /// Returns true if this file supports writing.
    #[must_use]
    pub fn is_writable(&self) -> bool {
        self.can_write
    }

    /// Returns true if this file supports reading.
    #[must_use]
    pub fn is_readable(&self) -> bool {
        self.can_read
    }

    /// Reads data from the file.
    ///
    /// # Parameters
    ///
    /// - `buf`: The buffer to read data into.
    ///
    /// # Returns
    ///
    /// The number of bytes read, or 0 at EOF.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::PermissionDenied`] if file is not open for reading.
    /// - [`Fat32Error::IoError`] on read failure.
    pub fn read(&mut self, buf: &mut [u8]) -> Result<usize, Fat32Error> {
        if !self.can_read {
            return Err(Fat32Error::PermissionDenied);
        }
        let position: u64 = self.position;
        // Past the end of the file, where the shared FAT file stops its seeks, nothing is read.
        let count: usize = state::with_open_file(self.id, |inner| {
            inner.seek(SeekFrom::Start(position))?;
            inner.read(buf)
        })?;
        self.position += count as u64;
        Ok(count)
    }

    /// Writes data to the file.
    ///
    /// # Parameters
    ///
    /// - `buf`: The data to write.
    ///
    /// # Returns
    ///
    /// The number of bytes written.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::ReadOnly`] if file is not open for writing.
    /// - [`Fat32Error::NoSpace`] if filesystem is full.
    /// - [`Fat32Error::IoError`] on write failure.
    pub fn write(&mut self, buf: &[u8]) -> Result<usize, Fat32Error> {
        if !self.can_write {
            return Err(Fat32Error::ReadOnly);
        }
        let position: u64 = self.position;
        let (start, count): (u64, usize) = state::with_open_file(self.id, |inner| {
            let start: u64 = inner.seek(SeekFrom::Start(position))?;
            Ok((start, inner.write(buf)?))
        })?;
        self.position = start + count as u64;
        Ok(count)
    }

    /// Seeks to a position in the file.
    ///
    /// # Parameters
    ///
    /// - `whence`: Seek mode (`SEEK_SET`, `SEEK_CUR`, or `SEEK_END`).
    /// - `offset`: Offset in bytes.
    ///
    /// # Returns
    ///
    /// The new file position.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::InvalidArgument`] if `whence` is invalid or offset is
    ///   negative for `SEEK_SET`.
    /// - [`Fat32Error::InvalidPath`] if the target position is negative or too large for a FAT
    ///   file.
    /// - [`Fat32Error::IoError`] if seeking fails.
    pub fn seek(&mut self, whence: i32, offset: i64) -> Result<u64, Fat32Error> {
        let pos: Option<SeekFrom> = match seek_from(whence, offset)? {
            // From the position of this handle, as the shared FAT file stops its seeks at its end.
            SeekFrom::Current(by) => self.position.checked_add_signed(by).map(SeekFrom::Start),
            pos => Some(pos),
        };
        let pos: SeekFrom = pos.ok_or(Fat32Error::InvalidPath)?;
        self.position = state::with_open_file(self.id, |inner| inner.seek(pos))?;
        Ok(self.position)
    }

    /// Flushes any buffered data to the filesystem.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::IoError`] on flush failure.
    pub fn flush(&mut self) -> Result<(), Fat32Error> {
        state::with_open_file(self.id, |inner| inner.flush())
    }

    /// Gets the file size in bytes.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::IoError`] if seeking fails.
    pub fn size(&mut self) -> Result<u64, Fat32Error> {
        state::with_open_file(self.id, |inner| inner.len())
    }

    /// Gets the metadata of the file, which follow the file whatever has become of its path.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::IoError`] if the filesystem lost track of the file.
    pub fn stat(&mut self) -> Result<Stat, Fat32Error> {
        let info = state::with_open_file(self.id, |inner| inner.stat())?;
        Ok(Stat::new(info.size, info.is_dir, info.atime, info.mtime, info.ctime).with_ino(info.ino))
    }

    /// Truncates the file at the current position.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::ReadOnly`] if file is not open for writing.
    /// - [`Fat32Error::IoError`] on truncate failure.
    pub fn truncate(&mut self) -> Result<(), Fat32Error> {
        if !self.can_write {
            return Err(Fat32Error::ReadOnly);
        }
        let position: u64 = self.position;
        state::with_open_file(self.id, |inner| {
            inner.seek(SeekFrom::Start(position))?;
            inner.truncate()
        })
    }

    /// Reads the entire file contents into a newly allocated `Vec`.
    ///
    /// Seeks to the beginning of the file, then reads until EOF. After
    /// returning, the file position is at the end of the data that was read.
    ///
    /// # Returns
    ///
    /// A `Vec<u8>` containing the file contents.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::PermissionDenied`] if file is not open for reading.
    /// - [`Fat32Error::OutOfMemory`] if the file size exceeds addressable memory.
    /// - [`Fat32Error::IoError`] on read failure.
    pub fn read_to_vec(&mut self) -> Result<Vec<u8>, Fat32Error> {
        if !self.can_read {
            return Err(Fat32Error::PermissionDenied);
        }
        let buf: Vec<u8> = state::with_open_file(self.id, |inner| {
            let file_size: u64 = inner.seek(SeekFrom::End(0))?;
            inner.seek(SeekFrom::Start(0))?;

            let buf_size: usize =
                usize::try_from(file_size).map_err(|_| Fat32Error::OutOfMemory)?;
            let mut buf: Vec<u8> = alloc::vec![0u8; buf_size];
            let mut total_read: usize = 0;

            while total_read < buf.len() {
                let n: usize = inner.read(&mut buf[total_read..])?;
                if n == 0 {
                    break;
                }
                total_read += n;
            }

            buf.truncate(total_read);
            Ok(buf)
        })?;
        self.position = buf.len() as u64;
        Ok(buf)
    }
}

impl core::fmt::Debug for File {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("File")
            .field("id", &self.id)
            .field("writable", &self.is_writable())
            .finish_non_exhaustive()
    }
}

impl Drop for File {
    fn drop(&mut self) {
        // The file is closed, and stops being counted as open, once its last handle is dropped.
        state::close_file(self.id);
    }
}

impl ReadOnlyFile {
    /// Creates a file handle.
    ///
    /// # Parameters
    ///
    /// - `inner`: The underlying read-only FAT file handle.
    /// - `mount_id`: The mount that the file is opened from.
    pub(super) fn new(inner: ReadOnlyFatFile<'static>, mount_id: MountId) -> Self {
        Self {
            inner: ManuallyDrop::new(inner),
            mount_id,
        }
    }

    /// Returns the mount that the file is opened from.
    pub(crate) fn mount_id(&self) -> MountId {
        self.mount_id
    }

    /// Reads data from the file.
    ///
    /// # Parameters
    ///
    /// - `buf`: The buffer to read data into.
    ///
    /// # Returns
    ///
    /// The number of bytes read, or 0 at EOF.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::IoError`] on read failure.
    pub fn read(&mut self, buf: &mut [u8]) -> Result<usize, Fat32Error> {
        state::with_storage_lock(|| self.inner.read(buf))
    }

    /// Seeks to a position in the file.
    ///
    /// A position past the end of the file is clamped to the end of the file.
    ///
    /// # Parameters
    ///
    /// - `whence`: Seek mode (`SEEK_SET`, `SEEK_CUR`, or `SEEK_END`).
    /// - `offset`: Offset in bytes.
    ///
    /// # Returns
    ///
    /// The new file position.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::InvalidArgument`] if `whence` is invalid or offset is negative for
    ///   `SEEK_SET`.
    /// - [`Fat32Error::InvalidPath`] if the target position is negative or too large for a FAT
    ///   file.
    /// - [`Fat32Error::IoError`] if seeking fails.
    pub fn seek(&mut self, whence: i32, offset: i64) -> Result<u64, Fat32Error> {
        let pos: SeekFrom = seek_from(whence, offset)?;
        state::with_storage_lock(|| self.inner.seek(pos))
    }

    /// Gets the file size in bytes.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::IoError`] if the filesystem lost track of the file.
    pub fn size(&mut self) -> Result<u64, Fat32Error> {
        state::with_storage_lock(|| self.inner.len())
    }

    /// Gets the metadata of the file.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::IoError`] if the filesystem lost track of the file.
    pub fn stat(&mut self) -> Result<Stat, Fat32Error> {
        let info = state::with_storage_lock(|| self.inner.stat())?;
        Ok(Stat::new(info.size, info.is_dir, info.atime, info.mtime, info.ctime).with_ino(info.ino))
    }
}

impl core::fmt::Debug for ReadOnlyFile {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("ReadOnlyFile").finish_non_exhaustive()
    }
}

impl Drop for ReadOnlyFile {
    fn drop(&mut self) {
        state::with_storage_lock(|| {
            // SAFETY: `inner` is wrapped in `ManuallyDrop` and is dropped exactly once here while
            // holding the same lock that serializes every other FAT filesystem operation. The file
            // is not counted as open, so there is nothing else to undo.
            unsafe { ManuallyDrop::drop(&mut self.inner) };
        });
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Converts the arguments of a POSIX `lseek()` into a seek position.
///
/// # Parameters
///
/// - `whence`: Seek mode (`SEEK_SET`, `SEEK_CUR`, or `SEEK_END`).
/// - `offset`: Offset in bytes.
///
/// # Errors
///
/// - [`Fat32Error::InvalidArgument`] if `whence` is invalid or offset is negative for `SEEK_SET`.
fn seek_from(whence: i32, offset: i64) -> Result<SeekFrom, Fat32Error> {
    match whence {
        file_seek::SEEK_SET => {
            if offset < 0 {
                return Err(Fat32Error::InvalidArgument);
            }
            Ok(SeekFrom::Start(offset as u64))
        },
        file_seek::SEEK_CUR => Ok(SeekFrom::Current(offset)),
        file_seek::SEEK_END => Ok(SeekFrom::End(offset)),
        _ => Err(Fat32Error::InvalidArgument),
    }
}
