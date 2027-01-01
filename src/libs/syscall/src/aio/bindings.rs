// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    errno::__errno_location,
    semaphore::bindings::to_status,
};
use ::sys::error::Error;
use ::sysapi::{
    aio::aiocb,
    ffi::c_int,
    signal::sigevent,
    sys_types::c_ssize_t,
    time::timespec,
};
use ::syslog::trace_libcall;

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Queues an asynchronous read of `aio_nbytes` bytes from the file descriptor `aio_fildes` into the
/// buffer `aio_buf`, at the offset `aio_offset` if the descriptor can seek. A worker thread runs the
/// requests of the process one at a time, in the order in which they were queued. Until the request
/// completes, `aio_error()` returns `EINPROGRESS`, and then `aio_return()` returns what `read()`
/// would have. The request holds a duplicate of `aio_fildes` until it completes, so that it reads
/// from the file that `aio_fildes` referred to when it was queued, even if `aio_fildes` is closed
/// meanwhile. The duplicate is a descriptor of the process that the program did not open, on which
/// `dup2()`, `dup3()`, and `close()` are undefined.
///
/// # Parameters
///
/// - `aiocbp`: Control block of the request. Its notification method must be `SIGEV_NONE`, or
///   `SIGEV_THREAD` with a function, which a helper thread of the C library calls with
///   `sigev_value` once the request completed (`sigev_notify_attributes` is ignored), and its
///   priority offset non-negative. Requests are not prioritized, and `aio_lio_opcode` is ignored.
///
/// # Returns
///
/// Upon successful completion, `0` is returned once the request is queued. Otherwise, `-1` is
/// returned and `errno` is set to indicate the error: `EINVAL` if the control block is null or
/// invalid, or `EAGAIN` if the process has `AIO_MAX` requests in progress already, if no descriptor
/// is free below the soft limit on open files for the duplicate of `aio_fildes`, or if the worker,
/// or the helper thread that calls the function of the notification, cannot start. Other errors,
/// such as `EBADF`, end the request instead.
///
/// # Safety
///
/// This function is unsafe because it dereferences raw pointers, and because the request accesses
/// the control block and the buffer once it returns.
///
/// It is safe to call this function if `aiocbp` is null or points to a control block whose
/// `aio_fildes`, `aio_offset`, `aio_buf`, `aio_nbytes`, `aio_reqprio`, and
/// `aio_sigevent.sigev_notify` members are set, and also `aio_sigevent.sigev_notify_function` and
/// `aio_sigevent.sigev_value` with `SIGEV_THREAD`, and if the control block and the buffer stay
/// valid, and unused, until the request completes.
///
/// # References
///
/// - <https://pubs.opengroup.org/onlinepubs/9799919799/functions/aio_read.html>
///
#[unsafe(no_mangle)]
#[trace_libcall]
pub unsafe extern "C" fn aio_read(aiocbp: *mut aiocb) -> c_int {
    // SAFETY: the caller guarantees the requirements of `aio_read()`.
    to_status("aio_read", unsafe { crate::aio::aio_read(aiocbp) }.map_err(|error| error.code))
}

///
/// # Description
///
/// Queues an asynchronous write of `aio_nbytes` bytes from the buffer `aio_buf` to the file
/// descriptor `aio_fildes`, as `aio_read()` queues a read. It writes at the offset `aio_offset` if
/// the descriptor can seek and its open file description was not opened with `O_APPEND`, in which
/// case the writes append in the order of their requests. Once the request completes,
/// `aio_return()` returns what `write()` would have.
///
/// # Parameters
///
/// - `aiocbp`: Control block of the request, as for `aio_read()`.
///
/// # Returns
///
/// As for `aio_read()`.
///
/// # Safety
///
/// As for `aio_read()`.
///
/// # References
///
/// - <https://pubs.opengroup.org/onlinepubs/9799919799/functions/aio_write.html>
///
#[unsafe(no_mangle)]
#[trace_libcall]
pub unsafe extern "C" fn aio_write(aiocbp: *mut aiocb) -> c_int {
    // SAFETY: the caller guarantees the requirements of `aio_write()`.
    to_status("aio_write", unsafe { crate::aio::aio_write(aiocbp) }.map_err(|error| error.code))
}

///
/// # Description
///
/// Returns the error status of an asynchronous I/O request: `EINPROGRESS` until it completes, and
/// then `0` if it succeeded, or the error that it failed with, also once `aio_return()` retrieved
/// its return status. It is async-signal-safe. Programs poll it, so it is not traced.
///
/// # Parameters
///
/// - `aiocbp`: Control block of the request.
///
/// # Returns
///
/// Upon successful completion, the error status is returned. Otherwise, `-1` is returned and
/// `errno` is set to `EINVAL`: the control block is null, or describes no request.
///
/// # Safety
///
/// This function is unsafe because it dereferences a raw pointer. It is safe to call it if `aiocbp`
/// is null or points to a valid control block.
///
/// # References
///
/// - <https://pubs.opengroup.org/onlinepubs/9799919799/functions/aio_error.html>
///
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aio_error(aiocbp: *const aiocb) -> c_int {
    // SAFETY: the caller guarantees that `aiocbp` is null or points to a valid control block.
    unsafe { crate::aio::aio_error(aiocbp) }.unwrap_or_else(|error| {
        // SAFETY: `__errno_location()` returns a valid pointer to the `errno` of the caller.
        unsafe { *__errno_location() = error.code.get() };
        -1
    })
}

///
/// # Description
///
/// Returns the return status of an asynchronous I/O request that completed: what `read()` or
/// `write()` would have returned. It retrieves the return status of a request once, and then the
/// control block may queue another request. It is async-signal-safe. Programs may poll it, so it is
/// not traced.
///
/// # Parameters
///
/// - `aiocbp`: Control block of the request.
///
/// # Returns
///
/// Upon successful completion, the return status is returned. Otherwise, `-1` is returned and
/// `errno` is set to `EINVAL`: the control block is null, describes no request, or describes a
/// request that is in progress, or whose return status was retrieved already.
///
/// # Safety
///
/// This function is unsafe because it dereferences a raw pointer. It is safe to call it if `aiocbp`
/// is null or points to a valid control block.
///
/// # References
///
/// - <https://pubs.opengroup.org/onlinepubs/9799919799/functions/aio_return.html>
///
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aio_return(aiocbp: *mut aiocb) -> c_ssize_t {
    // SAFETY: the caller guarantees that `aiocbp` is null or points to a valid control block.
    unsafe { crate::aio::aio_return(aiocbp) }.unwrap_or_else(|error| {
        // SAFETY: `__errno_location()` returns a valid pointer to the `errno` of the caller.
        unsafe { *__errno_location() = error.code.get() };
        -1
    })
}

///
/// # Description
///
/// Waits until one of the asynchronous I/O requests of a list completed, or until a timeout passes.
/// It returns at once if one of them, null entries aside, is not in progress, or if none is listed.
/// It checks the requests at intervals of up to ten milliseconds. It is async-signal-safe. It is not
/// traced, as a handler that ran on return from the kernel call of the trace, before the wait
/// counts the handlers, would not interrupt the wait. It is a cancellation point.
///
/// # Parameters
///
/// - `list`: Control blocks of the requests. Null entries are ignored.
/// - `nent`: Number of entries of `list`.
/// - `timeout`: Longest time to wait, which the monotonic clock measures, or null to wait without a
///   limit.
///
/// # Returns
///
/// Upon successful completion, `0` is returned. Otherwise, `-1` is returned and `errno` is set to
/// indicate the error: `EAGAIN` if no request completed before the timeout passed, `EINTR` if the
/// handler of a caught signal ran, or `EINVAL` if `nent` is negative, if `list` is null and `nent`
/// is not zero, or if `timeout` is invalid.
///
/// # Safety
///
/// This function is unsafe because it dereferences raw pointers. It is safe to call it if `list` is
/// null or points to `nent` entries, each of which is null or points to a valid control block, and
/// if `timeout` is null or points to a valid time interval.
///
/// # References
///
/// - <https://pubs.opengroup.org/onlinepubs/9799919799/functions/aio_suspend.html>
///
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aio_suspend(
    list: *const *const aiocb,
    nent: c_int,
    timeout: *const timespec,
) -> c_int {
    // SAFETY: the caller guarantees the requirements of `aio_suspend()`, which checks for a
    // cancellation request on entry itself, once it counts the handlers that interrupt its wait.
    let result: Result<(), Error> = unsafe { crate::aio::aio_suspend(list, nent, timeout) };
    let result: Result<(), Error> = crate::pthread::testcancel_if_interrupted(result);
    to_status("aio_suspend", result.map_err(|error| error.code))
}

///
/// # Description
///
/// Cancels the asynchronous I/O requests on a file descriptor that are queued, or only one of them.
/// A canceled request completes: `aio_error()` returns `ECANCELED`, and `aio_return()` returns `-1`.
/// The request that the worker thread runs cannot be canceled.
///
/// # Parameters
///
/// - `fildes`: File descriptor.
/// - `aiocbp`: Control block of the request to cancel, whose descriptor is `fildes`, or null to
///   cancel all the requests on `fildes`.
///
/// # Returns
///
/// Upon successful completion, `AIO_NOTCANCELED` is returned if the worker thread runs one of the
/// requests, `AIO_CANCELED` if they were all canceled, and `AIO_ALLDONE` if none was in progress.
/// Otherwise, `-1` is returned and `errno` is set to indicate the error: `EBADF` if `fildes` is not
/// open, or `EINVAL` if the descriptor of `aiocbp` is not `fildes`.
///
/// # Safety
///
/// This function is unsafe because it dereferences a raw pointer. It is safe to call it if `aiocbp`
/// is null or points to a control block whose `aio_fildes` member is set.
///
/// # References
///
/// - <https://pubs.opengroup.org/onlinepubs/9799919799/functions/aio_cancel.html>
///
#[unsafe(no_mangle)]
#[trace_libcall]
pub unsafe extern "C" fn aio_cancel(fildes: c_int, aiocbp: *mut aiocb) -> c_int {
    // SAFETY: the caller guarantees the requirements of `aio_cancel()`.
    unsafe { crate::aio::aio_cancel(fildes, aiocbp) }.unwrap_or_else(|error| {
        ::syslog::warn!("aio_cancel(): {:?}", error.code);
        // SAFETY: `__errno_location()` returns a valid pointer to the `errno` of the caller.
        unsafe { *__errno_location() = error.code.get() };
        -1
    })
}

///
/// # Description
///
/// Queues an asynchronous synchronization of the file of the descriptor `aio_fildes`, as `fsync()`
/// does, behind the asynchronous I/O requests queued before, which complete first. Until it
/// completes, `aio_error()` returns `EINPROGRESS`, and then `aio_return()` returns `0`, or `-1` if it
/// failed.
///
/// # Parameters
///
/// - `op`: `O_SYNC` or `O_DSYNC`, which are the same flag.
/// - `aiocbp`: Control block of the request. Its notification is as for `aio_read()`. Its other
///   members than `aio_fildes` and `aio_sigevent` are ignored.
///
/// # Returns
///
/// Upon successful completion, `0` is returned once the request is queued. Otherwise, `-1` is
/// returned and `errno` is set to indicate the error: `EINVAL` if `op` is invalid, or if the control
/// block is null or invalid, `EBADF` if `aio_fildes` is not open, or `EAGAIN` if the process has
/// `AIO_MAX` requests in progress already, if no descriptor is free below the soft limit on open
/// files for the duplicate of `aio_fildes`, or if the worker thread, or the helper thread that
/// calls the function of the notification, cannot start.
///
/// # Safety
///
/// This function is unsafe because it dereferences a raw pointer, and because the request accesses
/// the control block once it returns.
///
/// It is safe to call this function if `aiocbp` is null or points to a control block whose
/// `aio_fildes` and `aio_sigevent` members are set as for `aio_read()`, and if the control block
/// stays valid, and unused, until the request completes.
///
/// # References
///
/// - <https://pubs.opengroup.org/onlinepubs/9799919799/functions/aio_fsync.html>
///
#[unsafe(no_mangle)]
#[trace_libcall]
pub unsafe extern "C" fn aio_fsync(op: c_int, aiocbp: *mut aiocb) -> c_int {
    // SAFETY: the caller guarantees the requirements of `aio_fsync()`.
    to_status("aio_fsync", unsafe { crate::aio::aio_fsync(op, aiocbp) }.map_err(|error| error.code))
}

///
/// # Description
///
/// Queues the asynchronous I/O requests of a list: a read (`LIO_READ`) or a write (`LIO_WRITE`), as
/// `aio_read()` and `aio_write()` queue them, as the `aio_lio_opcode` member of each control block
/// selects, but nothing for a null entry or `LIO_NOP`. It checks the whole list first, so that it
/// queues all of its requests, or none. With `LIO_WAIT`, it then waits until they all completed. It
/// is not traced, as a handler that ran on return from the kernel call of the trace, before the wait
/// counts the handlers, would not interrupt the wait.
///
/// # Parameters
///
/// - `mode`: `LIO_WAIT` to wait until the requests completed, or `LIO_NOWAIT` to return once they
///   are queued.
/// - `list`: Control blocks of the requests.
/// - `nent`: Number of entries of `list`, at most `AIO_LISTIO_MAX`.
/// - `sig`: Notification of the completion of the list with `LIO_NOWAIT`: null or `SIGEV_NONE` for
///   none, or `SIGEV_THREAD` with a function, which a helper thread of the C library calls with
///   `sigev_value` once all the requests completed. `LIO_WAIT` ignores it.
///
/// # Returns
///
/// Upon successful completion, `0` is returned. Otherwise, `-1` is returned and `errno` is set to
/// indicate the error: `EINVAL` if an argument or a control block is invalid, in which case no
/// request was queued, `EAGAIN` if the process cannot have all the requests in progress, or if the
/// helper thread that calls the functions of the notifications cannot start, in which case their
/// control blocks report `EAGAIN`, or, with `LIO_WAIT`, `EIO` if one of the requests failed, or
/// `EINTR` if the handler of a caught signal ran, in which case the requests stay in progress.
///
/// # Safety
///
/// This function is unsafe because it dereferences raw pointers, and because the requests access
/// the control blocks and the buffers once it returns.
///
/// It is safe to call this function if `list` is null or points to `nent` entries, each of which is
/// null or points to a control block whose `aio_lio_opcode` member is set, and also the members that
/// `aio_read()` requires, unless it is `LIO_NOP`, if `sig` is null or points to a notification whose
/// members that its method uses are set, and if the control blocks and the buffers stay valid, and
/// unused, until the requests complete.
///
/// # References
///
/// - <https://pubs.opengroup.org/onlinepubs/9799919799/functions/lio_listio.html>
///
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lio_listio(
    mode: c_int,
    list: *const *mut aiocb,
    nent: c_int,
    sig: *mut sigevent,
) -> c_int {
    // SAFETY: the caller guarantees the requirements of `lio_listio()`.
    let result: Result<(), Error> = unsafe { crate::aio::lio_listio(mode, list, nent, sig) };
    to_status("lio_listio", result.map_err(|error| error.code))
}
