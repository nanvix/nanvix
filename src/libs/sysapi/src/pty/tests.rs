// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;

/// The device of a slave carries the index of its pair, which decodes back, and no other device
/// decodes as one.
#[test]
fn slave_devices_round_trip() {
    for index in [0, 1, PTS_DEVICES - 1] {
        assert_eq!(pts_index(pts_device(index)), Some(index), "index {index}");
    }
    assert_ne!(pts_device(0), pts_device(1));
    assert_eq!(pts_index(PTMX_DEVICE), None);
    assert_eq!(pts_index(0), None);
}
