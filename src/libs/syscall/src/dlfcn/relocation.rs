// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Computes the value of an `R_386_PC32` relocation: the value of the symbol plus the addend, minus
/// the address of the storage unit (`S + A - P`), with wrapping 32-bit arithmetic, as the System V
/// ABI specifies. The addend is read from the library, and the value of an unresolved weak symbol is
/// zero, so the computation must not overflow for any operands.
///
/// # Parameters
///
/// - `symbol_value`: Value of the symbol (`S`).
/// - `addend`: Addend of the relocation (`A`).
/// - `place`: Address of the storage unit (`P`).
///
/// # Returns
///
/// The value to store in the storage unit.
///
pub(crate) fn r_386_pc32(symbol_value: u32, addend: i32, place: u32) -> u32 {
    symbol_value.wrapping_add_signed(addend).wrapping_sub(place)
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(test)]
mod tests;
