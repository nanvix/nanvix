// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use ::core::ptr;
use ::sys::error::ErrorCode;
use ::sysapi::{
    errno::__errno_location,
    ffi::c_int,
    signal::{
        sigevent,
        sigval,
        SIGEV_SIGNAL,
        SIGEV_THREAD,
    },
    sys_types::{
        clockid_t,
        timer_t,
    },
};
use ::syslog::trace_syscall;

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Creates a per-process timer that measures the clock `clock_id`. The timer starts disarmed.
///
/// # Parameters
///
/// - `clock_id`: Clock that the timer measures: `CLOCK_REALTIME`, `CLOCK_MONOTONIC`, or the
///   CPU-time clock of the calling process, which `CLOCK_PROCESS_CPUTIME_ID` names, and so does
///   the identifier that `clock_getcpuclockid()` returns for the calling process. A timer of the
///   CPU-time clock expires up to one scheduling quantum late, and that clock counts the time
///   during which the host deschedules the virtual processor as CPU time.
/// - `sevp`: Notification of the expirations of the timer, or null to post `SIGALRM` with the
///   timer ID as its value. A `SIGEV_THREAD` notification calls its function on a helper thread
///   that runs the functions of all these timers one at a time, with every signal blocked: the
///   expirations meanwhile count as overruns, and `sigev_notify_attributes` is not applied.
/// - `timerid`: Storage for the ID of the timer.
///
/// # Return Value
///
/// On success, this function returns zero. Otherwise, it returns `-1` and sets `errno` to indicate
/// the error.
///
/// # Errors
///
/// - [`ErrorCode::TryAgain`] if the calling process already has `TIMER_MAX` timers, or if `sevp`
///   requests `SIGEV_THREAD` and the helper thread cannot be created.
/// - [`ErrorCode::BadAddress`] if `timerid` is null.
/// - [`ErrorCode::InvalidArgument`] if `clock_id` names an unknown clock, or if `sevp` requests
///   another notification method than `SIGEV_NONE`, `SIGEV_SIGNAL` and `SIGEV_THREAD`, an invalid
///   signal, such as the one that the library reserves for cancellation requests, or
///   `SIGEV_THREAD` without a function.
/// - [`ErrorCode::OperationNotSupported`] if `clock_id` names the CPU-time clock of a thread
///   (`CLOCK_THREAD_CPUTIME_ID`, or an identifier that `pthread_getcpuclockid()` returns), or of
///   another process.
///
/// # Safety
///
/// This function is unsafe because it dereferences raw pointers. It is safe to call it if `sevp` is
/// null or points to a `sigevent` whose members that its notification method uses are set:
/// `sigev_notify`, and also `sigev_signo` and `sigev_value` for `SIGEV_SIGNAL`, or
/// `sigev_notify_function` and `sigev_value` for `SIGEV_THREAD`. The other members are not read,
/// so they may be left unset. `timerid` must be null or point to writable storage for a `timer_t`.
///
/// # References
///
/// - <https://pubs.opengroup.org/onlinepubs/9799919799/functions/timer_create.html>
///
#[trace_syscall]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn timer_create(
    clock_id: clockid_t,
    sevp: *mut sigevent,
    timerid: *mut timer_t,
) -> c_int {
    // Check `timerid` first, so that no timer is created that the caller cannot learn about.
    if timerid.is_null() {
        ::syslog::warn!("timer_create(): invalid timerid pointer");
        *__errno_location() = ErrorCode::BadAddress.get();
        return -1;
    }

    let event: Option<sigevent> = if sevp.is_null() {
        None
    } else {
        // SAFETY: `sevp` is not null, and the caller guarantees that it points to a `sigevent`
        // whose members that its notification method uses are set.
        Some(unsafe { read_event(sevp) })
    };
    match crate::time::timer_create(clock_id, event.as_ref()) {
        Ok(timer) => {
            // SAFETY: `timerid` is not null, and the caller guarantees that it points to writable
            // storage for a `timer_t`.
            unsafe { timerid.write(timer) };
            0
        },
        Err(error) => {
            ::syslog::warn!("timer_create(): failed (clock_id={clock_id:?}, error={error:?})");
            *__errno_location() = error.code.get();
            -1
        },
    }
}

///
/// # Description
///
/// Copies the members of a notification that its method uses into an initialized `sigevent`,
/// without reading the other members, which a caller may leave unset: a reference to the whole
/// `sigevent`, or a copy of it, would require every member to be initialized.
///
/// # Parameters
///
/// - `sevp`: Notification to copy.
///
/// # Returns
///
/// The copy of the notification, whose other members are zero or null.
///
/// # Safety
///
/// `sevp` must point to a `sigevent` whose `sigev_notify` member is set, and also its `sigev_signo`
/// and `sigev_value` members if `sigev_notify` is `SIGEV_SIGNAL`, or its `sigev_notify_function`
/// and `sigev_value` members if `sigev_notify` is `SIGEV_THREAD`.
///
unsafe fn read_event(sevp: *const sigevent) -> sigevent {
    // SAFETY: the caller guarantees that `sevp` points to a `sigevent` whose `sigev_notify` member
    // is set. The projection reads that member alone.
    let sigev_notify: c_int = unsafe { ptr::addr_of!((*sevp).sigev_notify).read() };
    let mut event: sigevent = sigevent {
        sigev_value: sigval {
            sival_ptr: ptr::null_mut(),
        },
        sigev_signo: 0,
        sigev_notify,
        sigev_notify_function: None,
        sigev_notify_attributes: ptr::null_mut(),
    };
    if sigev_notify == SIGEV_SIGNAL {
        // SAFETY: the caller guarantees that a `SIGEV_SIGNAL` notification sets these members. The
        // value is copied as a whole union, because the caller may have set any of its members.
        unsafe {
            event.sigev_signo = ptr::addr_of!((*sevp).sigev_signo).read();
            event.sigev_value = ptr::addr_of!((*sevp).sigev_value).read();
        }
    } else if sigev_notify == SIGEV_THREAD {
        // SAFETY: the caller guarantees that a `SIGEV_THREAD` notification sets these members. The
        // value is copied as a whole union, as above.
        unsafe {
            event.sigev_notify_function = ptr::addr_of!((*sevp).sigev_notify_function).read();
            event.sigev_value = ptr::addr_of!((*sevp).sigev_value).read();
        }
    }
    event
}
