// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::sys::times::ticks::to_clock_ticks;
use ::sys::{
    error::Error,
    time::SystemTime,
};
use ::sysapi::{
    ffi::c_long,
    sys_times::tms,
    sys_types::{
        clock_t,
        time_t,
    },
    time::timespec,
};

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Gets the CPU time of the terminated children that the calling process waited for.
///
/// The process-manager daemon adds the CPU time of a terminated child to its parent when the parent
/// waits for it, so this includes the CPU time of the terminated children that those children
/// waited for, and it survives `exec()`.
///
/// # Returns
///
/// Upon successful completion, the CPU time of the terminated children that the calling process
/// waited for is returned. Otherwise, an error is returned.
///
/// # Errors
///
/// Fails with the error that reading the CPU time from the kernel fails with.
///
pub fn children_cpu_time() -> Result<timespec, Error> {
    let mut cpu_time: SystemTime = SystemTime::default();
    ::sys::kcall::pm::__kcall_get_children_cputime(&mut cpu_time)?;
    Ok(timespec {
        tv_sec: cpu_time.seconds() as time_t,
        tv_nsec: cpu_time.nanoseconds() as c_long,
    })
}

///
/// # Description
///
/// Gets the CPU times of the calling process and of its terminated children, and the elapsed real
/// time.
///
/// Nanvix accounts the CPU time that each process consumes, including that of its terminated
/// threads, and the CPU time of the terminated children that it waited for. However, it does not
/// split CPU time between user and system mode. Thus, the CPU time of the calling process is
/// reported as user CPU time (`tms_utime`), and so is that of its terminated children
/// (`tms_cutime`), while the system CPU times (`tms_stime` and `tms_cstime`) are zero.
///
/// Times are measured in clock ticks of [`CLK_TCK`](sysapi::sys_times::CLK_TCK) per second,
/// rounded down.
///
/// # Parameters
///
/// - `buffer`: Storage location for the CPU times of the calling process, if any.
///
/// # Returns
///
/// Upon successful completion, the real time elapsed since the virtual machine booted is returned.
/// Otherwise, an error is returned and `buffer` is left unchanged.
///
/// # Errors
///
/// - [`ErrorCode::ValueOverflow`](sys::error::ErrorCode::ValueOverflow): a time does not fit in a
///   [`clock_t`].
/// - Any error that reading the clocks of the kernel fails with.
///
pub fn times(buffer: &mut Option<&mut tms>) -> Result<clock_t, Error> {
    ::syslog::trace!("times(): has_buffer={}", buffer.is_some());

    // Read the elapsed real time.
    let mut now: SystemTime = SystemTime::default();
    ::sys::kcall::pm::__kcall_getmonotonic(&mut now)?;
    let elapsed: clock_t = to_clock_ticks(&now)?;

    // Read the CPU times of the calling process and of its terminated children, if requested.
    if let Some(buffer) = buffer {
        let mut cpu_time: SystemTime = SystemTime::default();
        ::sys::kcall::pm::__kcall_get_process_cputime(&mut cpu_time)?;
        let mut children_time: SystemTime = SystemTime::default();
        ::sys::kcall::pm::__kcall_get_children_cputime(&mut children_time)?;
        **buffer = tms {
            tms_utime: to_clock_ticks(&cpu_time)?,
            tms_stime: 0,
            tms_cutime: to_clock_ticks(&children_time)?,
            tms_cstime: 0,
        };
    }

    Ok(elapsed)
}
