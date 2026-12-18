// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use ::sysapi::{
    ffi::c_int,
    time::timespec,
};
use ::syslog::trace_syscall;
use sysapi::{
    errno::__errno_location,
    sys_types::clockid_t,
};

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Gets the resolution of the specified clock.
///
/// # Parameters
///
/// - `clock_id`: The clock ID.
/// - `res`: The structure where the resolution is stored.
///
/// # Returns
///
/// Upon successful completion, `clock_getres()` returns zero. Otherwise, it returns `-1` and sets
/// `errno` to indicate the error.
///
/// # Safety
///
/// This function is unsafe because:
/// - It may dereference raw pointers.
/// - It may access global variables.
///
/// It is safe to call this function if and only if the following conditions are met:
/// - `res` is null or points to memory that is valid for writes of a `timespec` structure, which
///   may be uninitialized.
/// - This function is not called by multiple threads at the same time.
///
#[trace_syscall]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn clock_getres(clock_id: clockid_t, res: *mut timespec) -> c_int {
    // Get the resolution in a local structure.
    let mut resolution: timespec = timespec::default();
    let mut output: Option<&mut timespec> = if res.is_null() {
        None
    } else {
        Some(&mut resolution)
    };

    // Get clock resolution and parse the result.
    match crate::time::clock_getres(clock_id, &mut output) {
        // System call succeeded.
        Ok(()) => {
            // The structure may be uninitialized, so write the result without forming a reference
            // to the structure.
            if !res.is_null() {
                ::core::ptr::write(res, resolution);
            }
            0
        },
        // System call failed.
        Err(error) => {
            ::syslog::warn!(
                "clock_getres(): failed (clock_id={:?}, has_res={}, error={:?})",
                clock_id,
                !res.is_null(),
                error
            );
            *__errno_location() = error.code.get();
            -1
        },
    }
}
