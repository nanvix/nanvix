// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::errno::__errno_location;
use ::sys::error::ErrorCode;
use ::sysapi::{
    ffi::{
        c_int,
        c_void,
    },
    limits::GETENTROPY_MAX,
    sys_types::size_t,
};
use ::syslog::trace_libcall;

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Fills a buffer with random data. The `getentropy()` function fills the buffer pointed to by
/// `buffer` with `length` bytes of random data suitable for seeding cryptographically secure
/// random number generators. The data comes from the kernel's cryptographically secure
/// pseudo-random number generator, which is seeded with entropy from the host and reseeded after
/// a snapshot restore.
///
/// # Parameters
///
/// - `buffer`: Pointer to the buffer where the random data will be stored. The buffer must be
///   large enough to hold `length` bytes of data.
/// - `length`: Number of bytes of random data to generate and store in the buffer. This value
///   must not exceed `GETENTROPY_MAX`.
///
/// # Returns
///
/// The `getentropy()` function returns `0` on success. On error, it returns `-1` and sets `errno`
/// to indicate the error:
/// - `EINVAL`: `buffer` is null or `length` exceeds `GETENTROPY_MAX`.
/// - `EFAULT`: `buffer` is not writable.
/// - `EIO`: the kernel has no entropy to draw from.
///
/// # Safety
///
/// This function is unsafe because it may dereference raw pointers and modify global state.
///
/// It is safe to call this function if and only if all the following conditions are met:
/// - `buffer` points to a valid memory location of at least `length` bytes.
/// - `buffer` remains valid and writable for the duration of the function call.
/// - `buffer` is properly aligned for byte access.
/// - Access to `errno` is synchronized with other threads that may modify it.
///
#[trace_libcall]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn getentropy(buffer: *mut c_void, length: size_t) -> c_int {
    // Check arguments.
    if buffer.is_null() || length > GETENTROPY_MAX {
        ::syslog::warn!("getentropy(): invalid argument (buffer={buffer:?}, length={length:?})");
        *__errno_location() = ErrorCode::InvalidArgument.get();
        return -1;
    }

    // Fill the buffer. It may be uninitialized, so it is passed on as a raw pointer rather than as
    // a slice.
    match unsafe { ::sys::kcall::pm::__kcall_getentropy_raw(buffer.cast::<u8>(), length) } {
        Ok(()) => 0,
        Err(error) => {
            ::syslog::warn!("getentropy(): failed (error={error:?})");
            *__errno_location() = error.code.get();
            -1
        },
    }
}
