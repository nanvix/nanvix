// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Configuration
//==================================================================================================

#![allow(clippy::expect_used)]

//==================================================================================================
// Imports
//==================================================================================================

use super::{
    RawTimerSpec,
    TimerSpec,
};
use crate::{
    error::ErrorCode,
    time::SystemTime,
};

//==================================================================================================
// Unit Tests
//==================================================================================================

/// The kernel-call form of a setting keeps both of its times.
#[test]
fn test_raw_timer_spec_round_trip() {
    let setting: TimerSpec = TimerSpec {
        interval: SystemTime::new(1, 2).expect("valid interval"),
        value: SystemTime::new(u64::MAX, 999_999_999).expect("valid value"),
    };
    let raw: RawTimerSpec = RawTimerSpec::from(&setting);
    assert_eq!(TimerSpec::try_from(raw).ok(), Some(setting), "the round trip changed the setting");
}

/// A raw setting with a number of nanoseconds outside `[0, 1_000_000_000)` is rejected.
#[test]
fn test_raw_timer_spec_rejects_invalid_nanoseconds() {
    for raw in [
        RawTimerSpec {
            interval_nanoseconds: 1_000_000_000,
            ..RawTimerSpec::default()
        },
        RawTimerSpec {
            value_nanoseconds: u32::MAX,
            ..RawTimerSpec::default()
        },
    ] {
        assert!(
            matches!(TimerSpec::try_from(raw), Err(error) if error.code == ErrorCode::InvalidArgument),
            "an invalid raw setting was accepted: {raw:?}"
        );
    }
}
