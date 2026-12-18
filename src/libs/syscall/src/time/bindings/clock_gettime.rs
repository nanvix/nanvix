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
/// The `clock_gettime()` function shall return the current value of the specified clock `clock_id`.
///
/// # Parameters
///
/// - `clock_id`: The identifier of the clock to be used.
/// - `tp`: The structure where the time is stored.
///
/// # Returns
///
/// The `clock_gettime()` function shall return 0 upon successful completion. Otherwise, it shall
/// return -1 and set `errno` to indicate the error.
///
/// # Safety
///
/// This function is unsafe because it may deference raw pointers. The memory that `tp` points to
/// may be uninitialized.
///
#[trace_syscall]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn clock_gettime(clock_id: clockid_t, tp: *mut timespec) -> c_int {
    // Get the time in a local structure.
    let mut now: timespec = timespec::default();
    let mut output: Option<&mut timespec> = if tp.is_null() { None } else { Some(&mut now) };
    match crate::time::clock_gettime(clock_id, &mut output) {
        Ok(_) => {
            // The structure may be uninitialized, so write the result without forming a reference
            // to the structure.
            if !tp.is_null() {
                ::core::ptr::write(tp, now);
            }
            0
        },
        Err(error) => {
            ::syslog::warn!(
                "clock_gettime(): failed (clock_id={:?}, has_tp={}, error={:?})",
                clock_id,
                !tp.is_null(),
                error
            );
            // Set errno.
            *__errno_location() = error.code.get();
            -1
        },
    }
}
