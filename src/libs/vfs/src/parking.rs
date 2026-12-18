// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Bound on the requests that the VFS daemon parks.
//!
//! The daemon parks a request that cannot complete at once, such as a pipe read that finds no data
//! or a `sem_wait()` that finds its semaphore at zero, in a wait table until it can complete it,
//! while the caller stays blocked. The C library keeps at most [`MAX_ACTIVE_REQUESTS`] requests of
//! a thread active, one for each blocking call nested through signal handlers, and a parked request
//! keeps its identifier active until the daemon answers or withdraws it. A wait table thus holds at
//! most that many requests of a thread, each under its own identifier, which bounds the requests of
//! a process by its threads. Only a client that bypasses the C library sends more, and the daemon
//! refuses them instead of growing its heap.

//==================================================================================================
// Imports
//==================================================================================================

use ::sys::{
    error::ErrorCode,
    ipc::{
        RequestIdentifier,
        MAX_ACTIVE_REQUESTS,
    },
    pm::{
        ProcessIdentifier,
        ThreadIdentifier,
    },
};

//==================================================================================================
// Constants
//==================================================================================================

/// Maximum number of requests of a thread that a wait table holds.
pub const PARKED_PER_THREAD_MAX: usize = MAX_ACTIVE_REQUESTS;

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Checks whether a wait table that holds the requests `parked`, each given by its process, its
/// thread, and its identifier, may park the request `request_id` of thread `tid` of `pid`.
///
/// # Errors
///
/// - [`ErrorCode::ResourceBusy`]: The table holds a request of the thread with the identifier
///   `request_id`, or [`PARKED_PER_THREAD_MAX`] requests of the thread.
pub fn admit(
    parked: impl IntoIterator<Item = (ProcessIdentifier, ThreadIdentifier, RequestIdentifier)>,
    pid: ProcessIdentifier,
    tid: ThreadIdentifier,
    request_id: RequestIdentifier,
) -> Result<(), ErrorCode> {
    let (count, duplicate): (usize, bool) = parked
        .into_iter()
        .filter(|&(parked_pid, parked_tid, _)| parked_pid == pid && parked_tid == tid)
        .fold((0, false), |(count, duplicate), (_, _, parked_id)| {
            (count + 1, duplicate || parked_id == request_id)
        });
    if duplicate || count >= PARKED_PER_THREAD_MAX {
        return Err(ErrorCode::ResourceBusy);
    }
    Ok(())
}
