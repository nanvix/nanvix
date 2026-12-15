// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    hal::mem::UserAddress,
    kcall::KcallResult,
    pm::{
        self,
        ProcessManager,
    },
};
use ::core::mem::size_of;
use ::sys::{
    error::ErrorCode,
    mm::VirtualAddress,
    pm::{
        ProcessIdentifier,
        SigSet,
        ThreadIdentifier,
        SIG_SETMASK,
    },
};

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Replaces the calling thread's signal mask and snapshots its caught-signal delivery epoch.
/// The epoch advances when a handler is committed, even if no kernel call returns EINTR.
///
/// # Parameters
///
/// - `caller_pid`: Owner of the user-space buffers.
/// - `caller_tid`: Calling thread.
/// - `set`: User-space mask pointer, or null to leave the mask unchanged.
/// - `oldset`: User-space output pointer for the previous mask, or null.
///
/// # Returns
///
/// The epoch before return-to-user signal delivery, modulo 2^32, or a kernel error.
///
pub fn sigcheckpoint(
    caller_pid: ProcessIdentifier,
    caller_tid: ThreadIdentifier,
    set: u32,
    oldset: u32,
) -> KcallResult {
    match sigprocmask(caller_pid, caller_tid, SIG_SETMASK as u32, set, oldset) {
        KcallResult::Success(_) => {
            // SAFETY: the process manager is initialized and kernel access is synchronized.
            let epoch: u32 = unsafe { ProcessManager::get() }.get_signal_epoch();
            KcallResult::Success(epoch.into())
        },
        result => result,
    }
}

///
/// # Description
///
/// Kernel call handler for `sigprocmask()`, which gets and/or modifies the blocked-signal mask of
/// the calling thread.
///
/// # Parameters
///
/// - `caller_pid`: Identifier of the calling process (owner of the `set`/`oldset` buffers).
/// - `caller_tid`: Identifier of the calling thread (owner of the blocked mask).
/// - `arg0`: How to combine `set` with the current mask (`SIG_BLOCK`, `SIG_UNBLOCK`, or
///   `SIG_SETMASK`); consulted only when `set` is non-null.
/// - `arg1`: User-space pointer to the signals to apply, or null to leave the mask unchanged.
/// - `arg2`: User-space pointer that receives the previous mask, or null if not wanted.
///
/// # Returns
///
/// A [`KcallResult`] indicating success or the error code.
///
pub fn sigprocmask(
    caller_pid: ProcessIdentifier,
    caller_tid: ThreadIdentifier,
    arg0: u32,
    arg1: u32,
    arg2: u32,
) -> KcallResult {
    // SAFETY: the process manager is initialized and access is synchronized.
    let pm: &mut ProcessManager = unsafe { ProcessManager::get_mut() };

    // The `how` value is a bit-preserving reinterpretation of the raw argument; it is only
    // consulted when `set` is provided.
    let how: i32 = arg0 as i32;
    let set_ptr: usize = arg1 as usize;
    let oldset_ptr: usize = arg2 as usize;

    // Check if the old signal set buffer lies in user space and can store the old set, if
    // provided. Do this before mutating the mask so an invalid output pointer cannot turn the call
    // into a partial success.
    if oldset_ptr != 0 {
        let oldset_addr: VirtualAddress = VirtualAddress::from_raw_value(oldset_ptr);
        if UserAddress::from_region(oldset_addr, size_of::<SigSet>()).is_err() {
            let reason: &str = "old signal set buffer does not lie in user space";
            error!("{reason} (oldset={oldset_addr:?})");
            return KcallResult::Error(ErrorCode::InvalidArgument.into());
        }
        if !pm.is_user_region_writable(caller_pid, oldset_addr, size_of::<SigSet>()) {
            let reason: &str = "old signal set buffer is not mapped and writable";
            error!("{reason} (oldset={oldset_addr:?})");
            return KcallResult::Error(ErrorCode::BadAddress.into());
        }
    }

    // Read the signals to apply from user space, if provided.
    let set: Option<SigSet> = if set_ptr != 0 {
        let set_addr: VirtualAddress = VirtualAddress::from_raw_value(set_ptr);
        if UserAddress::from_region(set_addr, size_of::<SigSet>()).is_err() {
            let reason: &str = "signal set does not lie in user space";
            error!("{reason} (set={set_addr:?})");
            return KcallResult::Error(ErrorCode::InvalidArgument.into());
        }
        let mut value: SigSet = 0;
        if let Err(error) = pm::copy_from_user(pm, caller_pid, &mut value, set_ptr as *const SigSet)
        {
            error!("failed to copy signal set from user space (error={error:?})");
            return KcallResult::Error(error.code.into());
        }
        Some(value)
    } else {
        None
    };

    // Apply the change to the calling thread's mask, capturing the previous mask.
    let old: SigSet = match pm.sigprocmask(caller_tid, how, set) {
        Ok(old) => old,
        Err(error) => {
            error!("{error:?}");
            return KcallResult::Error(error.code.into());
        },
    };

    // Report the previous mask through `oldset`, if requested.
    if oldset_ptr != 0 {
        if let Err(error) = pm::copy_to_user(pm, caller_pid, oldset_ptr as *mut SigSet, &old) {
            error!("failed to copy old signal set to user space (error={error:?})");
            return KcallResult::Error(error.code.into());
        }
    }

    KcallResult::ok()
}
