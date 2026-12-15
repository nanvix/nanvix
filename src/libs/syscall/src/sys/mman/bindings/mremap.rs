// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    errno::__errno_location,
    sys::mman,
};
use ::sys::{
    error::ErrorCode,
    mm::{
        Address,
        VirtualAddress,
    },
};
use ::sysapi::{
    ffi::{
        c_int,
        c_void,
    },
    sys_mman::{
        mremap_flags::MREMAP_MAYMOVE,
        MAP_FAILED,
    },
    sys_types::c_size_t,
};
use ::syslog::trace_syscall;

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Resizes a memory mapping, and moves it if needed and allowed. The `mremap()` function resizes
/// the mapping that starts at `old_address` and spans `old_size` bytes to `new_size` bytes, both
/// rounded up to whole pages. Shrinking the mapping unmaps its pages past the new size. Growing it
/// maps zeroed pages right past its end, with the protection of its last page, if they are free.
/// Otherwise, if `flags` holds `MREMAP_MAYMOVE`, the mapping moves to a new address, keeping its
/// contents and protection, and its old pages are unmapped.
///
/// # Parameters
///
/// - `old_address`: Page-aligned start address of the mapping.
/// - `old_size`: Size of the mapping in bytes; must be greater than zero.
/// - `new_size`: New size of the mapping in bytes; must be greater than zero.
/// - `flags`: Either zero or `MREMAP_MAYMOVE`.
/// - Variadic: new address of the mapping, which only `MREMAP_FIXED` reads.
///
/// # Returns
///
/// On success, returns the start address of the resized mapping. On failure, returns `MAP_FAILED`,
/// leaves the mapping unchanged, and sets `errno` to indicate the error:
/// - `EINVAL`: `old_address` is not page-aligned, `old_size` or `new_size` is zero, `flags` holds a
///   flag other than `MREMAP_MAYMOVE`, or the mapping would grow and holds pages of a shared
///   mapping.
/// - `EFAULT`: a page of the range that starts at `old_address` and spans `old_size` bytes is not
///   mapped.
/// - `ENOMEM`: the mapping cannot grow in place and `MREMAP_MAYMOVE` is not set, or there is not
///   enough memory or virtual address space.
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
/// - Only mappings that `mmap()` made can be resized. Other memory, such as the heap, counts as not
///   mapped, and fails with `EFAULT`, as mappings that Linux cannot resize do.
/// - A private mapping of a file grows with zeroed pages, rather than with the bytes of the file,
///   and a range that holds pages of a shared mapping of a file fails to grow with `EINVAL`.
/// - `MREMAP_FIXED` and `MREMAP_DONTUNMAP` are not supported, and fail with `EINVAL`.
/// - A shared mapping can shrink, but not grow: the pages that it would gain, or the copies of its
///   pages if it moved, would not be shared with the processes that share it.
/// - A range that spans several adjacent mappings is resized as a single mapping.
/// - Moving a mapping copies its pages, so it needs memory for the old and the new pages at once,
///   and writes that other threads make to the mapping during the call may be lost.
///
#[unsafe(no_mangle)]
#[trace_syscall]
pub unsafe extern "C" fn mremap(
    old_address: *mut c_void,
    old_size: c_size_t,
    new_size: c_size_t,
    flags: c_int,
    _args: ...
) -> *mut c_void {
    let failed: *mut c_void = MAP_FAILED.cast::<c_void>();

    // Check for unsupported flags. Only MREMAP_FIXED reads the variadic new address.
    let may_move: bool = match flags {
        0 => false,
        MREMAP_MAYMOVE => true,
        _ => {
            ::syslog::warn!(
                "mremap(): unsupported flags (old_address={old_address:?}, flags={flags:#x})"
            );
            unsafe {
                *__errno_location() = ErrorCode::InvalidArgument.get();
            }
            return failed;
        },
    };

    // Resize the mapping and check for errors. A size that does not fit in a `usize` cannot be
    // rounded up to whole pages either, so it is rejected as one that is too large.
    let old_base: VirtualAddress = VirtualAddress::from_raw_value(old_address as usize);
    let old_size: usize = usize::try_from(old_size).unwrap_or(usize::MAX);
    let new_size: usize = usize::try_from(new_size).unwrap_or(usize::MAX);
    match mman::mremap(old_base, old_size, new_size, may_move) {
        Ok(new_base) => new_base.into_raw_value() as *mut c_void,
        Err(error) => {
            ::syslog::warn!(
                "mremap(): failed (old_address={old_address:?}, old_size={old_size}, \
                 new_size={new_size}, flags={flags:#x}, error={error:?})"
            );
            unsafe {
                *__errno_location() = error.code.get();
            }
            failed
        },
    }
}
