// Copyright (c) The Maintainers of Nanvix.
// Licensed under the MIT license.

//! Time provider and epoch conversions for FAT filesystem operations.

//==================================================================================================
// Imports
//==================================================================================================

use ::fatfs::{
    Date,
    DateTime,
    Time,
    TimeProvider,
};
#[cfg(not(feature = "std"))]
use ::sys::{
    kcall::pm::__kcall_gettime,
    time::SystemTime,
};

//==================================================================================================
// Constants
//==================================================================================================

/// Seconds between the Unix epoch (1970-01-01) and the FAT epoch (1980-01-01).
pub const FAT_EPOCH_SECS: i64 = 315_532_800;

/// Lowest year representable in a FAT timestamp.
const MIN_FAT_YEAR: i64 = 1980;

/// Highest year representable in a FAT timestamp.
const MAX_FAT_YEAR: i64 = 2107;

/// Last Unix second representable by FAT (2107-12-31T23:59:59Z).
const MAX_FAT_TIMESTAMP: i64 = 4_354_819_199;

const SECS_PER_DAY: i64 = 86_400;

//==================================================================================================
// Structures
//==================================================================================================

/// A time provider backed by the wall clock.
///
/// FAT stamps create/modify/access times from this provider on file I/O. Guest
/// builds read the real clock via `gettime`; host (`std`) test builds fall back
/// to the FAT epoch so results stay deterministic.
#[derive(Debug, Clone, Copy, Default)]
pub struct NanvixTimeProvider;

//==================================================================================================
// Trait Implementations
//==================================================================================================

impl TimeProvider for NanvixTimeProvider {
    fn get_current_date(&self) -> Date {
        unix_to_datetime(now_secs()).date
    }

    fn get_current_date_time(&self) -> DateTime {
        unix_to_datetime(now_secs())
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Current wall-clock time in Unix seconds.
///
/// Falls back to the FAT epoch when no clock is available.
#[cfg(not(feature = "std"))]
pub(crate) fn now_secs() -> i64 {
    let mut now: SystemTime = SystemTime::default();
    match __kcall_gettime(&mut now) {
        Ok(()) => now.seconds() as i64,
        Err(_) => FAT_EPOCH_SECS,
    }
}

/// Host test builds have no kernel clock; use the FAT epoch.
#[cfg(feature = "std")]
pub(crate) fn now_secs() -> i64 {
    FAT_EPOCH_SECS
}

/// Returns whether Unix seconds can be represented by FAT.
pub(crate) fn is_fat_timestamp(secs: i64) -> bool {
    (FAT_EPOCH_SECS..=MAX_FAT_TIMESTAMP).contains(&secs)
}

/// Converts Unix seconds to a FAT `DateTime`, clamped to the FAT year range.
///
/// Uses Howard Hinnant's civil-from-days algorithm. Sub-second precision is
/// dropped (FAT has none).
pub(crate) fn unix_to_datetime(secs: i64) -> DateTime {
    let days: i64 = secs.div_euclid(SECS_PER_DAY);
    let rem: i64 = secs.rem_euclid(SECS_PER_DAY);
    let (year, month, day) = civil_from_days(days);

    // Clamp to what a FAT date can hold.
    if year < MIN_FAT_YEAR {
        return DateTime::new(Date::new(MIN_FAT_YEAR as u16, 1, 1), Time::new(0, 0, 0, 0));
    }
    if year > MAX_FAT_YEAR {
        return DateTime::new(Date::new(MAX_FAT_YEAR as u16, 12, 31), Time::new(23, 59, 58, 0));
    }

    let hour: u16 = (rem / 3600) as u16;
    let min: u16 = ((rem % 3600) / 60) as u16;
    let sec: u16 = (rem % 60) as u16;
    DateTime::new(Date::new(year as u16, month as u16, day as u16), Time::new(hour, min, sec, 0))
}

/// Civil (year, month, day) from days since the Unix epoch.
///
/// Howard Hinnant, <http://howardhinnant.github.io/date_algorithms.html>.
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z: i64 = z + 719_468;
    let era: i64 = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe: i64 = z - era * 146_097;
    let yoe: i64 = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year: i64 = yoe + era * 400;
    let doy: i64 = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp: i64 = (5 * doy + 2) / 153;
    let day: i64 = doy - (153 * mp + 2) / 5 + 1;
    let month: i64 = if mp < 10 { mp + 3 } else { mp - 9 };
    (year + i64::from(month <= 2), month, day)
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(all(test, feature = "std"))]
mod tests;
