// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Modules
//==================================================================================================

use crate::time::cpu_clock;
use ::config::kernel::TIMER_FREQ;
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    time::NANOSECONDS_PER_SECOND,
};
use ::sysapi::ffi::c_long;
use sysapi::{
    sys_types::clockid_t,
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
/// Gets the resolution of the specified clock.
///
/// # Parameters
///
/// - `clock_id`: The clock ID.
/// - `res`: The structure where the resolution is stored.
///
/// # Returns
///
/// Upon successful completion, `clock_getres()` returns empty. Otherwise, it returns an error.
///
pub fn clock_getres(clock_id: clockid_t, res: &mut Option<&mut timespec>) -> Result<(), Error> {
    ::syslog::trace!("clock_getres(): clock_id={:?}, has_res={}", clock_id, res.is_some());

    // Check if the clock ID is valid. CPU-time clocks are charged from the same time source.
    let is_valid: bool = matches!(clock_id, CLOCK_REALTIME | CLOCK_MONOTONIC)
        || cpu_clock::resolve(clock_id)?.is_some();
    if !is_valid {
        let reason: &str = "invalid clock id";
        ::syslog::warn!(
            "clock_getres(): {} (clock_id={:?}, has_res={})",
            reason,
            clock_id,
            res.is_some()
        );
        return Err(Error::new(ErrorCode::InvalidArgument, "clock_getres() failed"));
    }

    if let Some(res) = res {
        res.tv_sec = 0;
        res.tv_nsec = NANOSECONDS_PER_SECOND as c_long / TIMER_FREQ as c_long;
    }
    Ok(())
}
