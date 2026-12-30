// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

#[cfg(any(feature = "std", test))]
use crate::signal::sigval;
use crate::{
    set_errno,
    signal::{
        siginfo_t,
        sigset_t,
    },
};
use ::core::ptr;
#[cfg(any(feature = "std", test))]
use ::sysapi::{
    errno::EAGAIN,
    signal::SI_USER,
};
use ::sysapi::{
    errno::{
        EFAULT,
        EINTR,
        EINVAL,
    },
    ffi::{
        c_int,
        c_long,
    },
    time::timespec,
};

//==================================================================================================
// Constants
//==================================================================================================

/// Number of nanoseconds in a second, which the nanoseconds of a timeout must stay below.
const NANOSECONDS_PER_SECOND: c_long = 1_000_000_000;

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Takes a pending signal of `set` for the calling thread, or waits until one is generated, and
/// stores its number in `sig`.
///
/// The signals of `set` should be blocked, so that they are taken rather than delivered. A caught
/// signal that the thread does not block runs its handler, and the wait goes on, as POSIX does not
/// let `sigwait()` fail with `EINTR`. It is a cancellation point.
///
/// # Parameters
///
/// - `set`: Signals to wait for.
/// - `sig`: Storage for the number of the signal taken.
///
/// # Returns
///
/// Zero on success, or an error number on failure, without changing `errno`.
///
/// # Safety
///
/// This function is unsafe because it dereferences `set` and `sig`, which must be valid pointers to
/// a `sigset_t` and an `int`.
///
/// # References
///
/// - <https://pubs.opengroup.org/onlinepubs/9799919799/functions/sigwait.html>
///
#[cfg_attr(not(feature = "std"), unsafe(no_mangle))]
pub unsafe extern "C" fn sigwait(set: *const sigset_t, sig: *mut c_int) -> c_int {
    let wait = |set: *const sigset_t| {
        // SAFETY: `set` is a valid pointer, as the caller guarantees, and the wait requests no
        // information.
        unsafe { sigtimedwait_impl(set, ptr::null_mut(), ptr::null()) }
    };
    // SAFETY: `set` and `sig` are valid pointers, as the caller guarantees.
    unsafe { wait_for_signal(set, sig, wait) }
}

/// Implements [`sigwait`] with `wait`, which takes a signal of a set, or waits for one, and returns
/// its number or the negated error number: an interrupted wait is retried.
///
/// # Safety
///
/// The caller must ensure that `set` and `sig` are valid pointers to a `sigset_t` and an `int`, or
/// null, and that `wait` may be called with `set`.
unsafe fn wait_for_signal(
    set: *const sigset_t,
    sig: *mut c_int,
    mut wait: impl FnMut(*const sigset_t) -> c_int,
) -> c_int {
    if set.is_null() || sig.is_null() {
        return EFAULT;
    }
    loop {
        match wait(set) {
            result if result == -EINTR => continue,
            result if result < 0 => return -result,
            signum => {
                // SAFETY: `sig` is a valid pointer, as the caller guarantees.
                unsafe { sig.write(signum) };
                return 0;
            },
        }
    }
}

///
/// # Description
///
/// Takes a pending signal of `set` for the calling thread, or waits until one is generated, and
/// reports the information about it in `info`. It is a cancellation point.
///
/// # Parameters
///
/// - `set`: Signals to wait for.
/// - `info`: Storage for the information about the signal taken, or null.
///
/// # Returns
///
/// The number of the signal taken on success, or `-1` on failure, with `errno` set to `EINTR` if a
/// caught signal that the thread does not block interrupted the wait.
///
/// # Safety
///
/// This function is unsafe because it dereferences `set` and `info`, which must be a valid pointer
/// to a `sigset_t` and a valid pointer to a `siginfo_t` or null.
///
/// # References
///
/// - <https://pubs.opengroup.org/onlinepubs/9799919799/functions/sigwaitinfo.html>
///
#[cfg_attr(not(feature = "std"), unsafe(no_mangle))]
pub unsafe extern "C" fn sigwaitinfo(set: *const sigset_t, info: *mut siginfo_t) -> c_int {
    // SAFETY: the caller upholds the contract of `sigtimedwait()`, without a timeout.
    unsafe { sigtimedwait(set, info, ptr::null()) }
}

///
/// # Description
///
/// Takes a pending signal of `set` for the calling thread, or waits until one is generated or
/// `timeout` elapses, and reports the information about it in `info`. It is a cancellation point.
///
/// # Parameters
///
/// - `set`: Signals to wait for.
/// - `info`: Storage for the information about the signal taken, or null.
/// - `timeout`: Longest time to wait, or null to wait without bound. A zero timeout takes a pending
///   signal without waiting.
///
/// # Returns
///
/// The number of the signal taken on success, or `-1` on failure, with `errno` set to `EAGAIN` if
/// no signal of `set` was generated before `timeout` elapsed, to `EINTR` if a caught signal that
/// the thread does not block interrupted the wait, or to `EINVAL` if `timeout` holds a negative
/// time or a number of nanoseconds outside `[0, 1_000_000_000)`.
///
/// # Safety
///
/// This function is unsafe because it dereferences `set`, `info` and `timeout`, which must be a
/// valid pointer to a `sigset_t`, and valid pointers to a `siginfo_t` and to a `timespec` or null.
///
/// # References
///
/// - <https://pubs.opengroup.org/onlinepubs/9799919799/functions/sigtimedwait.html>
///
#[cfg_attr(not(feature = "std"), unsafe(no_mangle))]
pub unsafe extern "C" fn sigtimedwait(
    set: *const sigset_t,
    info: *mut siginfo_t,
    timeout: *const timespec,
) -> c_int {
    if set.is_null() {
        set_errno(EFAULT);
        return -1;
    }
    // SAFETY: `timeout` is a valid pointer or null, as the caller guarantees.
    if let Some(timeout) = unsafe { timeout.as_ref() } {
        if timeout.tv_sec < 0 || timeout.tv_nsec < 0 || timeout.tv_nsec >= NANOSECONDS_PER_SECOND {
            set_errno(EINVAL);
            return -1;
        }
    }
    // SAFETY: the caller guarantees the validity of the pointers.
    match unsafe { sigtimedwait_impl(set, info, timeout) } {
        result if result < 0 => {
            set_errno(-result);
            -1
        },
        signum => signum,
    }
}

/// Guest implementation of the wait: delegates it to the Nanvix kernel.
///
/// # Returns
///
/// The number of the signal taken, or the negated error number on failure.
///
/// # Safety
///
/// The caller must ensure that `set` is a valid pointer to a `sigset_t`, and that `info` and
/// `timeout` are valid pointers to a `siginfo_t` and to a valid `timespec`, or null.
#[cfg(not(any(feature = "std", test)))]
unsafe fn sigtimedwait_impl(
    set: *const sigset_t,
    info: *mut siginfo_t,
    timeout: *const timespec,
) -> c_int {
    extern "C" {
        fn __nanvix_sigtimedwait(
            set: *const sigset_t,
            info: *mut siginfo_t,
            timeout: *const timespec,
        ) -> c_int;
    }

    // SAFETY: the caller guarantees the validity of the pointers.
    unsafe { __nanvix_sigtimedwait(set, info, timeout) }
}

/// Host-only implementation of the wait used by unit tests: takes the lowest-numbered signal of
/// `set` at once, as if it were pending, or fails with `EAGAIN` for an empty set.
///
/// # Safety
///
/// The caller must ensure that `set` is a valid pointer to a `sigset_t`, and that `info` is a valid
/// pointer to a `siginfo_t` or null.
#[cfg(any(feature = "std", test))]
unsafe fn sigtimedwait_impl(
    set: *const sigset_t,
    info: *mut siginfo_t,
    _timeout: *const timespec,
) -> c_int {
    // SAFETY: `set` is a valid pointer, as the caller guarantees.
    let set: sigset_t = unsafe { set.read() };
    if set == 0 {
        return -EAGAIN;
    }
    let Ok(signum) = c_int::try_from(set.trailing_zeros() + 1) else {
        return -EAGAIN;
    };
    // `info` is output storage, which may be uninitialized, so it is written whole rather than
    // borrowed.
    if !info.is_null() {
        // SAFETY: `info` is a valid pointer, as the caller guarantees.
        unsafe {
            info.write(siginfo_t {
                si_signo: signum,
                si_code: SI_USER,
                si_errno: 0,
                si_value: sigval { sival_int: 0 },
                si_pid: 0,
                si_uid: 0,
            })
        };
    }
    signum
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(all(test, feature = "std"))]
mod test;
