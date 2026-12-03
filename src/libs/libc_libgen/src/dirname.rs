// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    c_len,
    dot_ptr,
    slash_ptr,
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
/// Reports the parent directory portion of the path name `path`.
///
/// Trailing `'/'` characters are not counted as part of the path. If `path` does not contain a
/// `'/'`, then `"."` is returned. If `path` is a null pointer or points to an empty string, then
/// `"."` is returned.
///
/// This function may modify the string pointed to by `path` and may return a pointer into it. When
/// `path` is a null pointer, points to an empty string, contains no `'/'`, or names the root
/// directory, the returned pointer may reference read-only storage that the caller must not modify;
/// copy the result first if it needs to be changed. The function is thread-safe.
///
/// # Parameters
///
/// - `path`: The path name to inspect. May be modified in place.
///
/// # Returns
///
/// A pointer to a string that is the parent directory of `path`.
///
/// # Safety
///
/// This function is unsafe because:
/// - It dereferences the raw pointer `path`.
/// - It performs pointer arithmetic over `path` without bounds checking.
///
/// # References
///
/// - <https://pubs.opengroup.org/onlinepubs/9799919799/functions/dirname.html>
///
#[cfg_attr(not(feature = "std"), unsafe(no_mangle))]
pub unsafe extern "C" fn dirname(path: *mut c_char) -> *mut c_char {
    // SAFETY: `path` is read only when it is not null, and the caller guarantees that it then points
    // to a valid C string.
    if path.is_null() || unsafe { *path } == 0 {
        return dot_ptr();
    }

    let p: *mut c_uchar = path.cast::<c_uchar>();
    // SAFETY: `p` points to a valid, non-empty C string.
    let mut i: usize = unsafe { c_len(p) } - 1;

    // Strip trailing slashes; a path consisting solely of slashes resolves to the root.
    loop {
        // SAFETY: `i < c_len(p)`, so `p + i` is a byte of the string.
        if unsafe { *p.add(i) } != b'/' {
            break;
        }
        if i == 0 {
            return slash_ptr();
        }
        i -= 1;
    }

    // Skip the trailing (basename) component; with no separator the directory is the cwd.
    loop {
        // SAFETY: `i < c_len(p)`, so `p + i` is a byte of the string.
        if unsafe { *p.add(i) } == b'/' {
            break;
        }
        if i == 0 {
            return dot_ptr();
        }
        i -= 1;
    }

    // Strip the slash(es) separating the directory from the basename; all slashes means root.
    loop {
        // SAFETY: `i < c_len(p)`, so `p + i` is a byte of the string.
        if unsafe { *p.add(i) } != b'/' {
            break;
        }
        if i == 0 {
            return slash_ptr();
        }
        i -= 1;
    }

    // SAFETY: `i + 1 < c_len(p)`, as `p + i + 1` holds a slash, and the caller allows `path` to be
    // modified.
    unsafe { *p.add(i + 1) = 0 };
    path
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(all(test, feature = "std"))]
mod test;
