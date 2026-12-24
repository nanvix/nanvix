// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    mode::OpenMode,
    streams::{
        self,
        FILE,
    },
};
use ::sysapi::{
    ffi::{
        c_char,
        c_int,
        c_void,
    },
    sys_types::{
        c_size_t,
        mode_t,
    },
};

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Opens the file whose pathname is the string pointed to by `pathname` and associates a stream
/// with it.
///
/// # Parameters
///
/// - `pathname`: Pointer to a null-terminated string containing the path of the file to open.
/// - `mode`: Pointer to a null-terminated string specifying the file access mode: `"r"`, `"w"`, or
///   `"a"`, followed, in any order, by any of `+` (open for update), `b` (no effect), `e` (open the
///   descriptor with `O_CLOEXEC`), and `x` (with `w` or `a`, fail if the file exists).
///
/// # Returns
///
/// A pointer to a [`FILE`] object on success, or a null pointer on error.
///
/// # Safety
///
/// This function is unsafe because it dereferences raw pointers. The caller must ensure that:
/// - `pathname` points to a valid, null-terminated string.
/// - `mode` points to a valid, null-terminated mode string.
///
/// # References
///
/// - <https://pubs.opengroup.org/onlinepubs/9799919799/functions/fopen.html>
///
#[cfg_attr(not(feature = "std"), unsafe(no_mangle))]
pub unsafe extern "C" fn fopen(pathname: *const c_char, mode: *const c_char) -> *mut FILE {
    extern "C" {
        fn open(path: *const c_char, flags: c_int, ...) -> c_int;
        fn malloc(size: c_size_t) -> *mut c_void;
        fn close(fd: c_int) -> c_int;
    }

    // The stdio functions are not cancellation points (see `cancellation`).
    let _cancellation: crate::cancellation::CancellationDisabled = crate::cancellation::disable();

    if pathname.is_null() || mode.is_null() {
        return core::ptr::null_mut();
    }

    // SAFETY: mode is non-null and points to a null-terminated string.
    let Some(open_mode) = (unsafe { OpenMode::from_ptr(mode) }) else {
        return core::ptr::null_mut();
    };

    let perm: mode_t = 0o666;

    // SAFETY: pathname is non-null, flags and permissions are valid.
    let fd: c_int = unsafe { open(pathname, open_mode.flags(), perm) };
    if fd < 0 {
        return core::ptr::null_mut();
    }

    // SAFETY: allocating memory for a FILE struct.
    let ptr: *mut c_void = unsafe { malloc(core::mem::size_of::<FILE>() as c_size_t) };
    if ptr.is_null() {
        // SAFETY: fd is a valid open file descriptor.
        unsafe { close(fd) };
        return core::ptr::null_mut();
    }

    let file: *mut FILE = ptr.cast::<FILE>();
    // SAFETY: `file` points to freshly allocated memory of the size of a FILE, and fclose() removes
    // it from the list of open streams before it frees it.
    unsafe {
        file.write(FILE::new(fd));
        (*file).no_writes = c_int::from(open_mode.read_only());
        streams::register(file);
    }

    file
}
