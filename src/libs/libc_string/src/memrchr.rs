// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use ::core::mem::align_of;
use ::sysapi::{
    ffi::{
        c_int,
        c_uchar,
        c_void,
    },
    sys_types::c_size_t,
};

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Scans memory for a byte in reverse.
///
/// This function scans the initial `n` bytes of the memory area pointed to by `s` for the last
/// instance of `c`. Both `c` and the bytes of the memory area are interpreted as unsigned chars.
///
/// # Parameters
///
/// - `s`: Pointer to the memory area to search.
/// - `c`: Byte value to search for.
/// - `n`: Number of bytes to search.
///
/// # Return Value
///
/// Returns a pointer to the last matching byte, or a null pointer if the byte is not found within
/// the first `n` bytes.
///
/// # Safety
///
/// This function is unsafe because:
/// - It performs raw pointer dereferencing and arithmetic.
/// - It reads from the memory region pointed to by `s` without bounds checking.
///
#[cfg_attr(not(feature = "std"), unsafe(no_mangle))]
pub unsafe extern "C" fn memrchr(s: *const c_void, c: c_int, n: c_size_t) -> *mut c_void {
    debug_assert!(!s.is_null(), "memrchr(): null pointer");
    debug_assert!(
        (s as usize).is_multiple_of(align_of::<c_uchar>()),
        "memrchr(): pointer is not properly aligned"
    );

    let target: c_uchar = c.to_le_bytes()[0];
    let p: *const c_uchar = s.cast::<c_uchar>();
    let n: usize = n as usize;
    let mut i: usize = n;
    while i > 0 {
        i -= 1;
        // SAFETY: `i < n`, and the caller guarantees that `s` is readable for `n` bytes.
        if unsafe { *p.add(i) == target } {
            // SAFETY: `i < n`, so the result stays within the `n` bytes at `s`.
            return unsafe { s.add(i).cast_mut() };
        }
    }

    core::ptr::null_mut()
}

#[cfg(all(test, feature = "std"))]
mod test;
