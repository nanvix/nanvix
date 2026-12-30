// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Mappings of files.
//!
//! Nanvix maps a file in user space, by copying it: [`mmap_file()`] maps zeroed anonymous pages,
//! reads the file into them, and then gives them the protection of the mapping. A private mapping
//! is then anonymous memory like any other: writes to it never reach the file, and it does not see
//! later changes of the file.
//!
//! A shared mapping is coherent within the process only. The map of memory segments holds runs of
//! it (see [`FileMapping`]) next to its pages, with a snapshot of the bytes of the file, so that
//! [`write_back()`] writes back the bytes that the process changed: `msync()` does, `munmap()` and
//! `mremap()` do for the pages that they unmap, and so do the exit of the process, also with its
//! last thread (see [`sync_shared_mappings_at_exit()`]), and its image replacement (see
//! [`sync_shared_mappings()`]). The child of `fork()` resets the snapshots of its copies of the
//! mappings (see [`reset_in_child()`]), so that each process writes back the changes that it makes.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    rpc::SignalMaskGuard,
    safe::{
        mem::segment::MemorySegment,
        RawFileDescriptor,
    },
    sys::mman::{
        file::{
            check_access,
            check_file_type,
            check_range,
            check_shared_access,
            FileMapping,
            SharedFile,
        },
        segments::Segment,
        syscalls::{
            lock_segments,
            mmap::{
                mmap,
                mmap_object,
            },
            mprotect::mprotect,
            munmap::munmap,
            LockedSegments,
            Segments,
        },
        MemoryMapProtectionFlags,
    },
};
use ::alloc::{
    collections::BTreeMap,
    sync::Arc,
};
use ::arch::mem::{
    PAGE_ALIGNMENT,
    PAGE_SIZE,
};
use ::config::{
    fds::MAX_OPEN_FDS,
    memory_layout::{
        USER_MMAP_END_RAW,
        USER_MMAP_SIZE,
    },
};
use ::core::{
    ops::Range,
    slice,
    sync::atomic::{
        AtomicUsize,
        Ordering,
    },
};
use ::spin::{
    Mutex,
    MutexGuard,
};
use ::sys::{
    config::memory_layout::USER_MMAP_BASE,
    error::{
        Error,
        ErrorCode,
    },
    mm::{
        Address,
        MemoryObjectIdentifier,
        VirtualAddress,
    },
};
use ::sysapi::{
    fcntl::file_control_request::{
        F_DUPFD_CLOEXEC,
        F_GETFL,
    },
    ffi::c_int,
    sys_mman::prot_flags::{
        PROT_READ,
        PROT_WRITE,
    },
    sys_stat,
    sys_types::{
        c_size_t,
        mode_t,
        off_t,
    },
    unistd::STDERR_FILENO,
};

//==================================================================================================
// Constants
//==================================================================================================

/// Largest number of bytes of a file that one read into a mapping requests.
const READ_CHUNK_SIZE: usize = 1 << 20;

/// Lowest descriptor that the duplicate of the descriptor of a shared mapping takes, so that it
/// stays clear of the low descriptors that programs expect `open()` to return, unless none is free
/// from it below the soft limit on open files (see [`share_file()`]).
const SHARED_FILE_MIN_FD: c_int = MAX_OPEN_FDS / 2;

/// Largest number of changed bytes that a write-back copies at once, into a buffer on its stack, so
/// that it never allocates memory: it runs as the process exits, which a signal handler may do.
const WRITE_BACK_CHUNK_SIZE: usize = 512;

//==================================================================================================
// Global Variables
//==================================================================================================

/// Number of files that shared mappings write back to. A write-back returns at once while it is
/// zero, without taking any lock.
static SHARED_FILES: AtomicUsize = AtomicUsize::new(0);

/// Lock that serializes the write-backs of shared mappings (see [`write_back()`]).
static WRITE_BACK: Mutex<()> = Mutex::new(());

//==================================================================================================
// Structures
//==================================================================================================

/// Guard of [`WRITE_BACK`], which keeps the signals that the calling thread could catch blocked
/// until the lock is released.
struct WriteBackGuard {
    /// Guard of the lock. It is declared first so that it is dropped first.
    _guard: MutexGuard<'static, ()>,
    /// Guard of the signal mask of the calling thread.
    _signal_mask: SignalMaskGuard,
}

/// Bytes of a shared mapping that a write-back copied, and writes to its file.
struct ChangedBytes {
    /// Address of the first byte.
    address: VirtualAddress,
    /// Number of bytes.
    count: usize,
    /// Duplicate of the descriptor of the file that the bytes are written to.
    fd: c_int,
    /// Offset in the file of the first byte.
    offset: u64,
}

//==================================================================================================
// Trait Implementations
//==================================================================================================

impl Drop for SharedFile {
    /// Closes the duplicate of the descriptor, which no run of a shared mapping uses anymore, once
    /// no write-back runs, as write-backs use the descriptor without a reference to the file, so
    /// that none is left in the child of a `fork()`. The runs are dropped with the map of memory
    /// segments unlocked, as closing a descriptor takes the descriptor cache, which comes before
    /// the map in the lock order.
    fn drop(&mut self) {
        let _writer: Result<WriteBackGuard, Error> = lock_write_back();
        if let Err(_error) = crate::unistd::close(self.fd()) {
            ::syslog::warn!("drop(): failed to close (fd={}, error={_error:?})", self.fd());
        }
        SHARED_FILES.fetch_sub(1, Ordering::Relaxed);
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Maps a regular file or a shared-memory object. The mapping covers the bytes of the file from
/// `offset`, in as many whole pages as `length` spans.
///
/// The pages of the mapping of a regular file hold the bytes that the file has when this function
/// runs, and zeros past the end of the file, and later changes of the file are not visible in them.
/// Writes to a private mapping never reach the file. The bytes of a shared mapping that the process
/// changes are written back to the file (see [`write_back()`]).
///
/// The mapping of a shared-memory object maps its memory (see [`map_object()`]): a shared mapping
/// sees the changes of the object at once, and a private one sees them until it writes the page.
///
/// # Parameters
///
/// - `length`: Length of the mapping in bytes, which is rounded up to a multiple of the page size.
/// - `prot`: Protection of the mapping.
/// - `shared`: Whether the mapping is shared.
/// - `fd`: Descriptor of the file, which must be open for reading. The mapping does not use it once
///   this function returns, so it may be closed.
/// - `offset`: Offset in the file of the first byte of the mapping, which must be a multiple of the
///   page size.
///
/// # Returns
///
/// On success, this function returns the base address of the mapping. On failure, it returns an
/// `Error` indicating the reason for the failure, and nothing is mapped.
///
/// # Errors
///
/// - [`ErrorCode::InvalidArgument`]: `offset` is negative or not page-aligned, or `length`
///   cannot be rounded up.
/// - [`ErrorCode::ValueOverflow`]: The mapping ends past the largest offset of a file.
/// - [`ErrorCode::BadFile`]: `fd` is not an open descriptor, or the mapping is shared, `fd` is
///   open for writing, and the duplicate of `fd` that the mapping writes back through cannot be
///   resolved.
/// - [`ErrorCode::NoSuchDevice`]: `fd` refers to neither a regular file nor a shared-memory object,
///   or the file ended before the size that `fstat()` reported for it, as when it shrank while it
///   was read.
/// - [`ErrorCode::PermissionDenied`]: `fd` is not open for reading, or the mapping is shared and
///   writable, and `fd` is not open for writing.
/// - Any error of `mmap()`, `pread()`, `mprotect()`, or `fcntl(F_DUPFD_CLOEXEC)`, and for a
///   shared-memory object, any error of [`map_object()`], such as
///   [`ErrorCode::NoSuchDeviceOrAddress`] for a mapping past its last page.
///
pub fn mmap_file(
    length: usize,
    prot: MemoryMapProtectionFlags,
    shared: bool,
    fd: RawFileDescriptor,
    offset: off_t,
) -> Result<VirtualAddress, Error> {
    ::syslog::trace!(
        "mmap_file(): length={length}, prot={prot:?}, shared={shared}, fd={fd}, offset={offset}"
    );

    let aligned_length: usize = ::sys::mm::align_up(length, PAGE_ALIGNMENT).ok_or_else(|| {
        let reason: &str = "align_up overflow";
        ::syslog::warn!("mmap_file(): {reason} (length={length})");
        Error::new(ErrorCode::InvalidArgument, reason)
    })?;
    if let Err(error) = check_range(offset, length) {
        ::syslog::warn!("mmap_file(): {} (length={length}, offset={offset})", error.reason);
        return Err(error);
    }
    let mut status: sys_stat::stat = sys_stat::stat::default();
    crate::sys::stat::fstat(fd, &mut status)?;
    if sys_stat::file_type::S_TYPEISSHM(status.st_mode) {
        return map_object(aligned_length, prot, shared, fd, offset);
    }
    // A shared mapping that may be written writes back through a duplicate of the descriptor, which
    // is closed if a step fails, as the last reference to it is then dropped.
    let file: Option<Arc<SharedFile>> = match check_file(fd, status.st_mode, shared, prot)? {
        true => Some(share_file(fd)?),
        false => None,
    };

    // Map zeroed pages that can be written, read the file into them, give them the protection of
    // the mapping, and then record a shared mapping, so that the child of a fork() meanwhile never
    // inherits a run whose pages may be written. The pages are unmapped if a step fails.
    let writable: MemoryMapProtectionFlags =
        MemoryMapProtectionFlags::try_from(PROT_READ | PROT_WRITE)?;
    let base: VirtualAddress = mmap(aligned_length, writable)?;
    let filled: Result<(), Error> = read_file(base, aligned_length, fd, offset)
        .and_then(|count| match shared {
            // The snapshot of the run is copied while the pages can be read.
            true => run(base, aligned_length, offset, file, count).map(Some),
            false => Ok(None),
        })
        .and_then(|run| {
            if prot != writable {
                mprotect(base, aligned_length, prot)?;
            }
            run.map_or(Ok(()), record)
        });
    if let Err(error) = filled {
        ::syslog::warn!(
            "mmap_file(): failed to fill mapping (base={base:?}, length={aligned_length}, \
             fd={fd}, offset={offset}, error={error:?})"
        );
        if let Err(_error) = munmap(base, aligned_length) {
            ::syslog::warn!("mmap_file(): failed to unmap (base={base:?}, error={_error:?})");
        }
        return Err(error);
    }

    Ok(base)
}

///
/// # Description
///
/// Maps a shared-memory object. The mapping asks `vfsd` for the memory object of `fd` and for the
/// right to map it, and maps the memory object: a shared mapping shares its pages with every process
/// that maps them, and a private one copies them on write.
///
/// # Errors
///
/// - [`ErrorCode::PermissionDenied`]: The mapping is shared and writable, and `fd` is not open for
///   writing.
/// - [`ErrorCode::NoSuchDeviceOrAddress`]: The mapping extends past the last page of the object.
/// - [`ErrorCode::BadFile`]: Another thread closed `fd` meanwhile.
/// - Any error of the request to `vfsd`, or of [`mmap_object()`].
///
fn map_object(
    length: usize,
    prot: MemoryMapProtectionFlags,
    shared: bool,
    fd: RawFileDescriptor,
    offset: off_t,
) -> Result<VirtualAddress, Error> {
    let (object, writable): (MemoryObjectIdentifier, bool) = crate::shm::map_request(fd)?;
    if shared && !writable && (c_int::from(prot) & PROT_WRITE) != 0 {
        let reason: &str = "descriptor is not open for writing";
        ::syslog::warn!("map_object(): {reason} (fd={fd}, prot={prot:?})");
        return Err(Error::new(ErrorCode::PermissionDenied, reason));
    }
    // The offset is a multiple of the page size that is not negative (see `check_range()`). No
    // object is larger than the region where processes map memory, so a mapping from an offset no
    // lower than the size of the region, such as one that takes no `usize`, starts past the last
    // page of its object.
    let first: usize = usize::try_from(offset)
        .ok()
        .filter(|offset| *offset < USER_MMAP_SIZE)
        .ok_or_else(|| {
            let reason: &str = "mapping starts past the object";
            ::syslog::warn!("map_object(): {reason} (fd={fd}, offset={offset})");
            Error::new(ErrorCode::NoSuchDeviceOrAddress, reason)
        })?
        / PAGE_SIZE;
    // The memory object is gone only if another thread closed the last descriptor of the object,
    // which was unlinked, after `vfsd` answered.
    mmap_object(length, prot, shared, object, first, writable).map_err(|error| {
        if error.code != ErrorCode::NoSuchEntry {
            return error;
        }
        let reason: &str = "descriptor was closed";
        ::syslog::warn!("map_object(): {reason} (fd={fd}, object={object:?})");
        Error::new(ErrorCode::BadFile, reason)
    })
}

///
/// # Description
///
/// Writes back the changes of every shared mapping of a file, before the process replaces its
/// image, which unmaps them. A failure is only logged, as replacing the image cannot report it.
///
pub fn sync_shared_mappings() {
    let end: VirtualAddress = VirtualAddress::from_raw_value(USER_MMAP_END_RAW);
    if let Err(_error) = write_back(USER_MMAP_BASE, end) {
        ::syslog::warn!("sync_shared_mappings(): failed to write back (error={_error:?})");
    }
}

///
/// # Description
///
/// Writes back the changes of every shared mapping of a file, before the process exits, also with
/// its last thread, which unmaps them. The signals that the calling thread could catch are blocked
/// first, and stay blocked until the process exits, so that no handler changes a mapping once it is
/// written back: the caller must exit. A failure is only logged, as exiting cannot report it.
///
/// Nothing is written back in a signal handler that interrupted its thread while it held the heap
/// or the request state, which only that thread can release, as `fork()` checks too: the write-back
/// could wait forever for them, or at the fork gate for a `fork()` that waits for them. This is
/// checked whenever there is a mapping to write back, as another thread may map one meanwhile.
///
pub fn sync_shared_mappings_at_exit() {
    match SignalMaskGuard::block_all() {
        // The guard would restore the signal mask when it is dropped.
        Ok(signal_mask) => ::core::mem::forget(signal_mask),
        Err(_error) => {
            ::syslog::warn!("sync_shared_mappings_at_exit(): failed to block signals ({_error:?})")
        },
    }
    if SHARED_FILES.load(Ordering::Relaxed) == 0 {
        return;
    }
    if ::sysalloc::heap_held_by_caller()
        || ::sysalloc::tda::is_on_own_stack(::sys::ipc::request_states_holder())
    {
        ::syslog::warn!("sync_shared_mappings_at_exit(): lock holder interrupted, skipping");
        return;
    }
    sync_shared_mappings();
}

///
/// # Description
///
/// Writes back to their files the bytes of the shared mappings in a range that differ from their
/// snapshot, that is, those that the process changed, and updates their snapshot. Only the bytes
/// that changed are written, so that those that another mapping of a file, or the other process
/// after `fork()`, changed and wrote back are not overwritten.
///
/// The bytes are copied with the map of memory segments locked, and written with the map unlocked:
/// the map comes after the descriptor cache in the lock order (see `crate::fork_handlers`), so a
/// thread that holds it may not write to a file. A lock of their own serializes the write-backs,
/// so that two of them never write bytes in the reverse order of that in which they copied them.
/// Its holders block the signals that they could catch, and `fork()` does not take it, so that it
/// never waits for their I/O: the child releases it (see [`reset_in_child()`]).
///
/// # Parameters
///
/// - `start`: Start address of the range.
/// - `end`: End address of the range (exclusive).
///
/// # Returns
///
/// On success, empty is returned. On failure, the first error is returned instead. The bytes that
/// could not be written back keep their snapshot, so that a later write-back writes them again.
///
pub(super) fn write_back(start: VirtualAddress, end: VirtualAddress) -> Result<(), Error> {
    if SHARED_FILES.load(Ordering::Relaxed) == 0 {
        return Ok(());
    }

    let _writer: WriteBackGuard = lock_write_back()?;
    let mut buffer: [u8; WRITE_BACK_CHUNK_SIZE] = [0; WRITE_BACK_CHUNK_SIZE];
    let mut result: Result<(), Error> = Ok(());
    let mut cursor: VirtualAddress = start;
    while let Some(changes) = copy_changes(cursor, end, &mut buffer)? {
        // The search resumes past these bytes, even if they cannot be written, so that it ends.
        cursor = address(changes.address, changes.count);
        let bytes: &[u8] = &buffer[..changes.count];
        let (written, outcome): (usize, Result<(), Error>) =
            write_all(changes.fd, bytes, changes.offset);
        // The bytes that were written are recorded even if the others were not, so that a later
        // write-back does not write them again over those that another mapping wrote meanwhile.
        if written != 0 {
            mark_written(&changes, &bytes[..written])?;
        }
        if let Err(error) = outcome {
            ::syslog::warn!(
                "write_back(): failed to write (address={:?}, error={error:?})",
                changes.address
            );
            result = result.and(Err(error));
        }
    }

    result
}

///
/// # Description
///
/// Writes back the changes of the shared mappings of files in a range whose pages are about to be
/// unmapped. A failure is only logged, as unmapping cannot report it. Returns a guard that keeps
/// the signals that the calling thread could catch blocked, for the caller to drop once the pages
/// are unmapped, so that no handler changes them in between, or `None` if no mapping writes back.
///
pub(super) fn write_back_before_unmap(
    start: VirtualAddress,
    end: VirtualAddress,
) -> Option<SignalMaskGuard> {
    if SHARED_FILES.load(Ordering::Relaxed) == 0 {
        return None;
    }
    let signal_mask: Option<SignalMaskGuard> = SignalMaskGuard::block_all().ok();
    if let Err(_error) = write_back(start, end) {
        ::syslog::warn!("write_back_before_unmap(): failed (start={start:?}, error={_error:?})");
    }
    signal_mask
}

///
/// # Description
///
/// Releases, in the child of `fork()`, the lock of the write-backs, which a thread of the parent
/// may have held, and resets the snapshots of the shared mappings to the bytes that their pages
/// hold, so that the child writes back only the changes that it makes.
///
pub(super) fn reset_in_child(segments: &mut Segments) {
    if WRITE_BACK.is_locked() {
        // SAFETY: the thread that held the lock does not exist in the child.
        unsafe { WRITE_BACK.force_unlock() };
    }

    let Segments { mapped, files, .. } = segments;
    for (base, mapping) in files.iter_mut() {
        if mapping.file().is_some() {
            let read = |at: usize, bytes: &mut [u8]| read_page(mapped, address(*base, at), bytes);
            if let Err(_error) = mapping.reset(read) {
                ::syslog::warn!("reset_in_child(): failed to reset (base={base:?}, {_error:?})");
            }
        }
    }
}

///
/// # Description
///
/// Returns the runs of shared mappings in a map that hold pages of the range from `start` to `end`.
///
pub(super) fn overlapping(
    files: &BTreeMap<VirtualAddress, FileMapping>,
    start: VirtualAddress,
    end: VirtualAddress,
) -> impl Iterator<Item = &FileMapping> {
    let first: VirtualAddress = files
        .range(..=start)
        .next_back()
        .map_or(start, |(base, _)| *base);
    files
        .range(first..end)
        .map(|(_, mapping)| mapping)
        .filter(move |mapping| address(mapping.base(), mapping.capacity()) > start)
}

///
/// # Description
///
/// Checks that a descriptor, whose file has the mode `mode`, refers to a regular file, and that it
/// gives the access that a mapping needs. Returns whether the mapping is shared and the descriptor
/// is open for writing, so that the mapping may be written, and written back.
///
fn check_file(
    fd: RawFileDescriptor,
    mode: mode_t,
    shared: bool,
    prot: MemoryMapProtectionFlags,
) -> Result<bool, Error> {
    // The type of the file is checked first, as `fcntl()` rejects some descriptors, such as those
    // of sockets, that `fstat()` reports.
    check_file_type(mode)
        .and_then(|()| crate::fcntl::fcntl(fd, F_GETFL, None))
        .and_then(|status_flags| {
            check_access(status_flags)?;
            match shared {
                true => check_shared_access(status_flags, c_int::from(prot)),
                false => Ok(false),
            }
        })
        .inspect_err(|_error| {
            ::syslog::warn!("check_file(): {} (fd={fd}, error={_error:?})", _error.reason);
        })
}

/// Duplicates the descriptor of a shared mapping, for the mapping to write back through.
fn share_file(fd: RawFileDescriptor) -> Result<Arc<SharedFile>, Error> {
    let result: Result<c_int, Error> =
        crate::fcntl::fcntl(fd, F_DUPFD_CLOEXEC, Some(SHARED_FILE_MIN_FD));
    let duplicate: c_int = match result {
        // No descriptor is free from the usual minimum (`EMFILE`), or the soft limit on open files
        // is at or below it (`EINVAL`), so take the lowest free one above the standard streams.
        Err(error)
            if matches!(error.code, ErrorCode::TooManyOpenFiles | ErrorCode::InvalidArgument) =>
        {
            // That minimum is invalid only under a soft limit that leaves no descriptor above it.
            let low: c_int = STDERR_FILENO + 1;
            crate::fcntl::fcntl(fd, F_DUPFD_CLOEXEC, Some(low)).map_err(|error| {
                match error.code {
                    ErrorCode::InvalidArgument => {
                        Error::new(ErrorCode::TooManyOpenFiles, "no free fd")
                    },
                    _ => error,
                }
            })?
        },
        result => result?,
    };
    SHARED_FILES.fetch_add(1, Ordering::Relaxed);
    let file: Arc<SharedFile> = Arc::new(SharedFile::new(duplicate));
    // Resolve the duplicate now, which records it in the descriptor cache, so that resolving it
    // again to write back, which the exit of the process may do, replaces the record without
    // allocating memory. A duplicate that is not recorded, as when `vfsd` does not answer, fails
    // the mapping, which closes it with the last reference to the file.
    if crate::fdtable::resolve_result(duplicate)?.is_none() {
        let reason: &str = "cannot resolve duplicate descriptor";
        ::syslog::warn!("share_file(): {reason} (fd={fd}, duplicate={duplicate})");
        return Err(Error::new(ErrorCode::BadFile, reason));
    }
    Ok(file)
}

///
/// # Description
///
/// Reads a file into a mapping, from an offset, up to the end of the file or of the mapping. The
/// bytes of the mapping past the end of the file are left as they are.
///
/// # Parameters
///
/// - `base`: Base address of the mapping, which is readable and writable.
/// - `length`: Length of the mapping in bytes.
/// - `fd`: Descriptor of the file.
/// - `offset`: Offset in the file of the first byte of the mapping.
///
/// # Returns
///
/// On success, the number of bytes read is returned. On failure, an error is returned instead.
///
/// # Errors
///
/// - [`ErrorCode::NoSuchDevice`]: The file ended before the size that it had when this function
///   started, as when it shrank meanwhile.
/// - Any error of `fstat()` or `pread()`.
///
fn read_file(
    base: VirtualAddress,
    length: usize,
    fd: RawFileDescriptor,
    offset: off_t,
) -> Result<usize, Error> {
    // SAFETY: the caller mapped `length` bytes from `base`, readable and writable, and has not
    // handed the mapping out yet.
    let buffer: &mut [u8] =
        unsafe { slice::from_raw_parts_mut(base.into_raw_value() as *mut u8, length) };

    // The bytes of the file up to its current size are expected, so that a read that ends early,
    // as when the file shrinks meanwhile, fails the mapping rather than leaving zeros in place of
    // bytes that the file had.
    let mut status: sys_stat::stat = sys_stat::stat::default();
    crate::sys::stat::fstat(fd, &mut status)?;
    let expected: usize = usize::try_from(status.st_size.saturating_sub(offset).max(0))
        .unwrap_or(usize::MAX)
        .min(length);

    let mut filled: usize = 0;
    while filled < length {
        let end: usize = length.min(filled.saturating_add(READ_CHUNK_SIZE));
        let position: off_t = off_t::try_from(filled)
            .ok()
            .and_then(|filled| offset.checked_add(filled))
            .ok_or_else(|| Error::new(ErrorCode::ValueOverflow, "file offset overflow"))?;
        let count: c_size_t = crate::unistd::pread(fd, &mut buffer[filled..end], position)?;
        match usize::try_from(count) {
            // The file ends here.
            Ok(0) => break,
            Ok(count) if count <= end - filled => filled += count,
            _ => {
                let reason: &str = "invalid read count";
                ::syslog::warn!("read_file(): {reason} (fd={fd}, count={count})");
                return Err(Error::new(ErrorCode::InvalidMessage, reason));
            },
        }
    }
    if filled < expected {
        let reason: &str = "file ended before its size";
        ::syslog::warn!("read_file(): {reason} (fd={fd}, size={}, read={filled})", status.st_size);
        return Err(Error::new(ErrorCode::NoSuchDevice, reason));
    }

    Ok(filled)
}

///
/// # Description
///
/// Creates the run of a shared mapping whose pages hold `count` bytes of the file from `offset`,
/// with a snapshot of them if it writes back to `file`.
///
fn run(
    base: VirtualAddress,
    length: usize,
    offset: off_t,
    file: Option<Arc<SharedFile>>,
    count: usize,
) -> Result<FileMapping, Error> {
    let Some(file) = file else {
        return Ok(FileMapping::new(base, length));
    };
    let offset: u64 = u64::try_from(offset)
        .map_err(|_| Error::new(ErrorCode::InvalidArgument, "negative offset"))?;
    // SAFETY: the caller mapped `length` bytes from `base`, which can be read, and read `count` of
    // them.
    let bytes: &[u8] = unsafe { slice::from_raw_parts(base.into_raw_value() as *const u8, count) };
    FileMapping::writable(base, length, offset, file, bytes)
}

///
/// # Description
///
/// Records a run of a shared mapping in the map of memory segments.
///
fn record(mapping: FileMapping) -> Result<(), Error> {
    let mut segments: LockedSegments = lock_segments()?;
    segments.segments.files.insert(mapping.base(), mapping);
    Ok(())
}

///
/// # Description
///
/// Copies into a buffer the first bytes of the shared mappings in the range from `start` to `end`
/// that differ from their snapshot (see [`FileMapping::copy_changes()`]).
///
fn copy_changes(
    start: VirtualAddress,
    end: VirtualAddress,
    buffer: &mut [u8],
) -> Result<Option<ChangedBytes>, Error> {
    let mut locked: LockedSegments = lock_segments()?;
    let Segments { mapped, files, .. } = &mut *locked.segments;
    for mapping in overlapping(files, start, end) {
        let Some(file) = mapping.file() else {
            continue;
        };
        let base: VirtualAddress = mapping.base();
        let range: Range<usize> = start.into_raw_value().saturating_sub(base.into_raw_value())
            ..end.into_raw_value() - base.into_raw_value();
        let read = |at: usize, bytes: &mut [u8]| read_page(mapped, address(base, at), bytes);
        if let Some((at, count)) = mapping.copy_changes(range, buffer, read)? {
            return Ok(Some(ChangedBytes {
                address: address(base, at),
                count,
                fd: file.fd(),
                offset: mapping.file_offset(at),
            }));
        }
    }
    Ok(None)
}

/// Records that bytes that [`copy_changes()`] copied were written back, if the run of the shared
/// mapping that holds them is still in the map. While a write-back runs, no duplicate of a
/// descriptor is closed (see [`SharedFile`]), so its number identifies the file of the run.
fn mark_written(changes: &ChangedBytes, bytes: &[u8]) -> Result<(), Error> {
    let mut locked: LockedSegments = lock_segments()?;
    if let Some((base, mapping)) = locked
        .segments
        .files
        .range_mut(..=changes.address)
        .next_back()
    {
        let at: usize = changes.address.into_raw_value() - base.into_raw_value();
        if mapping.file().is_some_and(|file| file.fd() == changes.fd)
            && mapping.file_offset(at) == changes.offset
        {
            mapping.mark_written(at, bytes);
        }
    }
    Ok(())
}

/// Writes `bytes` to the file of a descriptor, from an offset. Returns how many of them were
/// written, and the error that stopped the writes, if any.
fn write_all(fd: c_int, bytes: &[u8], offset: u64) -> (usize, Result<(), Error>) {
    let mut written: usize = 0;
    while written < bytes.len() {
        let Some(position): Option<off_t> = u64::try_from(written)
            .ok()
            .and_then(|written| offset.checked_add(written))
            .and_then(|position| off_t::try_from(position).ok())
        else {
            return (written, Err(Error::new(ErrorCode::ValueOverflow, "file offset overflow")));
        };
        match crate::unistd::pwrite(fd, &bytes[written..], position).map(usize::try_from) {
            Ok(Ok(count)) if count != 0 && count <= bytes.len() - written => written += count,
            Ok(_) => return (written, Err(Error::new(ErrorCode::IoErr, "write made no progress"))),
            Err(error) => return (written, Err(error)),
        }
    }
    (written, Ok(()))
}

/// Copies bytes at an address of a mapped page into a slice (see [`MemorySegment::read()`]).
fn read_page(
    mapped: &mut BTreeMap<VirtualAddress, MemorySegment>,
    at: VirtualAddress,
    bytes: &mut [u8],
) -> Result<(), Error> {
    match mapped.range_mut(..=at).next_back() {
        Some((base, segment)) => segment.read(at.into_raw_value() - base.into_raw_value(), bytes),
        None => Err(Error::new(ErrorCode::BadAddress, "page is not mapped")),
    }
}

/// Returns the address at an offset from a base address.
fn address(base: VirtualAddress, offset: usize) -> VirtualAddress {
    VirtualAddress::from_raw_value(base.into_raw_value() + offset)
}

/// Locks [`WRITE_BACK`], yielding the processor while another thread holds it, which it may do
/// across file I/O.
fn lock_write_back() -> Result<WriteBackGuard, Error> {
    let signal_mask: SignalMaskGuard = SignalMaskGuard::block_all()?;
    loop {
        if let Some(_guard) = WRITE_BACK.try_lock() {
            return Ok(WriteBackGuard {
                _guard,
                _signal_mask: signal_mask,
            });
        }
        if let Err(_error) = ::sys::kcall::sched::__kcall_sched_yield() {
            ::syslog::warn!("lock_write_back(): failed to yield ({_error:?})");
        }
    }
}
