// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use ::core::{
    ptr,
    sync::atomic::{
        AtomicBool,
        AtomicUsize,
        Ordering,
    },
};
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    kcall::pm,
    pm::{
        SIG_BLOCK,
        SIG_SETMASK,
        SIGCHLD,
        SIGQUIT,
        SIGTERM,
        SIGUSR1,
        SIGUSR2,
        SIGWINCH,
        SigAction,
        SigSet,
    },
};

static NESTED_SUSPEND: AtomicBool = AtomicBool::new(false);
static HANDLERS: AtomicUsize = AtomicUsize::new(0);
static HANDLER_FAILED: AtomicBool = AtomicBool::new(false);

const fn bit(signum: usize) -> SigSet {
    1u64 << (signum - 1)
}

fn current_mask() -> Result<SigSet, Error> {
    let mut mask: SigSet = 0;
    // SAFETY: the output is a valid SigSet and the null input requests only the current mask.
    unsafe { pm::__kcall_sigprocmask(SIG_SETMASK, ptr::null(), &raw mut mask)? };
    Ok(mask)
}

fn suspend(mask: SigSet) {
    // SAFETY: the mask remains valid throughout the call.
    let result: Result<(), Error> = unsafe { pm::__kcall_sigsuspend(&raw const mask) };
    assert!(
        matches!(result, Err(error) if error.code == ErrorCode::Interrupted),
        "sigsuspend must return EINTR after a handler"
    );
}

#[allow(clippy::expect_used)]
fn handle_signal(signum: i32) -> Result<(), Error> {
    let outer: SigSet = bit(SIGQUIT) | bit(SIGUSR1) | bit(SIGCHLD);
    let nested_suspend: bool = NESTED_SUSPEND.load(Ordering::SeqCst);
    if signum == i32::try_from(SIGUSR1).expect("SIGUSR1 fits i32") {
        assert_eq!(current_mask()?, outer, "outer handler must use the temporary mask");
        let nested: SigSet = bit(SIGUSR2);
        if nested_suspend {
            // SAFETY: the input is a valid SigSet and no old mask is requested.
            unsafe { pm::__kcall_sigprocmask(SIG_BLOCK, &raw const nested, ptr::null_mut())? };
        }
        pm::__kcall_kill(
            pm::getpid_uncached()?,
            i32::try_from(SIGUSR2).expect("SIGUSR2 fits i32"),
        )?;
        if nested_suspend {
            suspend(bit(SIGWINCH));
        }
        let expected: SigSet = if nested_suspend {
            outer | nested
        } else {
            outer
        };
        assert_eq!(current_mask()?, expected, "nested return must restore the outer handler mask");
    } else {
        assert_eq!(signum, i32::try_from(SIGUSR2).expect("SIGUSR2 fits i32"));
        let expected: SigSet = if nested_suspend { bit(SIGWINCH) } else { outer } | bit(SIGUSR2);
        assert_eq!(current_mask()?, expected, "nested handler must use its own entry mask");
    }
    HANDLERS.fetch_add(1, Ordering::SeqCst);
    Ok(())
}

extern "C" fn handler(signum: i32) {
    if let Err(error) = handle_signal(signum) {
        ::syslog::error!("nested signal handler failed (error={error:?})");
        HANDLER_FAILED.store(true, Ordering::SeqCst);
    }
}

/// Exercises real nested signal frames, including a handler that calls sigsuspend itself.
#[allow(clippy::as_conversions, clippy::expect_used)]
pub fn run() -> Result<(), Error> {
    let original: SigSet = bit(SIGUSR1) | bit(SIGUSR2) | bit(SIGTERM);
    let mut old_mask: SigSet = 0;
    // SAFETY: both mask buffers are valid for the duration of the call.
    unsafe { pm::__kcall_sigprocmask(SIG_SETMASK, &raw const original, &raw mut old_mask)? };
    let mut previous: [SigAction; 2] = [SigAction::default(); 2];
    for (signum, old) in [SIGUSR1, SIGUSR2].into_iter().zip(previous.iter_mut()) {
        let action: SigAction = SigAction {
            sa_handler: handler as *const () as usize,
            sa_mask: if signum == SIGUSR1 { bit(SIGCHLD) } else { 0 },
            ..SigAction::default()
        };
        // SAFETY: both action buffers remain valid throughout the call.
        unsafe {
            pm::__kcall_sigaction(i32::try_from(signum).expect("signal fits i32"), &action, old)?
        };
    }
    for nested_suspend in [false, true] {
        NESTED_SUSPEND.store(nested_suspend, Ordering::SeqCst);
        HANDLERS.store(0, Ordering::SeqCst);
        HANDLER_FAILED.store(false, Ordering::SeqCst);
        pm::__kcall_kill(
            pm::getpid_uncached()?,
            i32::try_from(SIGUSR1).expect("SIGUSR1 fits i32"),
        )?;
        assert_eq!(HANDLERS.load(Ordering::SeqCst), 0, "blocked signal must stay pending");
        suspend(bit(SIGQUIT));
        assert!(!HANDLER_FAILED.load(Ordering::SeqCst), "handler kernel call failed");
        assert_eq!(HANDLERS.load(Ordering::SeqCst), 2, "both handlers must finish");
        assert_eq!(current_mask()?, original, "outer return must restore the original mask");
    }
    for (signum, old) in [SIGUSR1, SIGUSR2].into_iter().zip(previous.iter()) {
        // SAFETY: the saved action is valid and no old action is requested.
        unsafe {
            pm::__kcall_sigaction(
                i32::try_from(signum).expect("signal fits i32"),
                old,
                ptr::null_mut(),
            )?
        };
    }
    // SAFETY: the saved mask is valid and no old mask is requested.
    unsafe { pm::__kcall_sigprocmask(SIG_SETMASK, &raw const old_mask, ptr::null_mut())? };
    Ok(())
}
