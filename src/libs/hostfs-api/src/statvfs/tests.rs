// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;

#[test]
fn responses_roundtrip() {
    let blocks = StatVfsResponse {
        status: -2,
        frsize: 4096,
        blocks: u64::MAX,
        bfree: 1 << 40,
        bavail: 1 << 39,
    };
    let files = StatVfsFilesResponse {
        files: u64::MAX,
        ffree: 1 << 33,
        favail: 7,
        bsize: 65536,
        namemax: 255,
        flags: STATVFS_READ_ONLY,
    };
    let mut payload = [0; Message::PAYLOAD_SIZE];
    blocks.encode(&mut payload);
    assert_eq!(StatVfsResponse::decode(&payload), blocks);
    files.encode(&mut payload);
    assert_eq!(StatVfsFilesResponse::decode(&payload), files);
}
