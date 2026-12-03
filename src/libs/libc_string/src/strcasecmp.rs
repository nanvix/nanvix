// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use ::sysapi::ffi::{
    c_char,
    c_int,
};

//==================================================================================================
// Helpers
//==================================================================================================

/// Folds an ASCII upper-case byte to lower case.
#[inline]
fn to_lower(b: u8) -> u8 {
    if b.is_ascii_uppercase() { b + 32 } else { b }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Compares the strings `s1` and `s2` ignoring the case of ASCII letters.
///
/// # Returns
///
/// A negative, zero, or positive value if `s1` is respectively less than, equal to, or greater
/// than `s2` after case folding.
///
/// # Safety
///
/// Both `s1` and `s2` must point to valid, null-terminated strings.
///
/// # References
///
/// - <https://pubs.opengroup.org/onlinepubs/9799919799/functions/strcasecmp.html>
///
#[cfg_attr(not(feature = "std"), unsafe(no_mangle))]
pub unsafe extern "C" fn strcasecmp(s1: *const c_char, s2: *const c_char) -> c_int {
    debug_assert!(!s1.is_null(), "strcasecmp(): null pointer");
    debug_assert!(!s2.is_null(), "strcasecmp(): null pointer");

    let mut a: *const c_char = s1;
    let mut b: *const c_char = s2;
    loop {
        // SAFETY: the caller guarantees that `s1` is a valid C string, and `a` has not passed its
        // terminator.
        let ca: u8 = unsafe { to_lower(*a as u8) };
        // SAFETY: the caller guarantees that `s2` is a valid C string, and `b` has not passed its
        // terminator.
        let cb: u8 = unsafe { to_lower(*b as u8) };
        if ca != cb {
            return c_int::from(ca) - c_int::from(cb);
        }
        if ca == 0 {
            return 0;
        }
        // SAFETY: `*a` is not the terminator, so `a.add(1)` stays within the string `s1`.
        unsafe { a = a.add(1) };
        // SAFETY: `*b` is not the terminator, so `b.add(1)` stays within the string `s2`.
        unsafe { b = b.add(1) };
    }
}

#[cfg(all(test, feature = "std"))]
mod test;
