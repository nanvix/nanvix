// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::{
    super::test::new_user_process_manager,
    InterruptedContext,
    SignalDeliveryOutcome,
};
use crate::{
    hal::arch::ContextInformation,
    pm::process::state::signal::{
        SignalDisposition,
        SignalHandler,
    },
};
use ::alloc::boxed::Box;
use ::config::memory_layout::USER_BASE_RAW;
use ::sys::{
    mm::VirtualAddress,
    pm::{
        ProcessIdentifier,
        SigSet,
        ThreadIdentifier,
        SIGUSR1,
    },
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

/// Runs asynchronous signal-delivery regressions.
pub(in crate::pm::process::manager) fn test() -> bool {
    run_test!(test_missing_restorer_preserves_signal_and_mask)
}
