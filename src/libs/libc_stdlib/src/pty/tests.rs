// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::{
    slave_name,
    NAME_CAPACITY,
};

/// The name of a slave is its prefix followed by the decimal digits of its index, NUL-terminated.
#[test]
fn slave_names_spell_the_index() {
    for (index, expected) in [
        (0, &b"/dev/pts/0"[..]),
        (7, &b"/dev/pts/7"[..]),
        (63, &b"/dev/pts/63"[..]),
        (u32::MAX, &b"/dev/pts/4294967295"[..]),
    ] {
        let mut name: [u8; NAME_CAPACITY] = [0xff; NAME_CAPACITY];
        let len: usize = slave_name(index, &mut name);
        assert_eq!(&name[..len], expected, "index {index}");
        assert_eq!(name[len], 0, "the name of index {index} is NUL-terminated");
    }
}
