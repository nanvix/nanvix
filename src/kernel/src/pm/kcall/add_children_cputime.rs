// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    kcall::KcallResult,
    pm::ProcessManager,
};
use ::sys::pm::ProcessIdentifier;

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Kernel call handler for adding the CPU time of a terminated child to the CPU time of the
/// terminated children of the process that waited for it.
///
/// # Parameters
///
/// - `caller_pid`: Identifier of the calling process.
/// - `arg0`: Encoded identifier of the process that waited for the child.
/// - `arg1`: Low 32 bits of the CPU time of the child, in nanoseconds.
/// - `arg2`: High 32 bits of the CPU time of the child, in nanoseconds.
///
/// # Returns
///
/// A [`KcallResult`] indicating success or the error code.
///
pub fn add_children_cputime(
    caller_pid: ProcessIdentifier,
    arg0: u32,
    arg1: u32,
    arg2: u32,
) -> KcallResult {
    // SAFETY: the process manager is initialized and access is synchronized.
    let pm: &mut ProcessManager = unsafe { ProcessManager::get_mut() };

    // Unpack kernel call arguments.
    let pid: ProcessIdentifier = match ProcessIdentifier::try_from(arg0) {
        Ok(pid) => pid,
        Err(error) => {
            error!("{error:?}");
            return KcallResult::Error(error.code.into());
        },
    };
    let cpu_time_ns: u64 = u64::from(arg1) | (u64::from(arg2) << 32);
    trace!("caller_pid={caller_pid:?}, pid={pid:?}, cpu_time_ns={cpu_time_ns:?}");

    match pm.add_children_cpu_time(caller_pid, pid, cpu_time_ns) {
        Ok(()) => KcallResult::ok(),
        Err(error) => KcallResult::Error(error.code.into()),
    }
}
