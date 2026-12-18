// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::{
    super::test::new_user_process_manager,
    InterruptedContext,
    SignalDeliveryOutcome,
};
use crate::{
    hal::arch::ContextInformation,
    pm::{
        process::state::signal::{
            SignalDisposition,
            SignalHandler,
        },
        KcallRestart,
        ProcessManager,
    },
};
use ::alloc::boxed::Box;
use ::config::memory_layout::USER_BASE_RAW;
use ::sys::{
    mm::VirtualAddress,
    number::KcallNumber,
    pm::{
        ProcessIdentifier,
        SigSet,
        ThreadIdentifier,
        SIGUSR1,
    },
    time::SystemTime,
};

/// Undeliverable caught signals must retain both pending sources and undo a suspension's mask.
fn test_missing_restorer_preserves_signal_and_mask() -> bool {
    for suspended in [false, true] {
        let Some(mut manager) = new_user_process_manager() else {
            return false;
        };
        let pid: ProcessIdentifier = manager.get_pid();
        let tid: ThreadIdentifier = manager.get_tid();
        let bit: SigSet = 1u64 << (SIGUSR1 - 1);
        let original: SigSet = if suspended { bit } else { 0 };
        {
            let state = manager.get_running_mut().running_mut().thread_state_mut();
            state.set_blocked(original);
            state.post_pending(SIGUSR1);
        }
        {
            let signals = manager.get_running_mut().state_mut().signals_mut();
            signals.set_disposition(
                SIGUSR1,
                SignalDisposition::Handler(Box::new(SignalHandler {
                    entry: VirtualAddress::new(USER_BASE_RAW),
                    mask: 0,
                    flags: 0,
                    sigaction: 0,
                })),
            );
            signals.post(SIGUSR1);
        }
        if suspended {
            if let Err(error) = manager.install_sigsuspend_mask(pid, tid, 0) {
                error!("failed to install temporary mask (error={error:?})");
                return false;
            }
        }
        let mut ctx: ContextInformation = ContextInformation::default();
        let outcome: SignalDeliveryOutcome =
            manager.deliver_async_signal(InterruptedContext::Trap(&mut ctx), 0, bit, None);
        let process_pending: SigSet = manager.get_running().state().signals().pending();
        let state = manager.get_running_mut().running_mut().thread_state_mut();
        let saved: Option<u64> = state.take_saved_blocked();
        if outcome != SignalDeliveryOutcome::None
            || process_pending != bit
            || state.pending() != bit
            || state.blocked() != original
            || saved.is_some()
        {
            error!(
                "missing restorer lost signal or mask (suspended={suspended}, \
                 outcome={outcome:?}, process_pending={process_pending:#x}, thread_pending={:#x}, \
                 blocked={:#x}, saved={saved:?})",
                state.pending(),
                state.blocked()
            );
            return false;
        }
    }
    true
}

/// Arms `restart` on the running thread of `manager`, as `sigreturn()` does.
fn arm_restart(manager: &mut ProcessManager, restart: KcallRestart) {
    manager
        .get_running_mut()
        .running_mut()
        .thread_state_mut()
        .set_resumed_restart(Some(restart));
}

/// The restart that `sigreturn()` arms keeps its deadline for the call that performs it, once. Any
/// other call discards it, so that a later call identical to the restarted one does not keep it.
fn test_restart_deadline_bounds_only_its_restart() -> bool {
    let Some(mut manager) = new_user_process_manager() else {
        return false;
    };
    let Some(deadline) = SystemTime::new(1_234, 567_890) else {
        error!("failed to create the deadline of the restart");
        return false;
    };
    let pull: u32 = KcallNumber::Pull.into();
    let args: [u32; 4] = [0x0040_2000, 1, 2, 3];
    let restart: KcallRestart = KcallRestart::new(pull, args, Some(deadline));

    arm_restart(&mut manager, restart);
    let restarted: Option<SystemTime> = manager.take_running_thread_restart_deadline(pull, args);
    let again: Option<SystemTime> = manager.take_running_thread_restart_deadline(pull, args);
    if restarted != Some(deadline) || again.is_some() {
        error!(
            "the restart must keep its deadline once (restarted={restarted:?}, again={again:?})"
        );
        return false;
    }

    arm_restart(&mut manager, restart);
    let other: Option<SystemTime> =
        manager.take_running_thread_restart_deadline(pull, [0x0040_3000, 1, 2, 3]);
    let later: Option<SystemTime> = manager.take_running_thread_restart_deadline(pull, args);
    if other.is_some() || later.is_some() {
        error!("only the restarted call may keep the deadline (other={other:?}, later={later:?})");
        return false;
    }
    true
}

/// Runs asynchronous signal-delivery regressions.
pub(in crate::pm::process::manager) fn test() -> bool {
    let mut passed: bool = true;
    passed &= run_test!(test_missing_restorer_preserves_signal_and_mask);
    passed &= run_test!(test_restart_deadline_bounds_only_its_restart);
    passed
}
