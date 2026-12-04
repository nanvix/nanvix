// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    time::{
        SystemTime,
        NANOSECONDS_PER_SECOND,
    },
};
use ::sysapi::{
    sys_times::CLK_TCK,
    sys_types::clock_t,
};

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Converts a time into clock ticks of [`CLK_TCK`] per second. The fraction of a tick is rounded
/// down, so that the result never runs ahead of the time.
///
/// # Parameters
///
/// - `time`: Time to convert.
///
/// # Returns
///
/// On success, returns `time` in clock ticks. Otherwise, returns an error.
///
/// # Errors
///
/// - [`ErrorCode::ValueOverflow`]: `time` does not fit in a [`clock_t`] once converted.
///
pub(super) fn to_clock_ticks(time: &SystemTime) -> Result<clock_t, Error> {
    let ticks_per_second: clock_t = clock_t::from(CLK_TCK);

    // The product of a 32-bit unsigned and a 32-bit signed integer fits in a `clock_t`.
    let subsecond_ticks: clock_t = (clock_t::from(time.nanoseconds()) * ticks_per_second)
        / clock_t::from(NANOSECONDS_PER_SECOND);

    clock_t::try_from(time.seconds())
        .ok()
        .and_then(|seconds| seconds.checked_mul(ticks_per_second))
        .and_then(|ticks| ticks.checked_add(subsecond_ticks))
        .ok_or_else(|| Error::new(ErrorCode::ValueOverflow, "time does not fit in clock_t"))
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(test)]
mod tests;
