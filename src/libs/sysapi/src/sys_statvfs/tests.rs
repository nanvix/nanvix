// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;

/// Largest value of a 32-bit field, as on a 32-bit target.
const MAX_32: u64 = u32::MAX as u64;

/// Returns statistics whose fields all have distinct values.
fn distinct_statistics() -> FileSystemStatistics {
    FileSystemStatistics {
        f_bsize: 4096,
        f_frsize: 2048,
        f_blocks: 1000,
        f_bfree: 900,
        f_bavail: 800,
        f_files: 700,
        f_ffree: 600,
        f_favail: 500,
        f_fsid: 5,
        f_flag: 3,
        f_namemax: 255,
    }
}

/// The wire format holds the fields in declaration order as little-endian integers.
#[test]
fn wire_format_round_trips() {
    let stats: FileSystemStatistics = FileSystemStatistics {
        f_blocks: 0x0102_0304_0506_0708,
        ..distinct_statistics()
    };
    let bytes: [u8; FileSystemStatistics::SIZE] = stats.to_bytes();
    assert_eq!(bytes[..8], 4096u64.to_le_bytes(), "f_bsize leads");
    assert_eq!(bytes[16..24], 0x0102_0304_0506_0708u64.to_le_bytes(), "f_blocks is third");
    assert_eq!(bytes[80..], 255u64.to_le_bytes(), "f_namemax trails");
    assert_eq!(FileSystemStatistics::from_bytes(&bytes), stats);
}

/// Block counts that fit are not scaled.
#[test]
fn scale_blocks_keeps_counts_that_fit() {
    let stats: FileSystemStatistics = distinct_statistics();
    assert_eq!(stats.scale_blocks(MAX_32), stats);
}

/// Block counts that do not fit make the block sizes grow, which keeps the byte totals.
#[test]
fn scale_blocks_scales_counts_that_do_not_fit() {
    let stats: FileSystemStatistics = FileSystemStatistics {
        f_bsize: 4096,
        f_frsize: 4096,
        f_blocks: (1 << 33) + 5,
        f_bfree: 1 << 32,
        f_bavail: 1 << 31,
        ..distinct_statistics()
    };
    let scaled: FileSystemStatistics = stats.scale_blocks(MAX_32);
    assert_eq!(
        scaled,
        FileSystemStatistics {
            f_bsize: 4 * 4096,
            f_frsize: 4 * 4096,
            f_blocks: (1 << 31) + 1,
            f_bfree: 1 << 30,
            f_bavail: 1 << 29,
            ..stats
        }
    );
    // Halving rounds down, so less than one block of the new size is lost.
    let bytes: u64 = stats.f_blocks * stats.f_frsize;
    let scaled_bytes: u64 = scaled.f_blocks * scaled.f_frsize;
    assert!(scaled_bytes <= bytes && bytes - scaled_bytes < scaled.f_frsize);
}

/// Block counts are not scaled once the fragment size cannot grow, so that they saturate instead.
#[test]
fn scale_blocks_stops_at_largest_fragment_size() {
    for f_frsize in [0, 1 << 31] {
        let stats: FileSystemStatistics = FileSystemStatistics {
            f_frsize,
            f_blocks: 1 << 40,
            ..distinct_statistics()
        };
        assert_eq!(stats.scale_blocks(MAX_32), stats, "f_frsize={f_frsize}");
    }
}
