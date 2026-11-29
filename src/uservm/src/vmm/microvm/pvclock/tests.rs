// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use ::std::time::Duration;

#[test]
fn refresh_excludes_snapshot_age_from_monotonic_time() {
    let cold_host: SystemTime = UNIX_EPOCH + Duration::from_secs(1_735_689_601);
    let monotonic_ns: u64 = 123_456_789;
    let old_boot: u64 = boot_time_ns(cold_host, monotonic_ns).expect("valid cold clock");
    let restored_host: SystemTime = cold_host + Duration::from_secs(3600);
    let new_boot: u64 = boot_time_ns(restored_host, monotonic_ns).expect("valid restored clock");

    assert_eq!(new_boot - old_boot, 3_600_000_000_000);
    assert_eq!(
        u128::from(new_boot) + u128::from(monotonic_ns),
        restored_host
            .duration_since(UNIX_EPOCH)
            .expect("valid epoch")
            .as_nanos(),
        "realtime must match host UTC without advancing the monotonic clock"
    );
}

#[test]
fn invalid_clock_offsets_are_rejected() {
    assert!(boot_time_ns(UNIX_EPOCH - Duration::from_secs(1), 0).is_err());
    assert!(boot_time_ns(UNIX_EPOCH + Duration::from_secs(1), 1_000_000_001).is_err());
    let overflow: SystemTime = UNIX_EPOCH + Duration::from_secs(u64::MAX / 1_000_000_000 + 1);
    assert!(boot_time_ns(overflow, 0).is_err());
}
