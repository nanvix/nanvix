// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Lint Configuration
//==================================================================================================

#![forbid(clippy::cast_sign_loss)]

//==================================================================================================
// Imports
//==================================================================================================

use ::core::mem::align_of;
use ::sysapi::ffi::c_char;

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Checks whether `c` is one of the delimiter characters in `delim`.
unsafe fn is_delim(c: c_char, delim: *const c_char) -> bool {
    let mut d: usize = 0;
    // SAFETY: the caller guarantees that `delim` is a valid C string, and the loop stops at its
    // terminator.
    while unsafe { *delim.add(d) != 0 } {
        // SAFETY: this byte was just read by the loop condition.
        if unsafe { c == *delim.add(d) } {
            return true;
        }
        d += 1;
    }
    false
}

///
/// # Description
///
/// Extracts tokens from strings.
///
/// This function locates in the null-terminated string referenced by `*stringp` the first
/// occurrence of any character in the string `delim` and replaces it with a null byte. The
/// location of the next character after the delimiter is stored in `*stringp`. The original
/// value of `*stringp` is returned.
///
/// If no delimiter is found, `*stringp` is set to null and the token (the entire string) is
/// returned. If `*stringp` is initially null, null is returned.
///
/// # Parameters
///
/// - `stringp`: Pointer to a pointer to the string being tokenized.
/// - `delim`: Pointer to a null-terminated string of delimiter characters.
///
/// # Return Value
///
/// Returns a pointer to the original value of `*stringp` (the token), or a null pointer if
/// `*stringp` is null.
///
/// # Safety
///
/// This function is unsafe because:
/// - It performs raw pointer dereferencing and arithmetic.
/// - It modifies the string in place by writing null bytes.
/// - It modifies `*stringp` to advance past the delimiter.
///
#[cfg_attr(not(feature = "std"), unsafe(no_mangle))]
pub unsafe extern "C" fn strsep(stringp: *mut *mut c_char, delim: *const c_char) -> *mut c_char {
    debug_assert!(!stringp.is_null(), "strsep(): null stringp pointer");
    debug_assert!(!delim.is_null(), "strsep(): null delimiter pointer");
    debug_assert!(
        (delim as usize).is_multiple_of(align_of::<c_char>()),
        "strsep(): delimiter pointer is not properly aligned"
    );

    // SAFETY: the caller guarantees that `stringp` is valid for reads and writes.
    let s: *mut c_char = unsafe { *stringp };
    if s.is_null() {
        return core::ptr::null_mut();
    }

    let token: *mut c_char = s;
    let mut i: usize = 0;
    // SAFETY: the caller guarantees that `*stringp` is a valid C string, and the loop stops at its
    // terminator.
    while unsafe { *s.add(i) != 0 } {
        // SAFETY: this byte was just read by the loop condition, and the caller guarantees that
        // `delim` is a valid C string.
        if unsafe { is_delim(*s.add(i), delim) } {
            // SAFETY: `s.add(i)` is a byte of the writable string `*stringp`, before its
            // terminator.
            unsafe { *s.add(i) = 0 as c_char };
            // SAFETY: `s.add(i + 1)` is at most the terminator of the string, and the caller
            // guarantees that `stringp` is valid for writes.
            unsafe { *stringp = s.add(i + 1) };
            return token;
        }
        i += 1;
    }

    // No delimiter found.
    // SAFETY: the caller guarantees that `stringp` is valid for reads and writes.
    unsafe { *stringp = core::ptr::null_mut() };
    token
}

#[cfg(all(test, feature = "std"))]
mod test;
