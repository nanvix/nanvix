// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    c_len,
    dot_ptr,
};
use ::sysapi::ffi::{
    c_char,
    c_uchar,
};

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Reports the final component of the path name `path`.
///
/// Trailing `'/'` characters are not counted as part of the path. If `path` consists entirely of
/// `'/'` characters, then `"/"` is returned. If `path` is a null pointer or points to an empty
/// string, then `"."` is returned.
///
/// This function may modify the string pointed to by `path` and may return a pointer into it. When
/// `path` is a null pointer, points to an empty string, or consists entirely of `'/'` characters,
/// the returned pointer may reference read-only storage that the caller must not modify; copy the
/// result first if it needs to be changed. The function is thread-safe.
///
/// # Parameters
///
/// - `path`: The path name to inspect. May be modified in place.
///
/// # Returns
///
/// A pointer to a string that is the final component of `path`.
///
/// # Safety
///
/// This function is unsafe because:
/// - It dereferences the raw pointer `path`.
/// - It performs pointer arithmetic over `path` without bounds checking.
///
/// # References
///
/// - <https://pubs.opengroup.org/onlinepubs/9799919799/functions/basename.html>
///
#[cfg_attr(not(feature = "std"), unsafe(no_mangle))]
pub unsafe extern "C" fn basename(path: *mut c_char) -> *mut c_char {
    // SAFETY: `path` is read only when it is not null, and the caller guarantees that it then points
    // to a valid C string.
    if path.is_null() || unsafe { *path } == 0 {
        return dot_ptr();
    }

    let p: *mut c_uchar = path.cast::<c_uchar>();
    // SAFETY: `p` points to a valid, non-empty C string.
    let mut i: usize = unsafe { c_len(p) } - 1;

    // Strip trailing slashes, but keep at least the first byte so an all-slash path stays "/".
    // SAFETY: `i < c_len(p)`, so `p + i` is a byte of the string.
    while i != 0 && unsafe { *p.add(i) } == b'/' {
        // SAFETY: same as above, and the caller allows `path` to be modified.
        unsafe { *p.add(i) = 0 };
        i -= 1;
    }

    // Back up to the first byte of the final component.
    // SAFETY: `0 < i < c_len(p)`, so `p + i - 1` is a byte of the string.
    while i != 0 && unsafe { *p.add(i - 1) } != b'/' {
        i -= 1;
    }

    // SAFETY: `i < c_len(p)`, so the result points into the string.
    unsafe { path.add(i) }
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(all(test, feature = "std"))]
mod test;
