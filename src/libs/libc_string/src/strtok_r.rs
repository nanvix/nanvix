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
/// Extracts tokens from strings (reentrant version).
///
/// This function breaks a string into a sequence of zero or more non-empty tokens. On the first
/// call, `s` should point to the string to be parsed. On subsequent calls to obtain subsequent
/// tokens, `s` should be null. The `saveptr` argument is used to maintain context between
/// successive calls that parse the same string.
///
/// # Parameters
///
/// - `s`: Pointer to the string to tokenize, or null for subsequent calls.
/// - `delim`: Pointer to a null-terminated string of delimiter characters.
/// - `saveptr`: Pointer to a `*mut c_char` variable used to maintain context.
///
/// # Return Value
///
/// Returns a pointer to the next token, or a null pointer if there are no more tokens.
///
/// # Safety
///
/// This function is unsafe because:
/// - It performs raw pointer dereferencing and arithmetic.
/// - It writes null bytes into the original string to terminate tokens.
/// - It writes the continuation pointer through `saveptr`.
///
#[cfg_attr(not(feature = "std"), unsafe(no_mangle))]
pub unsafe extern "C" fn strtok_r(
    s: *mut c_char,
    delim: *const c_char,
    saveptr: *mut *mut c_char,
) -> *mut c_char {
    debug_assert!(!delim.is_null(), "strtok_r(): null delimiter pointer");
    debug_assert!(!saveptr.is_null(), "strtok_r(): null saveptr");
    debug_assert!(
        (delim as usize).is_multiple_of(align_of::<c_char>()),
        "strtok_r(): delimiter pointer is not properly aligned"
    );

    // SAFETY: the caller guarantees that `saveptr` is valid for reads and writes.
    let mut current: *mut c_char = if !s.is_null() { s } else { unsafe { *saveptr } };

    if current.is_null() {
        return core::ptr::null_mut();
    }

    // Skip leading delimiters.
    // SAFETY: the caller guarantees that the string being tokenized and `delim` are valid C
    // strings, and `current` has not passed the terminator of the former.
    while unsafe { *current != 0 && is_delim(*current, delim) } {
        // SAFETY: `*current` is not the terminator, so `current.add(1)` stays within the string.
        unsafe { current = current.add(1) };
    }

    // SAFETY: `current` has not passed the terminator of the string being tokenized.
    if unsafe { *current == 0 } {
        // SAFETY: the caller guarantees that `saveptr` is valid for reads and writes.
        unsafe { *saveptr = core::ptr::null_mut() };
        return core::ptr::null_mut();
    }

    let token: *mut c_char = current;

    // Find end of token.
    // SAFETY: the caller guarantees that the string being tokenized and `delim` are valid C
    // strings, and `current` has not passed the terminator of the former.
    while unsafe { *current != 0 && !is_delim(*current, delim) } {
        // SAFETY: `*current` is not the terminator, so `current.add(1)` stays within the string.
        unsafe { current = current.add(1) };
    }

    // SAFETY: `current` has not passed the terminator of the string being tokenized.
    if unsafe { *current != 0 } {
        // SAFETY: `*current` is a delimiter inside the writable string being tokenized.
        unsafe { *current = 0 as c_char };
        // SAFETY: `current.add(1)` stays within the string being tokenized, and the caller
        // guarantees that `saveptr` is valid for writes.
        unsafe { *saveptr = current.add(1) };
    } else {
        // SAFETY: the caller guarantees that `saveptr` is valid for reads and writes.
        unsafe { *saveptr = core::ptr::null_mut() };
    }

    token
}

#[cfg(all(test, feature = "std"))]
mod test;
