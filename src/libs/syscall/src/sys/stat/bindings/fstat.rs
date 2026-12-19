// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use ::sysapi::{
    errno::__errno_location,
    sys_stat,
};
use ::syslog::trace_syscall;
use sysapi::ffi::c_int;

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Safety
///
/// This function has undefined behavior if buf points to an invalid memory location. The memory
/// that `buf` points to may be uninitialized.
///
#[unsafe(no_mangle)]
#[trace_syscall]
pub unsafe extern "C" fn fstat(fd: c_int, buf: *mut sys_stat::stat) -> c_int {
    let mut status: sys_stat::stat = sys_stat::stat::default();
    match crate::sys::stat::fstat(fd, &mut status) {
        Ok(_) => {
            // The buffer may be uninitialized, so write the result without forming a reference to
            // the buffer.
            ::core::ptr::write(buf, status);
            0
        },
        Err(error) => {
            ::syslog::trace!("fstat(): failed (fd={}, buf={:p}, error={:?})", fd, buf, error);
            *__errno_location() = error.code.get();
            -1
        },
    }
}
