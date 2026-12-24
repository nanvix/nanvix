// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    errno::__errno_location,
    unistd,
};
use ::sys::error::ErrorCode;
use ::sysapi::{
    ffi::{
        c_int,
        c_void,
    },
    sys_types::{
        c_size_t,
        c_ssize_t,
        off_t,
    },
};
use ::syslog::trace_libcall;

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Writes data to a file descriptor. This is a cancellation point.
///
/// # Parameters
///
/// - `fd`: File descriptor.
/// - `buffer`: Buffer to write.
/// - `count`: Number of bytes to write.
/// - `offset`: Offset to write to.
///
/// # Returns
///
/// Upon successful completion, `pwrite()` returns the number of bytes written. Otherwise, it
/// returns `-1` and sets `errno` to indicate the error.
///
/// # Safety
///
/// The function is unsafe because:
/// - It may dereference pointers.
/// - It may access global variables.
///
/// It is safe to use this function if the following conditions are met:
/// - `buffer` points to a valid memory location.
/// - This function is not called from multiple threads at the same time.
///
#[trace_libcall]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pwrite(
    fd: c_int,
    buffer: *const c_void,
    count: c_size_t,
    offset: off_t,
) -> c_ssize_t {
    crate::pthread::testcancel();

    // Check if buffer is invalid.
    if buffer.is_null() {
        ::syslog::warn!(
            "pwrite(): invalid buffer (fd={fd:?}, buffer={buffer:?}, count={count:?}, \
             offset={offset:?})"
        );
        *__errno_location() = ErrorCode::InvalidArgument.get();
        return -1;
    }

    // Check if count is invalid.
    if count == 0 {
        ::syslog::warn!(
            "pwrite(): invalid count (fd={fd:?}, buffer={buffer:?}, count={count:?}, \
             offset={offset:?})"
        );
        *__errno_location() = ErrorCode::InvalidArgument.get();
        return -1;
    }

    // Attempt to write to the file descriptor and check for errors. The buffer may hold
    // uninitialized bytes, such as the padding of a structure, so it is passed on as a raw pointer
    // rather than as a slice.
    match crate::pthread::testcancel_if_interrupted(unsafe {
        unistd::pwrite_raw(fd, buffer.cast::<u8>(), count as usize, offset)
    }) {
        Ok(bytes_written) => bytes_written as c_ssize_t,
        Err(error) => {
            ::syslog::warn!(
                "pwrite(): {error:?}, (fd={fd:?}, buffer={buffer:?}, count={count:?}, \
                 offset={offset:?})"
            );
            *__errno_location() = error.code.get();
            -1
        },
    }
}
