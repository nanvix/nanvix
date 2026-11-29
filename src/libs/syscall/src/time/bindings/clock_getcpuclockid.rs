// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    time::cpu_clock,
    unistd,
};
use ::sys::error::ErrorCode;
use ::sysapi::{
    ffi::c_int,
    sys_types::{
        clockid_t,
        pid_t,
    },
};
use ::syslog::trace_syscall;

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Gets the identifier of the CPU-time clock of a process. The identifier names that process, even
/// if it is later used by another process (for instance, a child created by `fork()`). Only the
/// CPU-time clock of the calling process can be read, so other processes are rejected.
///
/// # Parameters
///
/// - `pid`: Target process, or zero for the calling process.
/// - `clock_id`: Storage location for the clock identifier.
///
/// # Return Value
///
/// On success, this function stores the identifier of the CPU-time clock of the calling process in
/// `clock_id` and returns zero. Otherwise, it returns an error number and leaves `clock_id`
/// unchanged.
///
/// # Errors
///
/// - [`ErrorCode::BadAddress`] if `clock_id` is null.
/// - [`ErrorCode::NoSuchProcess`] if `pid` is negative.
/// - [`ErrorCode::OperationNotPermitted`] if `pid` identifies another process.
/// - [`ErrorCode::ValueOutOfRange`] if the identifier of the calling process cannot be encoded.
///
/// # Safety
///
/// This function is unsafe because it dereferences a raw pointer. It is safe to call it if
/// `clock_id` is null or points to a valid, writable `clockid_t`.
///
/// # References
///
/// - <https://pubs.opengroup.org/onlinepubs/9799919799/functions/clock_getcpuclockid.html>
///
#[trace_syscall]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn clock_getcpuclockid(pid: pid_t, clock_id: *mut clockid_t) -> c_int {
    if clock_id.is_null() {
        return ErrorCode::BadAddress.get();
    }
    if pid < 0 {
        return ErrorCode::NoSuchProcess.get();
    }
    let self_pid: pid_t = match unistd::getpid() {
        Ok(self_pid) => pid_t::from(self_pid),
        Err(error) => {
            ::syslog::warn!("clock_getcpuclockid(): {error:?} (pid={pid:?})");
            return error.code.get();
        },
    };
    if pid != 0 && pid != self_pid {
        return ErrorCode::OperationNotPermitted.get();
    }

    match cpu_clock::process_clock_id(self_pid) {
        Some(id) => {
            *clock_id = id;
            0
        },
        None => ErrorCode::ValueOutOfRange.get(),
    }
}
