// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Crate Configuration
//==================================================================================================

#![cfg_attr(not(feature = "std"), no_std)]

//==================================================================================================
// Imports
//==================================================================================================

use ::core::{
    ptr,
    slice,
};
use ::sys::error::{
    Error,
    ErrorCode,
};
use ::sysapi::ffi::c_int;
use ::syscall::{
    errno::__errno_location,
    sys::{
        socket::syscall::{
            recv_vector_raw,
            send_vector_raw,
        },
        uio::{
            is_socket,
            transfer_vector,
        },
    },
    unistd,
};
use ::syslog::trace_syscall;
use sysapi::{
    limits::{
        IOV_MAX,
        SSIZE_MAX,
    },
    sys_types::{
        c_size_t,
        c_ssize_t,
        off_t,
        size_t,
    },
    sys_uio::iovec,
};

//==================================================================================================
// Constants
//==================================================================================================

/// An empty I/O vector entry, which fills the unused tail of a local copy of a vector.
const EMPTY_IOVEC: iovec = iovec {
    iov_base: ptr::null_mut(),
    iov_len: 0,
};

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Performs a positioned *gather* write: writes data from a list of `iovcnt` buffers
/// (an `iovec` array) to the file referred to by `fd`, starting at `offset`, without
/// changing the file offset. The buffers are written in array order, each one completely
/// before the next, so a short write of a buffer ends the call. This is a cancellation point.
///
/// # Standard
///
/// `pwritev()` is a BSD/Linux extension and is **not** specified by POSIX. Its semantics
/// combine two POSIX functions: the scatter/gather behaviour of `writev()` and the
/// positioned write of `pwrite()`.
/// - `writev()`: <https://pubs.opengroup.org/onlinepubs/9799919799/functions/writev.html>
/// - `pwrite()`: <https://pubs.opengroup.org/onlinepubs/9799919799/functions/write.html>
///
/// # Parameters
///
/// - `fd`: File descriptor.
/// - `iov`: Pointer to an array of `iovec` structures.
/// - `iovcnt`: Number of elements in the array.
/// - `offset`: Offset to write to.
///
/// # Returns
///
/// Returns a `c_ssize_t`:
/// - On success: the number of bytes written (a non-negative `c_ssize_t`). An error after some
///   bytes were written ends the call with their count.
/// - On failure: `-1`, with `errno` set to indicate the error. In particular, if the
///   sum of the `iov_len` values overflows `SSIZE_MAX`, `errno` is set to `EINVAL`.
///
/// # Safety
///
/// This function is unsafe because:
/// - It may dereference raw pointers.
/// - It may access global variables.
///
/// It is safe to call this function if and only if the following conditions are met:
/// - The `iov` pointer is valid and points to an array of `iovec` structures.
/// - This function is called from multiple threads at the same time.
///
#[unsafe(no_mangle)]
#[trace_syscall]
pub unsafe extern "C" fn pwritev(
    fd: i32,
    iov: *const iovec,
    iovcnt: c_int,
    offset: off_t,
) -> c_ssize_t {
    ::syscall::pthread::testcancel();

    // Check if number of elements in the vector is valid.
    if iovcnt < 0 {
        ::syslog::warn!("pwritev(): invalid iovcnt {iovcnt}");
        *__errno_location() = ErrorCode::InvalidArgument.get();
        return -1;
    }

    // Check if vector base is invalid.
    if iov.is_null() {
        ::syslog::warn!("pwritev(): invalid iov {iov:?}");
        *__errno_location() = ErrorCode::InvalidArgument.get();
        return -1;
    }

    // Check for zero-length vector.
    if iovcnt == 0 {
        return 0;
    }

    // Check every buffer before writing any of them.
    let check_vector = || -> Result<(), Error> {
        let mut total: c_size_t = 0;

        // Traverse i/o vector.
        for i in 0..iovcnt {
            let iov: *const iovec = unsafe { iov.offset(i as isize) };

            // Check if iov is invalid.
            if iov.is_null() {
                ::syslog::warn!("pwritev(): invalid iov {iov:?}");
                return Err(Error::new(ErrorCode::InvalidArgument, "invalid iov"));
            }

            let iov_base: *mut u8 = unsafe { (*iov).iov_base };
            let iov_len: size_t = unsafe { (*iov).iov_len };

            // Check if `iov_base` is invalid.
            if iov_base.is_null() {
                ::syslog::warn!("pwritev(): invalid iov_base {iov_base:?}");
                return Err(Error::new(ErrorCode::InvalidArgument, "invalid iov_base"));
            }

            // Check if `iov_len` is invalid.
            if iov_len == 0 {
                ::syslog::warn!("pwritev(): invalid iov_len {iov_len}");
                return Err(Error::new(ErrorCode::InvalidArgument, "invalid iov_len"));
            }

            // Guard against ssize_t overflow (POSIX: EINVAL).
            total = match total.checked_add(iov_len as c_size_t) {
                Some(sum) if sum <= SSIZE_MAX as c_size_t => sum,
                _ => {
                    ::syslog::warn!("pwritev(): iovec length overflows SSIZE_MAX");
                    return Err(Error::new(ErrorCode::InvalidArgument, "iovec length overflow"));
                },
            };
        }

        Ok(())
    };

    if let Err(error) = check_vector() {
        ::syslog::warn!("pwritev(): invalid vector (errno={:?})", error);
        *__errno_location() = error.code.get();
        return -1;
    }

    // Write the buffers in order, at consecutive offsets, until one of them is written short. The
    // buffers may hold uninitialized bytes, such as the padding of a structure, so they are passed on
    // as raw pointers rather than as slices.
    let vector: &[iovec] = slice::from_raw_parts(iov, iovcnt as usize);
    match ::syscall::pthread::testcancel_if_interrupted(transfer_vector(
        vector,
        |buffer, written| {
            unsafe {
                unistd::syscall::pwrite_raw(
                    fd,
                    buffer.iov_base.cast_const(),
                    buffer.iov_len,
                    offset + written as off_t,
                )
            }
            .map(|count| count as usize)
        },
    )) {
        Ok(count) => count as c_ssize_t,
        Err(error) => {
            ::syslog::warn!("pwritev(): write failed (errno={:?})", error);
            *__errno_location() = error.code.get();
            -1
        },
    }
}

///
/// # Description
///
/// Reads data from a file descriptor, at a given offset, into a list of `iovcnt` buffers (an
/// `iovec` array). The buffers are filled in array order, each one completely before the next, so
/// a short read into a buffer ends the call. This is a cancellation point.
///
/// # Parameters
///
/// - `fd`: File descriptor.
/// - `iov`: Pointer to an array of `iovec` structures.
/// - `iovcnt`: Number of elements in the array.
/// - `offset`: Offset to read from.
///
/// # Returns
///
/// Upon successful completion, `preadv()` returns the number of bytes read. An error after some
/// bytes were read ends the call with their count. Otherwise, it returns `-1` and sets `errno` to
/// indicate the error.
///
/// # Safety
///
/// This function is unsafe because:
/// - It may dereference raw pointers.
/// - It may access global variables.
///
/// It is safe to call this function if and only if the following conditions are met:
/// // - The `iov` pointer is valid and points to an array of `iovec` structures.
/// // - This function is called from multiple threads at the same time.
///
#[unsafe(no_mangle)]
#[trace_syscall]
pub unsafe extern "C" fn preadv(
    fd: i32,
    iov: *const iovec,
    iovcnt: i32,
    offset: off_t,
) -> c_ssize_t {
    ::syscall::pthread::testcancel();

    // Check if number of elements in the vector is valid.
    if (iovcnt < 0) || (iovcnt > IOV_MAX as i32) {
        ::syslog::warn!("preadv(): invalid iovcnt {iovcnt}");
        *__errno_location() = ErrorCode::InvalidArgument.get();
        return -1;
    }

    // Check if vector base is invalid.
    if iov.is_null() {
        ::syslog::warn!("preadv(): invalid iov {iov:?}");
        *__errno_location() = ErrorCode::InvalidArgument.get();
        return -1;
    }

    // Check for zero-length vector.
    if iovcnt == 0 {
        return 0;
    }

    // Check every buffer before reading into any of them.
    let check_vector = || -> Result<(), Error> {
        // Traverse i/o vector.
        for i in 0..iovcnt {
            let iov: *const iovec = unsafe { iov.offset(i as isize) };

            // Check if base address is invalid.
            if iov.is_null() {
                ::syslog::warn!("preadv(): invalid iov {iov:?}");
                return Err(Error::new(ErrorCode::InvalidArgument, "invalid iov"));
            }

            let iov_base: *mut u8 = unsafe { (*iov).iov_base };

            // Check if base address is invalid.
            if iov_base.is_null() {
                ::syslog::warn!("preadv(): invalid iov_base {iov_base:?}");
                return Err(Error::new(ErrorCode::InvalidArgument, "invalid iov_base"));
            }
        }

        Ok(())
    };

    if let Err(error) = check_vector() {
        ::syslog::warn!("preadv(): invalid vector (errno={:?})", error);
        *__errno_location() = error.code.get();
        return -1;
    }

    // Read into the buffers in order, from consecutive offsets, until one of them is filled short. A
    // buffer may overlap the caller's vector, so read into the buffers through a copy of the vector:
    // no reference to memory that a read writes into may live across the read. The buffers may be
    // uninitialized, so they are passed on as raw pointers rather than as slices.
    let mut vector: [iovec; IOV_MAX] = [EMPTY_IOVEC; IOV_MAX];
    ptr::copy_nonoverlapping(iov, vector.as_mut_ptr(), iovcnt as usize);
    match ::syscall::pthread::testcancel_if_interrupted(transfer_vector(
        &vector[..iovcnt as usize],
        |buffer, read| {
            unsafe {
                unistd::pread_raw(fd, buffer.iov_base, buffer.iov_len, offset + read as off_t)
            }
            .map(|count| count as usize)
        },
    )) {
        Ok(count) => count as c_ssize_t,
        Err(error) => {
            ::syslog::warn!("preadv(): read failed (errno={:?})", error);
            *__errno_location() = error.code.get();
            -1
        },
    }
}

///
/// # Description
///
/// Reads a vector of data from a file. The buffers are filled in array order, each one completely
/// before the next, so a short read into a buffer ends the call: a read from a stream returns the
/// bytes that it holds instead of waiting for more. A socket receives a single message, which fills
/// the buffers in order, as `recvmsg()` does. This is a cancellation point.
///
/// # Parameters
///
/// - `fd`: File descriptor.
/// - `iov`: Pointer to an array of `iovec` structures.
/// - `iovcnt`: Number of elements in the array.
///
/// # Returns
///
/// Upon successful completion, `readv()` returns the number of bytes read. An error after some
/// bytes were read ends the call with their count. Otherwise, it returns `-1` and sets `errno` to
/// indicate the error.
///
/// # Safety
///
/// This function is unsafe because:
/// - It may dereference raw pointers.
/// - It may access global variables.
///
/// It is safe to call this function if and only if the following conditions are met:
/// - The `iov` pointer is valid and points to an array of `iovec` structures.
/// - This function is called from multiple threads at the same time.
///
#[unsafe(no_mangle)]
#[trace_syscall]
pub unsafe extern "C" fn readv(fd: i32, iov: *const iovec, iovcnt: i32) -> c_ssize_t {
    ::syscall::pthread::testcancel();

    // Check if number of elements in the vector is valid.
    if (iovcnt < 0) || (iovcnt > IOV_MAX as i32) {
        ::syslog::warn!("readv(): invalid iovcnt {iovcnt}");
        *__errno_location() = ErrorCode::InvalidArgument.get();
        return -1;
    }

    // Check if vector base is invalid.
    if iov.is_null() {
        ::syslog::warn!("readv(): invalid iov {iov:?}");
        *__errno_location() = ErrorCode::InvalidArgument.get();
        return -1;
    }

    // Check for zero-length vector.
    if iovcnt == 0 {
        return 0;
    }

    // Check every buffer before reading into any of them.
    let check_vector = || -> Result<(), Error> {
        // Traverse i/o vector.
        for i in 0..iovcnt {
            let iov: *const iovec = unsafe { iov.offset(i as isize) };

            // Check if base address is invalid.
            if iov.is_null() {
                ::syslog::warn!("readv(): invalid iov {iov:?}");
                return Err(Error::new(ErrorCode::InvalidArgument, "invalid iov"));
            }

            let iov_base: *mut u8 = unsafe { (*iov).iov_base };

            // Check if base address is invalid.
            if iov_base.is_null() {
                ::syslog::warn!("readv(): invalid iov_base {iov_base:?}");
                return Err(Error::new(ErrorCode::InvalidArgument, "invalid iov_base"));
            }
        }

        Ok(())
    };

    if let Err(error) = check_vector() {
        ::syslog::warn!("readv(): invalid vector (errno={:?})", error);
        *__errno_location() = error.code.get();
        return -1;
    }

    // Read into the buffers in order, until one of them is filled short. A buffer may overlap the
    // caller's vector, so read into the buffers through a copy of the vector: no reference to memory
    // that a read writes into may live across the read. The buffers may be uninitialized, so they
    // are passed on as raw pointers rather than as slices.
    let mut vector: [iovec; IOV_MAX] = [EMPTY_IOVEC; IOV_MAX];
    ptr::copy_nonoverlapping(iov, vector.as_mut_ptr(), iovcnt as usize);
    let vector: &[iovec] = &vector[..iovcnt as usize];
    let result: Result<usize, Error> = if is_socket(fd) {
        // A socket receives a single message into the buffers, as `recvmsg()` does: a receive per
        // buffer would cut a datagram short, and take the next one into the next buffer.
        // SAFETY: the caller guarantees that the buffers of the vector are valid for writes.
        unsafe { recv_vector_raw(fd, vector) }
    } else {
        transfer_vector(vector, |buffer, _read| {
            unsafe { unistd::read_raw(fd, buffer.iov_base, buffer.iov_len) }
                .map(|count| count as usize)
        })
    };
    match ::syscall::pthread::testcancel_if_interrupted(result) {
        Ok(count) => count as c_ssize_t,
        Err(error) => {
            ::syslog::warn!("readv(): read failed (errno={:?})", error);
            *__errno_location() = error.code.get();
            -1
        },
    }
}

///
/// # Description
///
/// Performs a *gather* write: writes data from a list of `iovcnt` buffers (an `iovec`
/// array) to the file referred to by `fd`, advancing the file offset. The buffers are
/// written in array order, each one completely before the next, so a short write of a
/// buffer ends the call, and the bytes written are a prefix of the concatenated data. A socket
/// sends the buffers as a single message, as `sendmsg()` does. This is a cancellation point.
///
/// # Standard
///
/// `writev()`: <https://pubs.opengroup.org/onlinepubs/9799919799/functions/writev.html>
///
/// # Parameters
///
/// - `fd`: File descriptor.
/// - `iov`: Pointer to an array of `iovec` structures.
/// - `iovcnt`: Number of elements in the array.
///
/// # Returns
///
/// Returns a `c_ssize_t`:
/// - On success: the number of bytes written (a non-negative `c_ssize_t`). An error after some
///   bytes were written ends the call with their count.
/// - On failure: `-1`, with `errno` set to indicate the error. In particular, if the
///   sum of the `iov_len` values overflows `SSIZE_MAX`, `errno` is set to `EINVAL`.
///
/// # Safety
///
/// This function is unsafe because:
/// - It may dereference raw pointers.
/// - It may access global variables.
///
/// It is safe to call this function if and only if the following conditions are met:
/// - The `iov` pointer is valid and points to an array of `iovec` structures.
/// - This function is called from multiple threads at the same time.
///
#[unsafe(no_mangle)]
#[trace_syscall]
pub unsafe extern "C" fn writev(fd: c_int, iov: *const iovec, iovcnt: c_int) -> c_ssize_t {
    ::syscall::pthread::testcancel();

    // Check if number of elements in the vector is valid.
    if iovcnt < 0 {
        ::syslog::warn!("writev(): invalid iovcnt {iovcnt}");
        *__errno_location() = ErrorCode::InvalidArgument.get();
        return -1;
    }

    // Check if vector base is invalid.
    if iov.is_null() {
        ::syslog::warn!("writev(): invalid iov {iov:?}");
        *__errno_location() = ErrorCode::InvalidArgument.get();
        return -1;
    }

    // Check for zero-length vector.
    if iovcnt == 0 {
        return 0;
    }

    // Check every buffer before writing any of them.
    let check_vector = || -> Result<(), Error> {
        let mut total: c_size_t = 0;

        // Traverse i/o vector.
        for i in 0..iovcnt {
            let iov: *const iovec = unsafe { iov.offset(i as isize) };

            // Check if iov is invalid.
            if iov.is_null() {
                ::syslog::warn!("writev(): invalid iov {iov:?}");
                return Err(Error::new(ErrorCode::InvalidArgument, "invalid iov"));
            }

            let iov_base: *mut u8 = unsafe { (*iov).iov_base };
            let iov_len: size_t = unsafe { (*iov).iov_len };

            // Check if `iov_base` is invalid.
            if iov_base.is_null() {
                ::syslog::warn!("writev(): invalid iov_base {iov_base:?}");
                return Err(Error::new(ErrorCode::InvalidArgument, "invalid iov_base"));
            }

            // Check if `iov_len` is invalid.
            if iov_len == 0 {
                ::syslog::warn!("writev(): invalid iov_len {iov_len}");
                return Err(Error::new(ErrorCode::InvalidArgument, "invalid iov_len"));
            }

            // Guard against ssize_t overflow (POSIX: EINVAL).
            total = match total.checked_add(iov_len as c_size_t) {
                Some(sum) if sum <= SSIZE_MAX as c_size_t => sum,
                _ => {
                    ::syslog::warn!("writev(): iovec length overflows SSIZE_MAX");
                    return Err(Error::new(ErrorCode::InvalidArgument, "iovec length overflow"));
                },
            };
        }

        Ok(())
    };

    if let Err(error) = check_vector() {
        ::syslog::warn!("writev(): invalid vector (errno={:?})", error);
        *__errno_location() = error.code.get();
        return -1;
    }

    // Write the buffers in order, until one of them is written short. The buffers may hold
    // uninitialized bytes, such as the padding of a structure, so they are passed on as raw pointers
    // rather than as slices.
    let vector: &[iovec] = slice::from_raw_parts(iov, iovcnt as usize);
    let result: Result<usize, Error> = if is_socket(fd) {
        // A socket sends the buffers as a single message, as `sendmsg()` does: a send per buffer
        // would split a datagram.
        // SAFETY: the caller guarantees that the buffers of the vector are valid for reads.
        unsafe { send_vector_raw(fd, vector, 0) }
    } else {
        transfer_vector(vector, |buffer, _written| {
            unsafe { unistd::syscall::write_raw(fd, buffer.iov_base.cast_const(), buffer.iov_len) }
                .map(|count| count as usize)
        })
    };
    match ::syscall::pthread::testcancel_if_interrupted(result) {
        Ok(count) => count as c_ssize_t,
        Err(error) => {
            ::syslog::warn!("writev(): write failed (errno={:?})", error);
            *__errno_location() = error.code.get();
            -1
        },
    }
}
