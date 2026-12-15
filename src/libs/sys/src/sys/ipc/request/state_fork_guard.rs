// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use super::state::REQUEST_STATES;
use crate::sync::stack_token;

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Locks request state before the calling process is duplicated. This is the `prepare` fork
/// handler of request state.
///
/// # Safety
///
/// Signal delivery must be blocked, and the caller must not access request state until
/// [`unlock_request_states_after_fork()`] runs in both the parent and child.
pub unsafe fn lock_request_states_for_fork() {
    ::core::mem::forget(REQUEST_STATES.lock(stack_token()));
}

/// Unlocks request state that [`lock_request_states_for_fork()`] locked. This is the `parent` and
/// `child` fork handler of request state.
///
/// # Safety
///
/// [`lock_request_states_for_fork()`] must have locked request state of the calling process.
pub unsafe fn unlock_request_states_after_fork() {
    // SAFETY: `lock_request_states_for_fork()` forgot the unique guard that locked this process's
    // copy. After fork, the parent and child each unlock their own private copy exactly once.
    unsafe {
        REQUEST_STATES.force_unlock();
    }
}
