// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Crate Configuration
//==================================================================================================

#![cfg_attr(not(feature = "std"), no_std)]

//==================================================================================================
// Imports
//==================================================================================================

use ::syscall::{
    errno::__errno_location,
    sys::times,
};
use ::syslog::trace_syscall;
use sysapi::{
    sys_times::tms,
    sys_types::clock_t,
};

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Gets the current process times.
///
/// # Parameters
///
/// - `buffer`: Buffer to store the times.
///
/// # Returns
///
/// Upon successful completion, `times()` returns the elapsed time since an arbitrary point in the
/// past. Otherwise, it returns `-1`` and sets `errno` to indicate the error.
///
/// # Safety
///
/// This function is not safe because:
/// - It dereferences a raw pointer.
/// - It may access global variables.
///
/// It is safe to call this function if the following conditions are met:
/// - `buffer` is null or points to memory that is valid for writes of a `tms` structure, which may
///   be uninitialized.
/// - This function is not called from multiple threads at the same time.
///
#[unsafe(no_mangle)]
#[trace_syscall]
pub unsafe extern "C" fn times(buffer: *mut tms) -> clock_t {
    // Get the process times in a local structure.
    // NOTE: We provide same semantics of Linux: `buffer` can be a null pointer.
    let mut process_times: tms = tms {
        tms_utime: 0,
        tms_stime: 0,
        tms_cutime: 0,
        tms_cstime: 0,
    };
    let mut output: Option<&mut tms> = if buffer.is_null() {
        None
    } else {
        Some(&mut process_times)
    };

    // Get process times and parse the result.
    match times::times(&mut output) {
        // System call succeeded.
        Ok(clock) => {
            // The structure may be uninitialized, so write the result without forming a reference
            // to the structure.
            if !buffer.is_null() {
                ::core::ptr::write(buffer, process_times);
            }
            clock
        },
        // System call failed.
        Err(error) => {
            ::syslog::warn!(
                "times(): failed (has_buffer={}, error={:?})",
                !buffer.is_null(),
                error
            );
            *__errno_location() = error.code.get();
            -1 as clock_t
        },
    }
}
