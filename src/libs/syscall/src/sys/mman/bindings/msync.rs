// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

#[cfg(feature = "syscall")]
use crate::{
    errno::__errno_location,
    sys::mman,
};
#[cfg(any(feature = "syscall", test))]
use ::sys::error::ErrorCode;
#[cfg(feature = "syscall")]
use ::sys::mm::VirtualAddress;
#[cfg(any(feature = "syscall", test))]
use ::sysapi::ffi::c_int;
#[cfg(feature = "syscall")]
use ::sysapi::ffi::c_void;
#[cfg(any(feature = "syscall", test))]
use ::sysapi::sys_mman::msync_flags::{
    MS_ASYNC,
    MS_INVALIDATE,
    MS_SYNC,
};
#[cfg(feature = "syscall")]
use ::sysapi::sys_types::c_size_t;

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Validates the flags supplied to the `msync()` binding.
///
/// POSIX requires `flags` to specify exactly one synchronization mode, `MS_ASYNC` or `MS_SYNC`,
/// optionally combined with `MS_INVALIDATE`. Any other combination, including no synchronization
/// mode at all or unknown bits, is rejected.
///
/// # Parameters
///
/// - `flags`: Synchronization flags supplied by the caller.
///
/// # Returns
///
/// Returns `Ok(())` if `flags` is a valid combination, otherwise the `ErrorCode` to report via
/// `errno`.
///
#[cfg(any(feature = "syscall", test))]
fn validate_msync_flags(flags: c_int) -> Result<(), ErrorCode> {
    // Reject any bit outside the set of recognized flags.
    const KNOWN: c_int = MS_ASYNC | MS_INVALIDATE | MS_SYNC;
    if flags & !KNOWN != 0 {
        return Err(ErrorCode::InvalidArgument);
    }

    // Exactly one synchronization mode must be requested.
    let mode: c_int = flags & (MS_ASYNC | MS_SYNC);
    if mode != MS_ASYNC && mode != MS_SYNC {
        return Err(ErrorCode::InvalidArgument);
    }

    Ok(())
}

///
/// # Description
///
/// Synchronizes the whole pages containing any part of the address range that starts at `addr` and
/// spans `length` bytes with their backing store. This is a cancellation point.
///
/// The bytes of shared mappings of files in the range that the process changed are written back to
/// their files. Other mappings are anonymous memory, or private copies of files, which have nothing
/// to write back.
///
/// # Parameters
///
/// - `addr`: Start address of the region to synchronize.
/// - `length`: Number of bytes to synchronize.
/// - `flags`: Synchronization flags (`MS_ASYNC`, `MS_SYNC`, and optionally `MS_INVALIDATE`).
///
/// # Returns
///
/// On success, returns `0`. On failure, returns `-1` and sets `errno` to indicate the error:
/// - `EINVAL`: `flags` is invalid, or `addr` is not a multiple of the page size.
/// - `ENOMEM`: the range extends past the end of the address space, or some page in the range is
///   not mapped.
/// - Any error of `pwrite()`, such as `EIO` or `ENOSPC`: changes could not be written back. They
///   are written back again by the next synchronization.
///
/// # Safety
///
/// This function is unsafe because it may modify `errno`. It is safe to call provided that access
/// to `errno` is synchronized with other threads that may modify it.
///
/// # Known Limitations (Nanvix)
///
/// - `MS_ASYNC` writes the changes back before returning, as `MS_SYNC` does.
/// - `MS_INVALIDATE` has no effect: a mapping never sees changes of its file made after `mmap()`.
///
#[cfg(feature = "syscall")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn msync(addr: *mut c_void, length: c_size_t, flags: c_int) -> c_int {
    crate::pthread::testcancel();

    if let Err(code) = validate_msync_flags(flags) {
        unsafe {
            *__errno_location() = code.get();
        }
        return -1;
    }

    match super::validate_lock_range(addr as usize, length) {
        Ok(None) => 0,
        Ok(Some((addr, length))) => {
            let addr: VirtualAddress = VirtualAddress::from_raw_value(addr);
            match crate::pthread::testcancel_if_interrupted(mman::msync(addr, length)) {
                Ok(()) => 0,
                Err(error) => {
                    unsafe {
                        *__errno_location() = error.code.get();
                    }
                    -1
                },
            }
        },
        Err(code) => {
            unsafe {
                *__errno_location() = code.get();
            }
            -1
        },
    }
}

//==================================================================================================
// Tests
//==================================================================================================

#[cfg(all(test, feature = "std"))]
mod tests;
