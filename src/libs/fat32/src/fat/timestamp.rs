// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Timestamps of directory entries.
//!
//! A directory entry holds three timestamps, at different resolutions: when its file was created, to
//! 10 ms, when it was last modified, to 2 s, and the day when it was last accessed. Their dates count
//! years from 1980 to 2107. The native FAT implementation reads and writes them as UTC.

//==================================================================================================
// Imports
//==================================================================================================

#[cfg(not(feature = "std"))]
use ::sys::{
    kcall::pm::__kcall_gettime,
    time::SystemTime,
};

//==================================================================================================
// Constants
//==================================================================================================

/// Seconds between the Unix epoch (1970-01-01) and the FAT epoch (1980-01-01), the first second
/// that a FAT timestamp can hold.
pub const FAT_EPOCH_SECS: i64 = 315_532_800;

/// Last second that a FAT timestamp can hold (2107-12-31T23:59:59Z).
const MAX_SECS: i64 = 4_354_819_199;

/// Number of seconds in a day.
const SECS_PER_DAY: i64 = 86_400;

/// First year that a FAT date can hold.
const FIRST_YEAR: i64 = 1980;

/// Largest number of hundredths of a second past the even second of a FAT time.
const MAX_HUNDREDTHS: u8 = 199;

//==================================================================================================
// Structures
//==================================================================================================

/// A timestamp, as a directory entry holds it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Timestamp {
    /// Date: years since 1980 (bits 9 to 15), month (bits 5 to 8) and day of the month (bits 0 to
    /// 4).
    pub(crate) date: u16,
    /// Time of the day: hours (bits 11 to 15), minutes (bits 5 to 10) and seconds halved (bits 0 to
    /// 4).
    pub(crate) time: u16,
    /// Hundredths of a second past the even second of `time`, from 0 to 199, which only the
    /// creation time has.
    pub(crate) hundredths: u8,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl Timestamp {
    /// Encodes a point in time, in seconds since the Unix epoch, clamped to the range of FAT
    /// timestamps. The `hundredths` of the timestamp keep the odd second that its `time` cannot hold.
    pub(crate) fn from_unix(secs: i64) -> Self {
        let secs: i64 = secs.clamp(FAT_EPOCH_SECS, MAX_SECS);
        let (year, month, day): (i64, i64, i64) = civil_from_days(secs.div_euclid(SECS_PER_DAY));
        let second: i64 = secs.rem_euclid(SECS_PER_DAY);
        let (hours, minutes, seconds): (i64, i64, i64) =
            (second / 3600, second % 3600 / 60, second % 60);
        // The clamp keeps every field in range, so the conversions cannot fail.
        let date: i64 = ((year - FIRST_YEAR) << 9) | (month << 5) | day;
        let time: i64 = (hours << 11) | (minutes << 5) | (seconds / 2);
        Self {
            date: u16::try_from(date).unwrap_or(0),
            time: u16::try_from(time).unwrap_or(0),
            hundredths: if seconds % 2 == 0 { 0 } else { 100 },
        }
    }

    /// Decodes the timestamp, in seconds since the Unix epoch, or as [`FAT_EPOCH_SECS`] if it does
    /// not hold a valid date and time, as an entry whose times were never set does.
    pub(crate) fn to_unix(self) -> i64 {
        let (hours, minutes, seconds): (u16, u16, u16) =
            (self.time >> 11, (self.time >> 5) & 0x3F, (self.time & 0x1F) * 2);
        let Some(midnight) = decode_date(self.date) else {
            return FAT_EPOCH_SECS;
        };
        if hours > 23 || minutes > 59 || seconds > 59 || self.hundredths > MAX_HUNDREDTHS {
            return FAT_EPOCH_SECS;
        }
        // An odd second shows in the hundredths.
        let odd: u16 = u16::from(self.hundredths) / 100;
        midnight + i64::from(hours) * 3600 + i64::from(minutes) * 60 + i64::from(seconds + odd)
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Decodes a date, as [`Timestamp::date`] encodes it, at midnight, in seconds since the Unix epoch,
/// or as [`FAT_EPOCH_SECS`] if it is not valid.
pub(crate) fn date_to_unix(date: u16) -> i64 {
    decode_date(date).unwrap_or(FAT_EPOCH_SECS)
}

/// Returns the current time, in seconds since the Unix epoch, which the filesystem stamps the
/// entries that it changes with.
///
/// The guest reads the clock of the kernel, and falls back to the FAT epoch when it cannot. Host
/// builds stamp the FAT epoch, so that the images that the tools of the host build, and the results
/// of the unit tests, do not depend on when they are made.
#[cfg(not(feature = "std"))]
pub(crate) fn now_secs() -> i64 {
    let mut now: SystemTime = SystemTime::default();
    match __kcall_gettime(&mut now) {
        Ok(()) => now.seconds() as i64,
        Err(_) => FAT_EPOCH_SECS,
    }
}

/// Returns the current time, in seconds since the Unix epoch, which the filesystem stamps the
/// entries that it changes with.
///
/// Host builds stamp the FAT epoch, so that the images that the tools of the host build, and the
/// results of the unit tests, do not depend on when they are made.
#[cfg(feature = "std")]
pub(crate) fn now_secs() -> i64 {
    FAT_EPOCH_SECS
}

/// Returns whether a FAT timestamp can hold a point in time, given in seconds since the Unix epoch.
pub(crate) fn is_representable(secs: i64) -> bool {
    (FAT_EPOCH_SECS..=MAX_SECS).contains(&secs)
}

/// Decodes a date, at midnight, in seconds since the Unix epoch, or `None` if it is not valid.
fn decode_date(date: u16) -> Option<i64> {
    let (year, month, day): (i64, i64, i64) =
        (FIRST_YEAR + i64::from(date >> 9), i64::from((date >> 5) & 0xF), i64::from(date & 0x1F));
    let leap: bool = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let days_in_month: i64 = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => 0,
    };
    (1..=days_in_month)
        .contains(&day)
        .then(|| days_from_civil(year, month, day) * SECS_PER_DAY)
}

/// Returns the civil date (year, month, day) of a number of days since the Unix epoch.
///
/// This is the `civil_from_days()` algorithm of Howard Hinnant,
/// <http://howardhinnant.github.io/date_algorithms.html>.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let days: i64 = days + 719_468;
    let era: i64 = days.div_euclid(146_097);
    let day_of_era: i64 = days.rem_euclid(146_097);
    let year_of_era: i64 =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year: i64 = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index: i64 = (5 * day_of_year + 2) / 153;
    let day: i64 = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month: i64 = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    (year_of_era + era * 400 + i64::from(month <= 2), month, day)
}

/// Returns the number of days since the Unix epoch of a civil date (year, month, day).
///
/// This is the `days_from_civil()` algorithm of Howard Hinnant,
/// <http://howardhinnant.github.io/date_algorithms.html>.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year: i64 = year - i64::from(month <= 2);
    let era: i64 = year.div_euclid(400);
    let year_of_era: i64 = year.rem_euclid(400);
    let month_index: i64 = if month > 2 { month - 3 } else { month + 9 };
    let day_of_year: i64 = (153 * month_index + 2) / 5 + day - 1;
    let day_of_era: i64 = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(all(test, feature = "std"))]
#[allow(clippy::expect_used)]
mod tests;
