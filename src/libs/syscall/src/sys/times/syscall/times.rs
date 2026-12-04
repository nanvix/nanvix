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
    sys_times::tms,
    sys_types::clock_t,
};

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Gets the CPU times of the calling process and the elapsed real time.
///
/// Nanvix accounts the CPU time that each process consumes, including that of its terminated
/// threads. However, it does not split that time between user and system mode, and it does not add
/// the CPU time of terminated children to that of their parent. Thus, the CPU time of the calling
/// process is reported as user CPU time (`tms_utime`), while the system CPU time (`tms_stime`) and
/// the CPU times of terminated children (`tms_cutime` and `tms_cstime`) are zero.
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

    // Read the CPU time of the calling process, if requested.
    if let Some(buffer) = buffer {
        let mut cpu_time: SystemTime = SystemTime::default();
        ::sys::kcall::pm::__kcall_get_process_cputime(&mut cpu_time)?;
        **buffer = tms {
            tms_utime: to_clock_ticks(&cpu_time)?,
            tms_stime: 0,
            tms_cutime: 0,
            tms_cstime: 0,
        };
    }

    Ok(elapsed)
}
