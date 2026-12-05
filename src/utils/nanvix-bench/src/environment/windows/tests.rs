// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use crate::environment::Status;

#[test]
fn power_plan_warns_below_full_processor_state() {
    assert_eq!(check_power_plan(Ok(FULL_PROCESSOR_STATE)).status, Status::Ok);
    assert_eq!(check_power_plan(Ok(5)).status, Status::Warning);
    assert_eq!(check_power_plan(Err("failed".to_string())).status, Status::Unknown);
}

#[test]
fn timer_resolution_warns_without_1ms_timers() {
    let check: Check = check_timer_resolution(Ok((5_000, 156_250)));
    assert_eq!(check.status, Status::Ok);
    assert_eq!(check.detail, "finest 0.500 ms, current 15.625 ms");

    assert_eq!(check_timer_resolution(Ok((156_250, 156_250))).status, Status::Warning);
}
