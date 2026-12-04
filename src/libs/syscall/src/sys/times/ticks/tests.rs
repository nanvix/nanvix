// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use super::*;

//==================================================================================================
// Private Functions
//==================================================================================================

/// Converts a time given in seconds and nanoseconds into clock ticks.
fn ticks(seconds: u64, nanoseconds: u32) -> Result<clock_t, ErrorCode> {
    let time: SystemTime = SystemTime::new(seconds, nanoseconds).expect("time should be valid");
    to_clock_ticks(&time).map_err(|error| error.code)
}

//==================================================================================================
// Unit Tests
//==================================================================================================

/// Times are converted into whole clock ticks, and the fraction of a tick is rounded down.
#[test]
fn to_clock_ticks_rounds_down() {
    let ticks_per_second: clock_t = clock_t::from(CLK_TCK);
    // Shortest time, in nanoseconds, that amounts to a whole clock tick.
    let tick_ns: u32 = NANOSECONDS_PER_SECOND
        .div_ceil(u32::try_from(CLK_TCK).expect("tick rate should be positive"));

    assert_eq!(ticks(0, 0), Ok(0), "the origin should be zero ticks");
    assert_eq!(ticks(0, tick_ns - 1), Ok(0), "a fraction of a tick should be rounded down");
    assert_eq!(ticks(0, tick_ns), Ok(1), "a whole tick should be one tick");
    assert_eq!(ticks(3, 0), Ok(3 * ticks_per_second), "seconds should be converted into ticks");
    assert_eq!(
        ticks(1, NANOSECONDS_PER_SECOND - 1),
        Ok((2 * ticks_per_second) - 1),
        "the last fraction of a second should be rounded down"
    );
}

/// Times that do not fit in a `clock_t` once converted are rejected.
#[test]
fn to_clock_ticks_rejects_overflow() {
    let ticks_per_second: clock_t = clock_t::from(CLK_TCK);
    let max_seconds: clock_t = clock_t::MAX / ticks_per_second;
    let max_seconds_u64: u64 =
        u64::try_from(max_seconds).expect("the largest number of seconds should be positive");

    assert_eq!(
        ticks(max_seconds_u64, 0),
        Ok(max_seconds * ticks_per_second),
        "the largest number of whole seconds that fits should be converted"
    );
    assert_eq!(
        ticks(max_seconds_u64 + 1, 0),
        Err(ErrorCode::ValueOverflow),
        "a number of seconds that does not fit should be rejected"
    );
    assert_eq!(
        ticks(u64::MAX, 0),
        Err(ErrorCode::ValueOverflow),
        "a number of seconds that does not fit in a clock_t should be rejected"
    );
}
