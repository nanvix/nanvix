// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use ::sysapi::{
    ffi::c_int,
    signal::sigval,
    sys_types::pid_t,
};

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Posts a signal with a value to a process (`sigqueue()`). The receiver reports `SI_QUEUE`, the
/// value, and the calling process as the sender of the signal.
///
/// An instance of a realtime signal (`SIGRTMIN` to `SIGRTMAX`) is queued, at most `SIGQUEUE_MAX` of
/// them per receiving process; an instance of a standard signal that is already pending coalesces
/// with it.
///
/// # Parameters
///
/// - `pid`: Process identifier of the target process, which must name a single process.
/// - `signo`: Signal number to post, or zero to check only that the signal may be sent.
/// - `value`: Value that accompanies the signal. The caller may have set only one member of the
///   union, which leaves its other bytes uninitialized, so it is copied whole, without being read.
///
/// # Returns
///
/// Upon successful completion, `0` is returned. Upon failure, `-1` is returned and `errno` is set
/// to indicate the error: `EAGAIN` if the queue of the target is full, `EINVAL` for an invalid
/// signal number or the signal that the library reserves for cancellation requests, `ESRCH` if no
/// such process exists, or the error of `kill()` if the caller may not signal the target.
///
// The value is a union, which has no `Debug` representation for `#[trace_syscall]`.
#[unsafe(no_mangle)]
pub extern "C" fn sigqueue(pid: pid_t, signo: c_int, value: sigval) -> c_int {
    use crate::errno::__errno_location;
    use ::sys::{
        error::{
            Error,
            ErrorCode,
        },
        pm::{
            ProcessIdentifier,
            SigQueueRequest,
            SI_QUEUE,
        },
    };

    ::syslog::trace!("sigqueue(): pid={pid}, signo={signo}");
    if signo == ::sysapi::signal::SIGCANCEL {
        ::syslog::warn!("sigqueue(): reserved signal (pid={pid}, signo={signo})");
        // SAFETY: `__errno_location()` returns a valid pointer to the thread-local `errno`.
        unsafe {
            *__errno_location() = ErrorCode::InvalidArgument.get();
        }
        return -1;
    }
    let target: ProcessIdentifier = ProcessIdentifier::from(pid);

    // A process signals itself directly in-kernel; the process manager daemon relays the signals of
    // other processes, which it may signal on behalf of the caller. Unlike `kill()`, `sigqueue()`
    // does not signal process groups.
    let result: Result<(), Error> = if pid <= 0 {
        Err(Error::new(ErrorCode::NoSuchProcess, "sigqueue() signals a single process"))
    } else {
        match ::sys::kcall::pm::getpid() {
            Ok(caller) if caller == target => match u32::try_from(signo) {
                Ok(signo) => ::sys::kcall::pm::__kcall_sigqueue(&SigQueueRequest {
                    target,
                    sender: caller,
                    signo,
                    code: SI_QUEUE,
                    value,
                }),
                Err(_) => Err(Error::new(ErrorCode::InvalidArgument, "invalid signal number")),
            },
            Ok(_) => ::proc::sigqueue(target, signo, value),
            Err(e) => Err(e),
        }
    };

    match result {
        Ok(()) => 0,
        Err(e) => {
            // SAFETY: `__errno_location()` returns a valid pointer to the thread-local `errno`.
            unsafe {
                *__errno_location() = e.code.get();
            }
            -1
        },
    }
}
