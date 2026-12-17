// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::r_386_pc32;

/// A relocation to a symbol below its storage unit holds a negative value.
#[test]
fn r_386_pc32_to_lower_symbol() {
    // A call to a function 0x48 bytes below the storage unit, whose addend is -4.
    assert_eq!(r_386_pc32(0x6000_12b0, -4, 0x6000_12f8) as i32, -0x4c);
}

/// A relocation whose value is -2^31 does not overflow, whether the symbol plus the addend lies 2^31
/// bytes below the storage unit, or wraps around the address space to get there.
#[test]
fn r_386_pc32_with_minimum_value() {
    // Value of the symbol, addend, and address of the storage unit.
    let cases: [(u32, i32, u32); 2] = [
        (0x1000_0000, 0, 0x9000_0000),
        (0xf000_0000, 0x1000_0000, 0x8000_0000),
    ];

    for (symbol_value, addend, place) in cases {
        assert_eq!(
            r_386_pc32(symbol_value, addend, place) as i32,
            i32::MIN,
            "S={symbol_value:#x}, A={addend:#x}, P={place:#x}"
        );
    }
}
