// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;

/// Tests that points in time encode as FAT timestamps, and decode back.
#[test]
fn encodes_and_decodes_timestamps() {
    // (Unix seconds, date, time, hundredths).
    let cases: [(i64, u16, u16, u8); 4] = [
        (FAT_EPOCH_SECS, 0x0021, 0x0000, 0),
        // 2000-02-29T12:30:58Z.
        (951_827_458, 0x285D, 0x63DD, 0),
        // 2026-08-11T21:02:05Z.
        (1_786_482_125, 0x5D0B, 0xA842, 100),
        // 2107-12-31T23:59:59Z.
        (MAX_SECS, 0xFF9F, 0xBF7D, 100),
    ];
    for (secs, date, time, hundredths) in cases {
        let timestamp: Timestamp = Timestamp::from_unix(secs);
        assert_eq!(
            timestamp,
            Timestamp {
                date,
                time,
                hundredths
            },
            "encoding of {secs}"
        );
        assert_eq!(timestamp.to_unix(), secs, "decoding of {secs}");
        let even: Timestamp = Timestamp {
            hundredths: 0,
            ..timestamp
        };
        assert_eq!(even.to_unix(), secs - i64::from(hundredths / 100), "to 2 s of {secs}");
        assert_eq!(date_to_unix(date), secs - secs.rem_euclid(SECS_PER_DAY), "date of {secs}");
    }
}

/// Tests that points in time out of the range of FAT timestamps are clamped to it.
#[test]
fn clamps_to_the_range_of_timestamps() {
    assert_eq!(Timestamp::from_unix(0), Timestamp::from_unix(FAT_EPOCH_SECS));
    assert_eq!(Timestamp::from_unix(i64::MIN).to_unix(), FAT_EPOCH_SECS);
    assert_eq!(Timestamp::from_unix(i64::MAX).to_unix(), MAX_SECS);
    assert!(is_representable(FAT_EPOCH_SECS) && is_representable(MAX_SECS));
    assert!(!is_representable(FAT_EPOCH_SECS - 1) && !is_representable(MAX_SECS + 1));
}

/// Tests that timestamps that hold no valid date and time decode as the FAT epoch.
#[test]
fn invalid_timestamps_decode_as_the_epoch() {
    let valid: Timestamp = Timestamp::from_unix(1_786_482_125);
    let invalid: [Timestamp; 6] = [
        Timestamp {
            hundredths: 200,
            ..valid
        },
        Timestamp::default(),
        Timestamp {
            date: (46 << 9) | (13 << 5) | 1,
            ..valid
        },
        Timestamp {
            date: (46 << 9) | (2 << 5) | 29,
            ..valid
        },
        Timestamp {
            time: 24 << 11,
            ..valid
        },
        Timestamp {
            time: (23 << 11) | (60 << 5),
            ..valid
        },
    ];
    for timestamp in invalid {
        assert_eq!(timestamp.to_unix(), FAT_EPOCH_SECS, "{timestamp:?}");
    }
    assert_eq!(date_to_unix(0), FAT_EPOCH_SECS);
}
