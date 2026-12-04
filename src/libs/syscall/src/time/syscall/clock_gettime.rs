// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Modules
//==================================================================================================

use crate::time::cpu_clock::{
    self,
    CpuClock,
};
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    time::SystemTime,
};
use ::sysapi::{
    ffi::c_long,
    sys_types::{
        clockid_t,
        time_t,
    },
    time::{
        clock_ids::{
            CLOCK_MONOTONIC,
            CLOCK_REALTIME,
        },
        timespec,
    },
};

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Gets clock time.
///
/// # Parameters
///
/// - `clock_id`: The identifier of the clock to be used.
/// - `tp`: The structure where the time is stored.
///
/// # Returns
///
/// Upon successful completion, empty is returned. Upon failure, an error is returned instead.
///
pub fn clock_gettime(clock_id: clockid_t, tp: &mut Option<&mut timespec>) -> Result<(), Error> {
    ::syslog::trace!("clock_gettime(): clock_id={:?}, has_tp={}", clock_id, tp.is_some());

    // Read the clock.
    let mut now: SystemTime = SystemTime::default();
    match clock_id {
        CLOCK_MONOTONIC => ::sys::kcall::pm::__kcall_getmonotonic(&mut now)?,
        CLOCK_REALTIME => ::sys::kcall::pm::__kcall_gettime(&mut now)?,
        clock_id => match cpu_clock::resolve(clock_id)? {
            Some(CpuClock::Process) => ::sys::kcall::pm::__kcall_get_process_cputime(&mut now)?,
            Some(CpuClock::Thread) => ::sys::kcall::pm::__kcall_get_thread_cputime(&mut now)?,
            None => {
                let reason: &str = "invalid clock id";
                ::syslog::warn!(
                    "clock_gettime(): {} (clock_id={:?}, has_tp={})",
                    reason,
                    clock_id,
                    tp.is_some()
                );
                return Err(Error::new(ErrorCode::InvalidArgument, reason));
            },
        },
    }
    ::syslog::debug!("clock_gettime(): now={:?}", now);

    // Store the time in the provided timespec structure.
    if let Some(tp) = tp {
        tp.tv_sec = now.seconds() as time_t;
        tp.tv_nsec = now.nanoseconds() as c_long;
    }

    Ok(())
}
