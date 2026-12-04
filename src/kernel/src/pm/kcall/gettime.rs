// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    kcall::KcallResult,
    pm::{
        clock,
        ProcessManager,
    },
};
use ::sys::{
    error::Error,
    mm::VirtualAddress,
    pm::ProcessIdentifier,
    time::SystemTime,
};

//==================================================================================================
// Enumerations
//==================================================================================================

///
/// # Description
///
/// Clocks that can be read with [`gettime`].
///
#[derive(Clone, Copy, Debug)]
pub enum ClockSource {
    /// Wall-clock time.
    Realtime,
    /// Monotonic time since VM boot.
    Monotonic,
    /// CPU time consumed by the calling process.
    ProcessCpuTime,
    /// CPU time consumed by the calling thread.
    ThreadCpuTime,
    /// CPU time consumed by the terminated children that the calling process waited for.
    ChildrenCpuTime,
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

// Gets the current time of a clock.
fn do_gettime(
    pm: &mut ProcessManager,
    pid: ProcessIdentifier,
    buffer_addr: VirtualAddress,
    source: ClockSource,
) -> Result<(), Error> {
    trace!("pid={pid:?}, buffer_addr={buffer_addr:?}, source={source:?}");

    // Read the clock.
    let now: SystemTime = match source {
        ClockSource::Realtime => clock::now(),
        ClockSource::Monotonic => clock::monotonic(),
        ClockSource::ProcessCpuTime => clock::from_nanoseconds(pm.get_cpu_times_ns().0),
        ClockSource::ThreadCpuTime => clock::from_nanoseconds(pm.get_cpu_times_ns().1),
        ClockSource::ChildrenCpuTime => clock::from_nanoseconds(pm.get_children_cpu_time_ns()),
    };

    // Copy time to user space.
    pm.vmcopy_to_user(
        pid,
        buffer_addr,
        VirtualAddress::new(&now as *const SystemTime as usize),
        ::core::mem::size_of::<SystemTime>(),
    )
}

///
/// # Description
///
/// Gets the current time of a clock.
///
/// # Parameters
///
/// - `pid`: Identifier of the calling process.
/// - `arg0`: The address of the buffer where the time should be stored.
/// - `source`: Clock to read.
///
/// # Returns
///
/// If successful, `gettime` returns `KcallResult::Success`. Otherwise it returns a
/// `KcallResult::Error` to indicate the error.
///
pub fn gettime(pid: ProcessIdentifier, arg0: u32, source: ClockSource) -> KcallResult {
    // SAFETY: the process manager is initialized and access is synchronized.
    let pm: &mut ProcessManager = unsafe { ProcessManager::get_mut() };

    // Unpack kernel call arguments.
    let buffer_addr: VirtualAddress = VirtualAddress::new(arg0 as usize);

    // Get time and parse result.
    match do_gettime(pm, pid, buffer_addr, source) {
        Ok(()) => KcallResult::ok(),
        Err(error) => KcallResult::Error(error.code.into()),
    }
}
