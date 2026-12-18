// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;

/// Converts a value into an [`AccessPermission`] and returns the error code of a failure.
fn convert<T>(value: T) -> Result<AccessPermission, ErrorCode>
where
    AccessPermission: TryFrom<T, Error = Error>,
{
    AccessPermission::try_from(value).map_err(|error| error.code)
}

#[test]
fn test_try_from_accepts_every_permission_from_every_width() {
    for value in 0u8..=0b111 {
        let access: AccessPermission = convert(value).expect("valid permission was rejected");
        assert_eq!(u8::from(access), value, "permission did not round-trip");
        assert_eq!(convert(u16::from(value)), Ok(access), "u16 conversion differs");
        assert_eq!(convert(u32::from(value)), Ok(access), "u32 conversion differs");
        assert_eq!(convert(usize::from(value)), Ok(access), "usize conversion differs");
    }
}

#[test]
fn test_try_from_rejects_values_that_do_not_fit_in_a_byte() {
    // Each value has a valid permission in its low byte, which a truncating conversion would keep.
    for value in [0x0106u16, 0x8004, u16::MAX] {
        assert_eq!(convert(value), Err(ErrorCode::InvalidArgument), "accepted {value:#x}");
    }
    for value in [
        0x0000_0106u32,
        0x0001_0007,
        0x8000_0004,
        MEMORY_MAP_SHARED | 0b110,
        u32::MAX,
    ] {
        assert_eq!(convert(value), Err(ErrorCode::InvalidArgument), "accepted {value:#x}");
    }
    for value in [0x0106usize, usize::MAX] {
        assert_eq!(convert(value), Err(ErrorCode::InvalidArgument), "accepted {value:#x}");
    }
}
