// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Checks of the arguments of `mmap()` that only a mapping of a file has, and bookkeeping of the
//! shared mappings of files.

//==================================================================================================
// Imports
//==================================================================================================

use crate::sys::mman::segments::{
    split_capacities,
    Segment,
};
use ::alloc::{
    boxed::Box,
    sync::Arc,
    vec::Vec,
};
use ::arch::mem::PAGE_SIZE;
use ::core::ops::Range;
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    mm::VirtualAddress,
};
use ::sysapi::{
    fcntl::file_access_mode::{
        O_ACCMODE,
        O_RDONLY,
        O_RDWR,
    },
    ffi::c_int,
    sys_mman::prot_flags::PROT_WRITE,
    sys_stat::file_type::S_ISREG,
    sys_types::{
        mode_t,
        off_t,
    },
};

//==================================================================================================
// Structures
//==================================================================================================

/// File that a shared mapping writes back to, through a duplicate of the descriptor that `mmap()`
/// was given, which stays open while a page of the mapping is mapped, or a write-back uses it: the
/// duplicate is closed when the file is dropped.
#[derive(Debug)]
pub(crate) struct SharedFile {
    /// Duplicate of the descriptor.
    fd: c_int,
}

///
/// # Description
///
/// A run of pages of a shared mapping of a file. A map of runs, keyed by base address, describes
/// the shared mappings next to the map of the memory segments that holds their pages.
///
/// A run keeps a snapshot of the bytes of the file that it covers, as the process last read or
/// wrote them, so that only its bytes that differ from it are written back. It covers the bytes up
/// to the end of the file when the file was mapped: the bytes past it are never written back.
///
#[derive(Debug)]
pub(crate) struct FileMapping {
    /// Base address of the run.
    base: VirtualAddress,
    /// Size of the run in bytes, which is a multiple of the page size.
    capacity: usize,
    /// Offset in the file of the first byte of the run.
    offset: u64,
    /// File that the run writes back to, or `None` if the descriptor of the mapping is not open for
    /// writing, so that the pages of the run may never be written.
    file: Option<Arc<SharedFile>>,
    /// Snapshot of the bytes of the file that the run covers, in a buffer per page, so that
    /// splitting the run moves buffers rather than bytes. It is empty if the run has no file.
    snapshot: Vec<Box<[u8]>>,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl SharedFile {
    /// Creates a file that is written through `fd`.
    pub(crate) fn new(fd: c_int) -> Self {
        Self { fd }
    }

    /// Returns the descriptor through which the file is written.
    pub(crate) fn fd(&self) -> c_int {
        self.fd
    }
}

impl FileMapping {
    /// Creates a run of `capacity` bytes at `base` of a shared mapping that may never be written.
    pub(crate) fn new(base: VirtualAddress, capacity: usize) -> Self {
        Self {
            base,
            capacity,
            offset: 0,
            file: None,
            snapshot: Vec::new(),
        }
    }

    /// Creates a run of `capacity` bytes at `base` of a shared mapping that writes back to `file`,
    /// which covers the bytes of the file from `offset`, and whose snapshot holds `bytes`.
    pub(crate) fn writable(
        base: VirtualAddress,
        capacity: usize,
        offset: u64,
        file: Arc<SharedFile>,
        bytes: &[u8],
    ) -> Result<Self, Error> {
        let mut snapshot: Vec<Box<[u8]>> = Vec::new();
        reserve(&mut snapshot, bytes.len().div_ceil(PAGE_SIZE))?;
        for page in bytes.chunks(PAGE_SIZE) {
            let mut copy: Vec<u8> = Vec::new();
            reserve(&mut copy, page.len())?;
            copy.extend_from_slice(page);
            snapshot.push(copy.into_boxed_slice());
        }
        Ok(Self {
            base,
            capacity,
            offset,
            file: Some(file),
            snapshot,
        })
    }

    /// Returns the file that the run writes back to, or `None` if its pages may never be written.
    pub(crate) fn file(&self) -> Option<&Arc<SharedFile>> {
        self.file.as_ref()
    }

    /// Returns the offset in the file of the byte of the run at `at`, relative to its base.
    pub(crate) fn file_offset(&self, at: usize) -> u64 {
        self.offset
            .saturating_add(u64::try_from(at).unwrap_or(u64::MAX))
    }

    ///
    /// # Description
    ///
    /// Copies into a buffer the first bytes of the file in a range of the run that differ from the
    /// snapshot, as many of them as follow each other in one page and fit in the buffer.
    ///
    /// # Parameters
    ///
    /// - `range`: Range of bytes to look into, relative to the base of the run.
    /// - `buffer`: Buffer that receives the bytes at its start.
    /// - `read`: Copies the bytes of the run at an offset, relative to its base, into a slice.
    ///
    /// # Returns
    ///
    /// On success, the offset of the bytes, relative to the base of the run, and their number are
    /// returned, or `None` if no byte of the range differs from the snapshot. On failure, an error
    /// is returned instead.
    ///
    pub(crate) fn copy_changes(
        &self,
        range: Range<usize>,
        buffer: &mut [u8],
        mut read: impl FnMut(usize, &mut [u8]) -> Result<(), Error>,
    ) -> Result<Option<(usize, usize)>, Error> {
        let end: usize = range.end.min(self.snapshot_len());
        let mut at: usize = range.start;
        while at < end && !buffer.is_empty() {
            // The bytes are compared in chunks that fit in the buffer and lie in one page.
            let in_page: usize = at % PAGE_SIZE;
            let chunk_end: usize = (at - in_page + PAGE_SIZE).min(end).min(at + buffer.len());
            let chunk: &mut [u8] = &mut buffer[..chunk_end - at];
            read(at, chunk)?;
            let snapshot: &[u8] = &self.snapshot[at / PAGE_SIZE][in_page..in_page + chunk.len()];
            if let Some(first) = chunk.iter().zip(snapshot).position(|(new, old)| new != old) {
                let count: usize = chunk[first..]
                    .iter()
                    .zip(&snapshot[first..])
                    .take_while(|(new, old)| new != old)
                    .count();
                chunk.copy_within(first..first + count, 0);
                return Ok(Some((at + first, count)));
            }
            at = chunk_end;
        }
        Ok(None)
    }

    /// Records that `bytes`, which lie in one page, were written back from offset `at` of the run,
    /// relative to its base, if the run covers all of them, so that they are written back again
    /// only once they change.
    pub(crate) fn mark_written(&mut self, at: usize, bytes: &[u8]) {
        let in_page: usize = at % PAGE_SIZE;
        if let Some(snapshot) = self
            .snapshot
            .get_mut(at / PAGE_SIZE)
            .and_then(|page| page.get_mut(in_page..in_page.checked_add(bytes.len())?))
        {
            snapshot.copy_from_slice(bytes);
        }
    }

    /// Sets the snapshot to the bytes that the pages of the run hold, which `read` copies from an
    /// offset of the run into a slice, so that only the changes made from then on are written back.
    /// Fails with the last error of `read`, and the pages it could not read keep their snapshot.
    pub(crate) fn reset(
        &mut self,
        mut read: impl FnMut(usize, &mut [u8]) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let mut result: Result<(), Error> = Ok(());
        for (index, page) in self.snapshot.iter_mut().enumerate() {
            if let Err(error) = read(index * PAGE_SIZE, &mut page[..]) {
                result = Err(error);
            }
        }
        result
    }

    /// Returns the number of bytes of the file that the snapshot holds: all of its pages but the
    /// last are whole.
    fn snapshot_len(&self) -> usize {
        self.snapshot
            .last()
            .map_or(0, |last| (self.snapshot.len() - 1) * PAGE_SIZE + last.len())
    }
}

//==================================================================================================
// Trait Implementations
//==================================================================================================

impl Segment for FileMapping {
    fn base(&self) -> VirtualAddress {
        self.base
    }

    fn capacity(&self) -> usize {
        self.capacity
    }

    fn split_off(&mut self, at: VirtualAddress) -> Result<Self, Error> {
        let (head, tail): (usize, usize) = split_capacities(self.base, self.capacity, at)?;

        // Each part moves its pages of the snapshot, if any, into a vector with room for them only,
        // allocated before a page moves, so that splitting a run never copies its bytes, nor keeps
        // room for the pages that it gives away, and a failure leaves the run unchanged.
        let kept: usize = (head / PAGE_SIZE).min(self.snapshot.len());
        let mut head_pages: Vec<Box<[u8]>> = Vec::new();
        let mut snapshot: Vec<Box<[u8]>> = Vec::new();
        reserve(&mut head_pages, kept)?;
        reserve(&mut snapshot, self.snapshot.len() - kept)?;
        snapshot.extend(self.snapshot.drain(kept..));
        head_pages.append(&mut self.snapshot);
        self.snapshot = head_pages;
        self.capacity = head;

        Ok(FileMapping {
            base: at,
            capacity: tail,
            offset: self.file_offset(head),
            file: self.file.clone(),
            snapshot,
        })
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Checks the range of a file that a mapping covers.
///
/// # Parameters
///
/// - `offset`: Offset in the file of the first byte of the mapping.
/// - `length`: Length of the mapping in bytes.
///
/// # Returns
///
/// On success, empty is returned. On failure, an error is returned instead.
///
/// # Errors
///
/// - [`ErrorCode::InvalidArgument`]: `offset` is negative, or it is not a multiple of the page size.
/// - [`ErrorCode::ValueOverflow`]: The mapping ends past the largest offset of a file.
///
pub(crate) fn check_range(offset: off_t, length: usize) -> Result<(), Error> {
    let page_size: u64 = u64::try_from(PAGE_SIZE).unwrap_or(u64::MAX);
    let start: u64 = match u64::try_from(offset) {
        Ok(start) if start.is_multiple_of(page_size) => start,
        _ => {
            return Err(Error::new(
                ErrorCode::InvalidArgument,
                "offset is negative or not page-aligned",
            ))
        },
    };

    // A file has no byte past the largest value of `off_t`.
    match u64::try_from(length)
        .ok()
        .and_then(|length| start.checked_add(length))
    {
        Some(end) if end <= off_t::MAX.unsigned_abs() => Ok(()),
        _ => Err(Error::new(ErrorCode::ValueOverflow, "mapping ends past the largest file offset")),
    }
}

///
/// # Description
///
/// Checks that a file can be mapped: only a regular file can.
///
/// # Parameters
///
/// - `mode`: Mode of the file, as `fstat()` reports it.
///
/// # Returns
///
/// On success, empty is returned. On failure, an error is returned instead.
///
/// # Errors
///
/// - [`ErrorCode::NoSuchDevice`]: The file is not a regular file.
///
pub(crate) fn check_file_type(mode: mode_t) -> Result<(), Error> {
    if S_ISREG(mode) {
        Ok(())
    } else {
        Err(Error::new(ErrorCode::NoSuchDevice, "file is not a regular file"))
    }
}

///
/// # Description
///
/// Checks that a descriptor gives the access that a mapping of its file needs: it must be open for
/// reading.
///
/// # Parameters
///
/// - `status_flags`: Status flags of the descriptor, as `fcntl(F_GETFL)` reports them.
///
/// # Returns
///
/// On success, empty is returned. On failure, an error is returned instead.
///
/// # Errors
///
/// - [`ErrorCode::PermissionDenied`]: The descriptor is not open for reading.
///
pub(crate) fn check_access(status_flags: c_int) -> Result<(), Error> {
    match status_flags & O_ACCMODE {
        O_RDONLY | O_RDWR => Ok(()),
        _ => Err(Error::new(ErrorCode::PermissionDenied, "descriptor is not open for reading")),
    }
}

///
/// # Description
///
/// Checks that a descriptor gives the access that a shared mapping of its file needs, besides that
/// which [`check_access()`] checks: it must be open for writing if the mapping is writable.
///
/// # Parameters
///
/// - `status_flags`: Status flags of the descriptor, as `fcntl(F_GETFL)` reports them.
/// - `prot`: Protection of the mapping.
///
/// # Returns
///
/// On success, whether the descriptor is open for writing is returned. On failure, an error is
/// returned instead.
///
/// # Errors
///
/// - [`ErrorCode::PermissionDenied`]: The mapping is writable, and the descriptor is not open for
///   writing.
///
pub(crate) fn check_shared_access(status_flags: c_int, prot: c_int) -> Result<bool, Error> {
    let writable: bool = (status_flags & O_ACCMODE) == O_RDWR;
    if !writable && (prot & PROT_WRITE) != 0 {
        return Err(Error::new(ErrorCode::PermissionDenied, "descriptor is not open for writing"));
    }
    Ok(writable)
}

/// Reserves room for `count` more elements in a vector of a snapshot.
fn reserve<T>(vector: &mut Vec<T>, count: usize) -> Result<(), Error> {
    vector
        .try_reserve_exact(count)
        .map_err(|_| Error::new(ErrorCode::OutOfMemory, "cannot allocate snapshot"))
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(all(test, feature = "std"))]
mod tests;
