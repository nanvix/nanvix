// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Open FAT filesystem file handles.
//!
//! This module provides [`File`], which can read and write and which is counted as open, and
//! [`ReadOnlyFile`], which can only read and which is not counted as open.

//==================================================================================================
// Imports
//==================================================================================================

use super::Stat;
use crate::{
    mount::MountId,
    state::{
        self,
        VfsState,
    },
};
use ::alloc::{
    string::String,
    vec::Vec,
};
use ::core::mem::ManuallyDrop;
use ::fat32::{
    Fat32Error,
    FatFile,
    ReadOnlyFatFile,
};
use ::sysapi::unistd::file_seek;

//==================================================================================================
// Structures
//==================================================================================================

/// An open file handle on a FAT filesystem.
///
/// Provides POSIX-like read, write, and seek operations.
///
/// # Lifetime
///
/// The `'static` lifetime on the inner `FatFile` is safe because the
/// FAT filesystem outlives the handle: a permanent mount is never
/// removed, and any other mount is not removed while it counts the
/// file as open, which it does from the moment that the file is
/// opened until the handle is dropped.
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
    /// The underlying FAT file handle.
    inner: ManuallyDrop<FatFile<'static>>,
    /// The mount that the file is opened from.
    mount_id: MountId,
    /// The path of the mount that counts this file as open, if the mount can be unmounted.
    tracked_mount: Option<String>,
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
    /// Creates a file handle, and counts the file as open if its mount can be unmounted.
    ///
    /// Taking the VFS state requires the caller to hold the VFS lock, so the file is counted in
    /// the critical section that opens it, before `unmount()` can check whether its mount has open
    /// files.
    ///
    /// # Parameters
    ///
    /// - `state`: The VFS state, whose lock the caller holds.
    /// - `inner`: The underlying FAT file handle.
    /// - `mount_id`: The mount that the file is opened from.
    /// - `tracked_mount`: The path of the mount that counts this file as open, if the mount can be
    ///   unmounted. The handle uncounts the file when it is dropped.
    pub(super) fn new(
        state: &mut VfsState,
        inner: FatFile<'static>,
        mount_id: MountId,
        tracked_mount: Option<String>,
    ) -> Self {
        if let Some(mount_path) = &tracked_mount {
            state.increment_open_count(mount_path);
        }
        Self {
            inner: ManuallyDrop::new(inner),
            mount_id,
            tracked_mount,
        }
    }

    /// Returns the mount that the file is opened from.
    pub(crate) fn mount_id(&self) -> MountId {
        self.mount_id
    }

    /// Returns true if this file supports writing.
    #[must_use]
    pub fn is_writable(&self) -> bool {
        state::with_storage_lock(|| self.inner.can_write())
    }

    /// Returns true if this file supports reading.
    #[must_use]
    pub fn is_readable(&self) -> bool {
        state::with_storage_lock(|| self.inner.can_read())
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
        state::with_storage_lock(|| self.inner.read(buf))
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
        state::with_storage_lock(|| self.inner.write(buf))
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
    /// - [`Fat32Error::IoError`] if seeking to an invalid position.
    pub fn seek(&mut self, whence: i32, offset: i64) -> Result<u64, Fat32Error> {
        let pos: ::fat32::SeekFrom = seek_from(whence, offset)?;
        state::with_storage_lock(|| self.inner.seek(pos))
    }

    /// Flushes any buffered data to the filesystem.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::IoError`] on flush failure.
    pub fn flush(&mut self) -> Result<(), Fat32Error> {
        state::with_storage_lock(|| self.inner.flush())
    }

    /// Gets the file size in bytes.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::IoError`] if seeking fails.
    pub fn size(&mut self) -> Result<u64, Fat32Error> {
        state::with_storage_lock(|| self.inner.len())
    }

    /// Gets the metadata of the file, which follow the file whatever has become of its path.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::IoError`] if the filesystem lost track of the file.
    pub fn stat(&mut self) -> Result<Stat, Fat32Error> {
        let info = state::with_storage_lock(|| self.inner.stat())?;
        Ok(Stat::new(info.size, info.is_dir, info.atime, info.mtime, info.ctime).with_ino(info.ino))
    }

    /// Truncates the file at the current position.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::ReadOnly`] if file is not open for writing.
    /// - [`Fat32Error::IoError`] on truncate failure.
    pub fn truncate(&mut self) -> Result<(), Fat32Error> {
        state::with_storage_lock(|| self.inner.truncate())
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
        state::with_storage_lock(|| {
            if !self.inner.can_read() {
                return Err(Fat32Error::PermissionDenied);
            }

            let file_size: u64 = self.inner.seek(::fat32::SeekFrom::End(0))?;
            self.inner.seek(::fat32::SeekFrom::Start(0))?;

            let buf_size: usize =
                usize::try_from(file_size).map_err(|_| Fat32Error::OutOfMemory)?;
            let mut buf: Vec<u8> = alloc::vec![0u8; buf_size];
            let mut total_read: usize = 0;

            while total_read < buf.len() {
                let n: usize = self.inner.read(&mut buf[total_read..])?;
                if n == 0 {
                    break;
                }
                total_read += n;
            }

            buf.truncate(total_read);
            Ok(buf)
        })
    }
}

impl core::fmt::Debug for File {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("File")
            .field("tracked_mount", &self.tracked_mount)
            .field("writable", &self.is_writable())
            .finish_non_exhaustive()
    }
}

impl Drop for File {
    fn drop(&mut self) {
        let inner: &mut ManuallyDrop<FatFile<'static>> = &mut self.inner;
        // The file stops being counted as open in the critical section that closes it.
        state::close_file(self.tracked_mount.as_deref(), || {
            // SAFETY: `inner` is wrapped in `ManuallyDrop` and is dropped exactly once here while
            // holding the same lock that serializes every other FAT filesystem operation.
            unsafe { ManuallyDrop::drop(inner) };
        });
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
        let pos: ::fat32::SeekFrom = seek_from(whence, offset)?;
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
fn seek_from(whence: i32, offset: i64) -> Result<::fat32::SeekFrom, Fat32Error> {
    match whence {
        file_seek::SEEK_SET => {
            if offset < 0 {
                return Err(Fat32Error::InvalidArgument);
            }
            Ok(::fat32::SeekFrom::Start(offset as u64))
        },
        file_seek::SEEK_CUR => Ok(::fat32::SeekFrom::Current(offset)),
        file_seek::SEEK_END => Ok(::fat32::SeekFrom::End(offset)),
        _ => Err(Fat32Error::InvalidArgument),
    }
}
