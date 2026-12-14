// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use ::core::ffi::CStr;
use ::sys::error::{
    Error,
    ErrorCode,
};
use ::sysapi::{
    ffi::{
        c_char,
        c_int,
    },
    sys_statvfs::{
        statvfs as statvfs_t,
        FileSystemStatistics,
    },
};
use ::syscall::errno::__errno_location;
use ::syslog::trace_libcall;

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Retrieves file-system statistics for the file system that contains the file named by
/// `path` and stores them in the `statvfs` structure pointed to by `buf`.
///
/// # Parameters
///
/// - `path`: Null-terminated pathname of any file within the queried file system.
/// - `buf`: Pointer to a `struct statvfs` to be filled in on success.
///
/// # Returns
///
/// On success returns `0` and populates `*buf`. On failure returns `-1` and sets `errno`.
///
/// # Notes
///
/// On a 32-bit target, a block count that does not fit in `fsblkcnt_t` is scaled into a larger
/// block size, which keeps the byte totals, and a file-node count that does not fit saturates.
///
/// # Safety
///
/// This function is unsafe because it dereferences raw pointers supplied by foreign callers.
/// It is safe to call this function if `path` is null or points to a valid, null-terminated C
/// string, and `buf` is null or points to writable storage for a `struct statvfs`.
///
#[unsafe(no_mangle)]
#[trace_libcall]
pub unsafe extern "C" fn statvfs(path: *const c_char, buf: *mut statvfs_t) -> c_int {
    if path.is_null() || buf.is_null() {
        ::syslog::trace!("statvfs(): null pointer (path={:p}, buf={:p})", path, buf);
        *__errno_location() = ErrorCode::BadAddress.get();
        return -1;
    }
    let path: &str = match CStr::from_ptr(path).to_str() {
        Ok(path) => path,
        Err(_) => {
            ::syslog::trace!("statvfs(): invalid path");
            *__errno_location() = ErrorCode::InvalidArgument.get();
            return -1;
        },
    };
    store(::syscall::sys::statvfs::statvfs(path), buf)
}

///
/// # Description
///
/// Retrieves file-system statistics for the file system that contains the open file
/// referred to by `fd` and stores them in the `statvfs` structure pointed to by `buf`.
///
/// # Parameters
///
/// - `fd`: An open file descriptor referring to any file within the queried file system.
/// - `buf`: Pointer to a `struct statvfs` to be filled in on success.
///
/// # Returns
///
/// On success returns `0` and populates `*buf`. On failure returns `-1` and sets `errno`.
///
/// # Notes
///
/// The values are converted as for [`statvfs()`].
///
/// # Safety
///
/// This function is unsafe because it dereferences a raw pointer supplied by foreign callers.
/// It is safe to call this function if `buf` is null or points to writable storage for a
/// `struct statvfs`.
///
#[unsafe(no_mangle)]
#[trace_libcall]
pub unsafe extern "C" fn fstatvfs(fd: c_int, buf: *mut statvfs_t) -> c_int {
    if buf.is_null() {
        ::syslog::trace!("fstatvfs(): null buffer (fd={})", fd);
        *__errno_location() = ErrorCode::BadAddress.get();
        return -1;
    }
    store(::syscall::sys::statvfs::fstatvfs(fd), buf)
}

/// Stores the result of a request for file-system statistics in `*buf`, or its error in `errno`.
///
/// # Safety
///
/// `buf` must point to writable storage for a `struct statvfs`.
unsafe fn store(result: Result<FileSystemStatistics, Error>, buf: *mut statvfs_t) -> c_int {
    match result {
        Ok(stats) => {
            *buf = stats.to_statvfs();
            0
        },
        Err(error) => {
            ::syslog::trace!("store(): failed (error={:?})", error);
            *__errno_location() = error.code.get();
            -1
        },
    }
}
