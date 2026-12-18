// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use super::RendezvousTimeout;
use ::sys::{
    error::Error,
    ipc::Timeout,
    time::SystemTime,
};

//==================================================================================================
// Tests
//==================================================================================================

///
/// # Description
///
/// A restart keeps the deadline of the call that it restarts, for a finite timeout, and only probes
/// for its counterpart once that deadline passed. An infinite wait and a non-blocking probe have no
/// deadline to keep.
///
fn test_restart_keeps_deadline() -> bool {
    let Some(future) = SystemTime::new(u64::MAX / 2, 0) else {
        error!("failed to create a deadline that never passes");
        return false;
    };
    let finite: Timeout = Timeout::finite(1, 0);
    let kept: Result<RendezvousTimeout, Error> = RendezvousTimeout::resolve(finite, Some(future));
    let passed: Result<RendezvousTimeout, Error> =
        RendezvousTimeout::resolve(finite, Some(SystemTime::EPOCH));
    let infinite: Result<RendezvousTimeout, Error> =
        RendezvousTimeout::resolve(Timeout::infinite(), Some(future));
    let probe: Result<RendezvousTimeout, Error> =
        RendezvousTimeout::resolve(Timeout::finite(0, 0), Some(future));
    if !matches!(kept, Ok(RendezvousTimeout::Deadline(deadline)) if deadline == future)
        || !matches!(passed, Ok(RendezvousTimeout::NonBlocking))
        || !matches!(infinite, Ok(RendezvousTimeout::Infinite))
        || !matches!(probe, Ok(RendezvousTimeout::NonBlocking))
    {
        error!(
            "a restart must keep its deadline (kept={kept:?}, passed={passed:?}, \
             infinite={infinite:?}, probe={probe:?})"
        );
        return false;
    }
    true
}

///
/// # Description
///
/// Runs the in-kernel tests of rendezvous timeouts.
///
/// # Returns
///
/// `true` if every test passed, `false` otherwise.
///
pub(crate) fn test() -> bool {
    run_test!(test_restart_keeps_deadline)
}
