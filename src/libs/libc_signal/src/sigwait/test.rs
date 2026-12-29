// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use ::core::ptr;
use ::sysapi::signal::{
    SIGUSR1,
    SIGUSR2,
};

/// Returns a signal set that holds the given signals.
fn set_of(signals: &[c_int]) -> sigset_t {
    signals
        .iter()
        .fold(0, |set, &signum| set | (1 << (signum - 1)))
}

#[test]
fn sigwait_stores_the_signal_taken() {
    let set: sigset_t = set_of(&[SIGUSR2, SIGUSR1]);
    let mut sig: c_int = 0;
    // SAFETY: both pointers are valid for the duration of the call.
    assert_eq!(unsafe { sigwait(&set, &mut sig) }, 0);
    assert_eq!(sig, SIGUSR1);
}

#[test]
fn sigwait_rejects_null_pointers() {
    let set: sigset_t = set_of(&[SIGUSR1]);
    let mut sig: c_int = 0;
    // SAFETY: the function checks the pointers before it dereferences them.
    assert_eq!(unsafe { sigwait(ptr::null(), &mut sig) }, EFAULT);
    // SAFETY: as above.
    assert_eq!(unsafe { sigwait(&set, ptr::null_mut()) }, EFAULT);
}

#[test]
fn sigwait_retries_interrupted_waits() {
    let set: sigset_t = set_of(&[SIGUSR1]);
    let mut sig: c_int = 0;
    let mut results: ::core::array::IntoIter<c_int, 3> = [-EINTR, -EINTR, SIGUSR1].into_iter();
    // SAFETY: both pointers are valid for the duration of the call.
    let status: c_int =
        unsafe { wait_for_signal(&set, &mut sig, |_| results.next().unwrap_or(-EAGAIN)) };
    assert_eq!(status, 0);
    assert_eq!(sig, SIGUSR1);
    assert_eq!(results.next(), None, "the wait was not retried until it took a signal");
}

#[test]
fn sigwait_reports_other_errors() {
    let set: sigset_t = set_of(&[SIGUSR1]);
    let mut sig: c_int = 0;
    let mut calls: usize = 0;
    // SAFETY: both pointers are valid for the duration of the call.
    let status: c_int = unsafe {
        wait_for_signal(&set, &mut sig, |_| {
            calls += 1;
            -EINVAL
        })
    };
    assert_eq!(status, EINVAL);
    assert_eq!(calls, 1, "a failed wait was retried");
    assert_eq!(sig, 0);
}

#[test]
fn sigwaitinfo_reports_the_signal_taken() {
    let set: sigset_t = set_of(&[SIGUSR2]);
    // SAFETY: the information is plain data, for which all zeros is valid.
    let mut info: siginfo_t = unsafe { ::core::mem::zeroed() };
    // SAFETY: both pointers are valid for the duration of the call.
    assert_eq!(unsafe { sigwaitinfo(&set, &mut info) }, SIGUSR2);
    assert_eq!(info.si_signo, SIGUSR2);
    assert_eq!(info.si_code, SI_USER);
}

#[test]
fn sigtimedwait_rejects_invalid_timeouts() {
    let set: sigset_t = set_of(&[SIGUSR1]);
    for (tv_sec, tv_nsec) in [(0, -1), (0, NANOSECONDS_PER_SECOND), (-1, 0)] {
        let timeout: timespec = timespec { tv_sec, tv_nsec };
        // SAFETY: the pointers are valid or null for the duration of the call.
        assert_eq!(unsafe { sigtimedwait(&set, ptr::null_mut(), &timeout) }, -1);
    }
    let timeout: timespec = timespec {
        tv_sec: 0,
        tv_nsec: NANOSECONDS_PER_SECOND - 1,
    };
    // SAFETY: as above.
    assert_eq!(unsafe { sigtimedwait(&set, ptr::null_mut(), &timeout) }, SIGUSR1);
    // SAFETY: the function checks the set before it dereferences it.
    assert_eq!(unsafe { sigtimedwait(ptr::null(), ptr::null_mut(), &timeout) }, -1);
}
