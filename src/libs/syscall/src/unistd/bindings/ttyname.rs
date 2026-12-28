// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use super::ttyname_r::ttyname_r;
use crate::errno::__errno_location;
use ::core::ptr::{
    addr_of_mut,
    null_mut,
};
use ::sysapi::{
    ffi::{
        c_char,
        c_int,
    },
    sys_types::c_size_t,
};
use ::syslog::trace_syscall;

//==================================================================================================
// Constants
//==================================================================================================

/// Size of the buffer that [`ttyname`] returns, which holds the longest terminal name.
const NAME_SIZE: c_size_t = 32;

//==================================================================================================
// Global State
//==================================================================================================

/// Buffer that [`ttyname`] returns.
static mut NAME_BUFFER: [c_char; NAME_SIZE as usize] = [0; NAME_SIZE as usize];

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Returns the pathname of the terminal associated with file descriptor `fd`, as [`ttyname_r`]
/// stores it, in a buffer that the next call overwrites.
///
/// # Parameters
///
/// - `fd`: File descriptor expected to refer to a terminal.
///
/// # Returns
///
/// The pathname of the terminal, or a null pointer with `errno` set to `EBADF` if `fd` is not a
/// valid descriptor, or to `ENOTTY` if it does not refer to a terminal.
///
/// # Safety
///
/// This function is unsafe because it modifies global state. It is not thread-safe.
///
#[trace_syscall]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ttyname(fd: c_int) -> *mut c_char {
    let buf: *mut c_char = addr_of_mut!(NAME_BUFFER).cast::<c_char>();
    // SAFETY: `buf` points to `NAME_SIZE` writable bytes.
    match unsafe { ttyname_r(fd, buf, NAME_SIZE) } {
        0 => buf,
        error => {
            // SAFETY: `__errno_location()` returns a valid pointer to the `errno` of the thread.
            unsafe { *__errno_location() = error };
            null_mut()
        },
    }
}
