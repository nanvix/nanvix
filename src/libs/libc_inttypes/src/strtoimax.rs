// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::inttypes::intmax_t;
use ::sysapi::ffi::{
    c_char,
    c_int,
};

//==================================================================================================
// Constants
//==================================================================================================

const CHAR_SPACE: i64 = 0x20;
const CHAR_TAB: i64 = 0x09;
const CHAR_NEWLINE: i64 = 0x0A;
const CHAR_CR: i64 = 0x0D;
const CHAR_FF: i64 = 0x0C;
const CHAR_VT: i64 = 0x0B;
const CHAR_ZERO: i64 = 0x30;
const CHAR_NINE: i64 = 0x39;
const CHAR_UPPER_A: i64 = 0x41;
const CHAR_UPPER_X: i64 = 0x58;
const CHAR_UPPER_Z: i64 = 0x5A;
const CHAR_LOWER_A: i64 = 0x61;
const CHAR_LOWER_X: i64 = 0x78;
const CHAR_LOWER_Z: i64 = 0x7A;
const CHAR_PLUS: i64 = 0x2B;
const CHAR_MINUS: i64 = 0x2D;

//==================================================================================================
// Structures
//==================================================================================================

/// Part of a string to convert that precedes its digits, as parsed by [`parse_prefix()`].
pub(crate) struct Prefix {
    /// Index of the first character after the leading whitespace, the sign, and the base prefix.
    pub(crate) idx: usize,
    /// Whether the string has a leading `-` sign.
    pub(crate) negative: bool,
    /// Base of the digits, in `2..=36`.
    pub(crate) base: i64,
}

//==================================================================================================
// Helper Functions
//==================================================================================================

/// Returns `true` if the given character value represents an ASCII whitespace character.
fn is_whitespace(c: i64) -> bool {
    c == CHAR_SPACE
        || c == CHAR_TAB
        || c == CHAR_NEWLINE
        || c == CHAR_CR
        || c == CHAR_FF
        || c == CHAR_VT
}

/// Returns the numeric digit value for the given character value, or [`None`] if it is not a valid
/// digit character.
pub(crate) fn digit_value(c: i64) -> Option<i64> {
    if (CHAR_ZERO..=CHAR_NINE).contains(&c) {
        Some(c - CHAR_ZERO)
    } else if (CHAR_UPPER_A..=CHAR_UPPER_Z).contains(&c) {
        Some(c - CHAR_UPPER_A + 10)
    } else if (CHAR_LOWER_A..=CHAR_LOWER_Z).contains(&c) {
        Some(c - CHAR_LOWER_A + 10)
    } else {
        None
    }
}

/// Parses the part of the string pointed to by `nptr` that precedes its digits.
///
/// Skips leading whitespace, handles an optional `+`/`-` sign, and determines the base of the
/// digits: when `base` is `0`, hexadecimal for a `0x`/`0X` prefix, octal for a `0` prefix, and
/// decimal otherwise. A `0x`/`0X` prefix is consumed only if a hexadecimal digit follows it.
///
/// # Returns
///
/// The parsed prefix, or [`None`] if `base` is neither `0` nor in `2..=36`. In the latter case,
/// `errno` is set to `EINVAL` and, if `endptr` is non-null, `*endptr` is set to `nptr`.
///
/// # Safety
///
/// - `nptr` must point to a valid, null-terminated C string.
/// - If `endptr` is non-null, it must point to a valid, writable `*mut c_char` location.
pub(crate) unsafe fn parse_prefix(
    nptr: *const c_char,
    endptr: *mut *mut c_char,
    base: c_int,
) -> Option<Prefix> {
    // Reject invalid bases per the C contract: `base` must be 0 (auto-detect) or in 2..=36.
    // An invalid base performs no conversion: POSIX requires `errno` to be set to `EINVAL`, so set
    // it, set `*endptr` to `nptr`, and let the caller return 0.
    let requested_base: i64 = i64::from(base);
    if requested_base != 0 && !(2..=36).contains(&requested_base) {
        // SAFETY: `__errno_location()` returns a valid pointer to thread-local `errno`.
        unsafe { *::sysapi::errno::__errno_location() = ::sysapi::errno::EINVAL };
        if !endptr.is_null() {
            // SAFETY: the caller guarantees that `endptr` is valid.
            unsafe { *endptr = nptr as *mut c_char };
        }
        return None;
    }

    let mut idx: usize = 0;

    // Skip leading whitespace.
    loop {
        // SAFETY: the caller guarantees that `nptr` points to a valid C string.
        let c = unsafe { i64::from(*nptr.add(idx)) };
        if !is_whitespace(c) {
            break;
        }
        idx += 1;
    }

    // Handle optional sign.
    let negative = {
        // SAFETY: the caller guarantees that `nptr` points to a valid C string.
        let c = unsafe { i64::from(*nptr.add(idx)) };
        if c == CHAR_MINUS {
            idx += 1;
            true
        } else {
            if c == CHAR_PLUS {
                idx += 1;
            }
            false
        }
    };

    // Determine effective base.
    let mut effective_base: i64 = requested_base;
    // SAFETY: the caller guarantees that `nptr` points to a valid C string.
    let c = unsafe { i64::from(*nptr.add(idx)) };
    if c == CHAR_ZERO {
        // SAFETY: the caller guarantees that `nptr` points to a valid C string.
        let next = unsafe { i64::from(*nptr.add(idx + 1)) };
        let next_is_x = next == CHAR_LOWER_X || next == CHAR_UPPER_X;
        // Only honor a `0x`/`0X` prefix when it is immediately followed by at least one
        // hexadecimal digit. Otherwise the leading `0` is itself the (only) digit and parsing
        // must stop at `x`, leaving `endptr` pointing at it (e.g. "0x" or "0xG").
        let prefix_has_hex_digit = next_is_x && {
            // SAFETY: `next` is `x`/`X` (non-null), so reading `idx + 2` stays within the string.
            let after = unsafe { i64::from(*nptr.add(idx + 2)) };
            matches!(digit_value(after), Some(d) if d < 16)
        };
        if prefix_has_hex_digit && (effective_base == 0 || effective_base == 16) {
            effective_base = 16;
            idx += 2;
        } else if effective_base == 0 {
            effective_base = 8;
            // Don't advance past '0' — let the digit loop parse it.
        }
    } else if effective_base == 0 {
        effective_base = 10;
    }

    Some(Prefix {
        idx,
        negative,
        base: effective_base,
    })
}

//==================================================================================================
// Public Functions
//==================================================================================================

/// Converts the initial portion of the string pointed to by `nptr` to [`intmax_t`].
///
/// Skips leading whitespace, handles an optional `+`/`-` sign, auto-detects the base when `base`
/// is `0` (hexadecimal for `0x`/`0X` prefix, octal for `0` prefix, decimal otherwise), and parses
/// digits for bases 2 through 36. On overflow the result is clamped to [`i64::MAX`] or [`i64::MIN`]
/// depending on the sign.
///
/// # Safety
///
/// - `nptr` must point to a valid, null-terminated C string.
/// - If `endptr` is non-null, it must point to a valid, writable `*mut c_char` location.
#[cfg_attr(not(feature = "std"), unsafe(no_mangle))]
pub unsafe extern "C" fn strtoimax(
    nptr: *const c_char,
    endptr: *mut *mut c_char,
    base: c_int,
) -> intmax_t {
    debug_assert!(!nptr.is_null());

    // SAFETY: the caller upholds the safety contract of `parse_prefix()`, which is the same as
    // this function's.
    let Some(prefix): Option<Prefix> = (unsafe { parse_prefix(nptr, endptr, base) }) else {
        return 0;
    };
    let mut idx: usize = prefix.idx;
    let negative: bool = prefix.negative;
    let effective_base: i64 = prefix.base;

    // Parse digits. Accumulate as a negative value so that i64::MIN can be represented without
    // intermediate overflow (the negative range is one wider than the positive range).
    let mut result: i64 = 0;
    let mut overflow = false;
    let mut any_digits = false;

    loop {
        // SAFETY: the caller guarantees that `nptr` points to a valid C string.
        let c = unsafe { i64::from(*nptr.add(idx)) };
        let digit = match digit_value(c) {
            Some(d) if d < effective_base => d,
            _ => break,
        };

        any_digits = true;

        if !overflow {
            match result.checked_mul(effective_base) {
                Some(v) => match v.checked_sub(digit) {
                    Some(v2) => result = v2,
                    None => overflow = true,
                },
                None => overflow = true,
            }
        }

        idx += 1;
    }

    // Set endptr.
    if !endptr.is_null() {
        if any_digits {
            // SAFETY: the caller guarantees that `endptr` and `nptr` are valid.
            unsafe { *endptr = nptr.add(idx) as *mut c_char };
        } else {
            // SAFETY: the caller guarantees that `endptr` is valid.
            unsafe { *endptr = nptr as *mut c_char };
        }
    }

    // Produce the final value.
    if overflow {
        // SAFETY: `__errno_location()` returns a valid pointer to thread-local `errno`.
        unsafe { *::sysapi::errno::__errno_location() = ::sysapi::errno::ERANGE };
        if negative { i64::MIN } else { i64::MAX }
    } else if negative {
        result
    } else {
        // Negate the accumulated negative value back to positive. If the negation overflows
        // (result == i64::MIN with a positive sign), the magnitude exceeds i64::MAX.
        match result.checked_neg() {
            Some(v) => v,
            None => {
                // SAFETY: `__errno_location()` returns a valid pointer to thread-local `errno`.
                unsafe { *::sysapi::errno::__errno_location() = ::sysapi::errno::ERANGE };
                i64::MAX
            },
        }
    }
}

//==================================================================================================
// Tests
//==================================================================================================

#[cfg(all(test, feature = "std"))]
mod tests;
