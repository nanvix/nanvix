// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Mappings of files.
//!
//! Nanvix maps a file in user space, by copying it: [`mmap_file()`] maps zeroed anonymous pages,
//! reads the file into them, and then gives them the protection of the mapping. A private mapping
//! is then anonymous memory like any other: writes to it never reach the file, and it does not see
//! later changes of the file.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    safe::RawFileDescriptor,
    sys::mman::{
        file::{
            check_access,
            check_file_type,
            check_range,
        },
        syscalls::{
            mmap::mmap,
            mprotect::mprotect,
            munmap::munmap,
        },
        MemoryMapProtectionFlags,
    },
};
use ::arch::mem::PAGE_ALIGNMENT;
use ::core::slice;
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    mm::{
        Address,
        VirtualAddress,
    },
};
use ::sysapi::{
    fcntl::file_control_request::F_GETFL,
    sys_mman::prot_flags::{
        PROT_READ,
        PROT_WRITE,
    },
    sys_stat,
    sys_types::{
        c_size_t,
        off_t,
    },
};

//==================================================================================================
// Constants
//==================================================================================================

/// Largest number of bytes of a file that one read into a mapping requests.
const READ_CHUNK_SIZE: usize = 1 << 20;

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Maps a regular file privately. The mapping covers the bytes of the file from `offset`, in as
/// many whole pages as `length` spans. Its pages hold the bytes that the file has when this function
/// runs, and zeros past the end of the file. Writes to the mapping never reach the file, and later
/// changes of the file are not visible in the mapping.
///
/// # Parameters
///
/// - `length`: Length of the mapping in bytes, which is rounded up to a multiple of the page size.
/// - `prot`: Protection of the mapping.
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
/// - [`ErrorCode::InvalidArgument`]: `offset` is negative or not page-aligned, or `length` cannot be
///   rounded up.
/// - [`ErrorCode::ValueOverflow`]: The mapping ends past the largest offset of a file.
/// - [`ErrorCode::BadFile`]: `fd` is not an open descriptor.
/// - [`ErrorCode::NoSuchDevice`]: `fd` does not refer to a regular file, or to one that positional
///   reads do not reach, such as those of hostfs.
/// - [`ErrorCode::PermissionDenied`]: `fd` is not open for reading.
/// - Any error of `mmap()`, `pread()`, or `mprotect()`.
///
pub fn mmap_file(
    length: usize,
    prot: MemoryMapProtectionFlags,
    fd: RawFileDescriptor,
    offset: off_t,
) -> Result<VirtualAddress, Error> {
    ::syslog::trace!("mmap_file(): length={length}, prot={prot:?}, fd={fd}, offset={offset}");

    let aligned_length: usize = ::sys::mm::align_up(length, PAGE_ALIGNMENT).ok_or_else(|| {
        let reason: &str = "align_up overflow";
        ::syslog::warn!("mmap_file(): {reason} (length={length})");
        Error::new(ErrorCode::InvalidArgument, reason)
    })?;
    if let Err(error) = check_range(offset, length) {
        ::syslog::warn!("mmap_file(): {} (length={length}, offset={offset})", error.reason);
        return Err(error);
    }
    check_file(fd)?;

    // Map zeroed pages that can be written, read the file into them, and then give them the
    // protection of the mapping. The pages are unmapped if a step fails.
    let writable: MemoryMapProtectionFlags =
        MemoryMapProtectionFlags::try_from(PROT_READ | PROT_WRITE)?;
    let base: VirtualAddress = mmap(aligned_length, writable)?;
    let filled: Result<(), Error> = read_file(base, aligned_length, fd, offset).and_then(|()| {
        if prot == writable {
            Ok(())
        } else {
            mprotect(base, aligned_length, prot)
        }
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
/// Checks that a descriptor refers to a regular file, and that it is open for reading.
///
/// # Parameters
///
/// - `fd`: Descriptor to check.
///
/// # Returns
///
/// On success, empty is returned. On failure, an error is returned instead.
///
fn check_file(fd: RawFileDescriptor) -> Result<(), Error> {
    // The type of the file is checked first, as `fcntl()` rejects some descriptors, such as those
    // of sockets, that `fstat()` reports.
    let mut status: sys_stat::stat = sys_stat::stat::default();
    crate::sys::stat::fstat(fd, &mut status)?;
    check_file_type(status.st_mode)
        .and_then(|()| crate::fcntl::fcntl(fd, F_GETFL, None))
        .and_then(check_access)
        .inspect_err(|_error| {
            ::syslog::warn!("check_file(): {} (fd={fd}, error={_error:?})", _error.reason);
        })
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
/// On success, empty is returned. On failure, an error is returned instead.
///
/// # Errors
///
/// - [`ErrorCode::NoSuchDevice`]: The file ended before the size that it had when this function
///   started, as positional reads report for the files of a file system that they do not reach,
///   such as hostfs.
/// - Any error of `fstat()` or `pread()`.
///
fn read_file(
    base: VirtualAddress,
    length: usize,
    fd: RawFileDescriptor,
    offset: off_t,
) -> Result<(), Error> {
    // SAFETY: the caller mapped `length` bytes from `base`, readable and writable, and has not
    // handed the mapping out yet.
    let buffer: &mut [u8] =
        unsafe { slice::from_raw_parts_mut(base.into_raw_value() as *mut u8, length) };

    // The bytes of the file up to its current size are expected, so that a file system that reports
    // the end of the file at once, rather than reading it, is not mistaken for an empty file.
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

    Ok(())
}
