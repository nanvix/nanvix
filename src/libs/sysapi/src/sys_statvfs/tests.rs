// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;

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
