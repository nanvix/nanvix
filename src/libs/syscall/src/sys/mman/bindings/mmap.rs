// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    errno::__errno_location,
    sys::mman::{
        self,
        MemoryMapFlags,
        MemoryMapProtectionFlags,
    },
};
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
    ffi::c_int,
    sys_mman::MAP_FAILED,
    sys_types::{
        c_size_t,
        off_t,
    },
};
use ::syslog::trace_syscall;

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Maps files or devices into memory. The `mmap()` function creates a new mapping in the virtual
/// address space of the calling process. The starting address for the new mapping is selected by
/// the system unless the `MAP_FIXED` flag is used.  The mapping can control page protections via
/// `prot` and mapping behavior via `flags`.
///
/// # Parameters
///
/// - `addr`: Address hint for the mapping. If `NULL`, the system chooses the address.
/// - `length`: Length in bytes of the mapping; must be greater than zero.
/// - `prot`: Desired memory protection of the mapping; bitwise OR of flags such as `PROT_NONE`,
///   `PROT_READ`, `PROT_WRITE`, and `PROT_EXEC`.
/// - `flags`: Determines the type of mapping; typically includes one of `MAP_PRIVATE` or
///   `MAP_SHARED` and may include `MAP_FIXED` and `MAP_ANONYMOUS`.
/// - `fd`: Descriptor of the file to map, or `-1` for an anonymous mapping.
/// - `offset`: Offset in the file of the first byte of the mapping, which must be a multiple of the
///   page size. It is ignored for anonymous mappings.
///
/// # Returns
///
/// On success, returns a pointer to the mapped area. On failure, returns `MAP_FAILED` and sets
/// `errno` to indicate the error:
/// - `EINVAL`: `length` is zero, `prot` or `flags` is invalid or not supported, or `offset` is
///   negative or not a multiple of the page size.
/// - `EBADF`: `flags` does not hold `MAP_ANONYMOUS`, and `fd` is not an open descriptor.
/// - `ENODEV`: `fd` refers to neither a regular file nor a shared-memory object, or the file shrank
///   while `mmap()` read it.
/// - `ENXIO`: the mapping of a shared-memory object extends past its last page.
/// - `EACCES`: `fd` is not open for reading, or `flags` holds `MAP_SHARED`, `prot` holds
///   `PROT_WRITE`, and `fd` is not open for writing.
/// - `EOVERFLOW`: the mapping ends past the largest offset of a file.
/// - `EMFILE`: `flags` holds `MAP_SHARED`, `fd` is open for reading and writing, and no descriptor
///   above the standard streams is free below the soft limit on open files (see below).
/// - `ENOMEM`: there is not enough memory or virtual address space.
///
/// # Safety
///
/// This function is unsafe because it may modify global state.
///
/// It is safe to call this function if and only if the following conditions are met:
/// - Access to `errno` is synchronized with other threads that may modify it.
///
/// # Known Limitations (Nanvix)
///
/// - A file is mapped by copying it: the mapping holds the bytes that the file has when `mmap()`
///   reads it, and zeros past the end of the file, in the rest of its last page and in its pages
///   wholly past the end of the file, which do not raise `SIGBUS` when touched.
/// - A shared mapping of a file is coherent within the calling process only: other processes, and
///   reads and writes of the file, do not see its changes until they are written back, and it does
///   not see later changes of the file, nor those of another mapping of it. The bytes that the
///   process changed are written back to the file by `msync()`, by `munmap()` and `mremap()` for
///   the pages that they unmap, when the process exits, also with its last thread, and when it
///   replaces its image, but not when a signal terminates it, nor those that other threads change
///   while it exits, nor when a signal handler that interrupted an allocation or a request of its
///   thread calls `_exit()` or ends the last thread. Only the bytes that the file had when it was
///   mapped are written back.
/// - After `fork()`, the parent and the child each have a copy of a shared mapping of a file, and
///   each one writes back the bytes that it changes, the child only those that it changes after
///   `fork()`. A byte that both change holds in the file the value that was written back last.
/// - A shared mapping of a file that may be written keeps a copy of the bytes of the file, to tell
///   the bytes that changed, and writes them back through a duplicate of `fd` with `FD_CLOEXEC`
///   set, the lowest free descriptor at or above 1024 (`MAX_OPEN_FDS / 2`), which it closes once
///   its last page is unmapped. The program must not close or replace that descriptor: closing it
///   makes the write-backs fail, and replacing it, with `dup2()` or `dup3()`, or by closing it and
///   reusing its number, redirects them to another file, whose descriptor the mapping then closes.
///   If none is free from 1024 below the soft `RLIMIT_NOFILE`, the duplicate is the lowest free
///   descriptor above the standard streams instead, which may be one that the program expects
///   `open()` to return.
///   The child of a `fork()` that ran while another thread mapped the file, or unmapped the last
///   page of the mapping, keeps the duplicate open until it exits or replaces its image.
/// - A mapping of a shared-memory object maps its memory: a shared one shares it with every process
///   that maps it shared, and a private one copies it on write. Its pages past the end of an object
///   that shrinks keep their memory rather than raising `SIGBUS` when touched. `mremap()` grows a
///   private one with zeroed pages, and fails to grow a shared one with `EINVAL`.
/// - A shared anonymous mapping is shared only with the children of `fork()`, which inherit it:
///   other processes cannot map its pages. `mremap()` cannot grow it, and fails with `EINVAL`.
/// - `MAP_FIXED` is not supported.
/// - The `addr` argument is always ignored.
/// - For anonymous mappings, `fd` must be `-1`.
/// - Flags other than `MAP_PRIVATE`, `MAP_SHARED`, `MAP_FIXED`, and `MAP_ANONYMOUS` are ignored.
/// - `mremap()` grows a private mapping of a file with zeroed pages, rather than with the bytes of
///   the file, and it fails to grow a shared mapping of a file with `EINVAL`.
///
#[unsafe(no_mangle)]
#[trace_syscall]
pub unsafe extern "C" fn mmap(
    addr: *mut u8,
    length: c_size_t,
    prot: c_int,
    flags: c_int,
    fd: c_int,
    offset: off_t,
) -> *mut u8 {
    // Check if mapping length is invalid.
    if length == 0 {
        ::syslog::warn!(
            "mmap(): invalid mapping length (addr={addr:?}, length={length}), prot={prot}, \
             flags={flags}, fd={fd}, offset={offset})"
        );
        unsafe {
            *__errno_location() = ErrorCode::InvalidArgument.get();
        }
        return MAP_FAILED;
    }

    // Attempt to convert length.
    let length: usize = match TryFrom::try_from(length) {
        Ok(length) => length,
        Err(error) => {
            ::syslog::warn!(
                "mmap(): invalid mapping length (addr={addr:?}, length={length}), prot={prot}, \
                 flags={flags}, fd={fd}, offset={offset}), error={error:?}"
            );
            unsafe {
                *__errno_location() = ErrorCode::InvalidArgument.get();
            }
            return MAP_FAILED;
        },
    };

    // Check if address hint was provided.
    if !addr.is_null() {
        ::syslog::warn!(
            "mmap(): address hint is not supported and will be ignored (addr={addr:?}, \
             length={length}, prot={prot}, flags={flags}, fd={fd}, offset={offset})"
        );
    }

    // Attempt to convert flags.
    let flags: MemoryMapFlags = match TryFrom::try_from(flags) {
        Ok(flags) => flags,
        Err(error) => {
            ::syslog::warn!(
                "mmap(): invalid flags (addr={addr:?}, length={length}, prot={prot}, \
                 flags={flags}, fd={fd}, offset={offset}), error={error:?}"
            );
            unsafe {
                *__errno_location() = ErrorCode::InvalidArgument.get();
            }
            return MAP_FAILED;
        },
    };

    // Check for unsupported flags.
    if let Some(reason) = unsupported(flags, fd) {
        ::syslog::warn!(
            "mmap(): {reason} (addr={addr:?}, length={length}, prot={prot}, flags={flags:?}, \
             fd={fd}, offset={offset})"
        );
        unsafe {
            *__errno_location() = ErrorCode::InvalidArgument.get();
        }
        return MAP_FAILED;
    }

    // Check for undefined behavior.
    if flags.is_anonymous() && offset != 0 {
        ::syslog::warn!(
            "mmap(): offset is ignored for anonymous memory mapping (addr={addr:?}, \
             length={length}, prot={prot}, flags={flags:?}, fd={fd}, offset={offset})"
        );
    }

    // Attempt to convert protection flags.
    let prot: MemoryMapProtectionFlags = match TryFrom::try_from(prot) {
        Ok(prot) => prot,
        Err(error) => {
            ::syslog::warn!(
                "mmap(): invalid protection flags (addr={addr:?}, length={length}, prot={prot}, \
                 flags={flags:?}, fd={fd}, offset={offset}), error={error:?}"
            );
            unsafe {
                *__errno_location() = ErrorCode::InvalidArgument.get();
            }
            return MAP_FAILED;
        },
    };

    // Map memory region and check for errors.
    let mapped: Result<VirtualAddress, Error> = if !flags.is_anonymous() {
        mman::mmap_file(length, prot, flags.is_shared(), fd, offset)
    } else if flags.is_shared() {
        mman::mmap_shared(length, prot)
    } else {
        mman::mmap(length, prot)
    };
    match mapped {
        Ok(virt_addr) => {
            ::syslog::trace!(
                "mmap(): success (addr={addr:?}, length={length}, prot={prot:?}, flags={flags:?}, \
                 fd={fd}, offset={offset}), virt_addr={virt_addr:?}"
            );
            virt_addr.into_raw_value() as *mut u8
        },
        Err(error) => {
            ::syslog::warn!(
                "mmap(): failed (addr={addr:?}, length={length}, prot={prot:?}, flags={flags:?}, \
                 fd={fd}, offset={offset}), error={error:?}"
            );
            unsafe {
                *__errno_location() = error.code.get();
            }
            MAP_FAILED
        },
    }
}

///
/// # Description
///
/// Determines whether `mmap()` supports a mapping.
///
/// # Parameters
///
/// - `flags`: Flags of the mapping.
/// - `fd`: Descriptor that the mapping names.
///
/// # Returns
///
/// The reason why the mapping is not supported, if it is not, or `None` otherwise.
///
fn unsupported(flags: MemoryMapFlags, fd: c_int) -> Option<&'static str> {
    if flags.is_fixed() {
        Some("fixed memory mapping is not supported")
    } else if flags.is_anonymous() && fd != -1 {
        Some("anonymous memory mapping with file descriptor is not supported")
    } else {
        None
    }
}
