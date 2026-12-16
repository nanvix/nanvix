// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::pm::{
    sync::condvar::Condvar,
    InterruptReason,
    SleepError,
};
use ::alloc::{
    collections::BTreeMap,
    sync::Arc,
};
use ::core::sync::atomic::{
    AtomicBool,
    AtomicUsize,
    Ordering,
};
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    ipc::{
        DataChunkHeader,
        Message,
        MAX_ACTIVE_REQUESTS,
    },
    pm::{
        ProcessIdentifier,
        ThreadIdentifier,
    },
    time::SystemTime,
};

//==================================================================================================
// Constants
//==================================================================================================

/// Ordering used for all atomic operations. Relaxed is safe because Nanvix is a single-core system
/// and the kernel runs with interrupts disabled.
const ORDER: Ordering = Ordering::Relaxed;

/// Maximum number of pending host bulk pulls.
const MAX_PENDING_BULK_PULLS: usize = ::config::kernel::MAX_THREADS * MAX_ACTIVE_REQUESTS;

//==================================================================================================
// Structures
//==================================================================================================

///
/// # Description
///
/// Outcome of a pending bulk pull, which the completion handler records before it wakes the pulling
/// thread.
///
#[derive(Default)]
struct BulkPullOutcome {
    /// Whether the completion arrived.
    completed: AtomicBool,
    /// Actual bytes transferred, valid once `completed` is set.
    bytes_transferred: AtomicUsize,
}

///
/// # Description
///
/// A pending bulk pull request: a thread that is sleeping on a condition variable while waiting for
/// the host I/O backend to supply the requested data via the vmbus.
///
struct PendingBulkPull {
    /// Process that owns the pulling thread.
    pid: ProcessIdentifier,
    /// Pulling thread.
    tid: ThreadIdentifier,
    /// Condition variable on which the pulling thread is sleeping.
    condvar: Condvar,
    /// Outcome of the pull, shared with the pulling thread.
    outcome: Arc<BulkPullOutcome>,
}

//==================================================================================================
// Global Variables
//==================================================================================================

/// Pending bulk pull requests keyed by the transfer identifier that UserVM assigned to them.
static mut PENDING_BULK_PULLS: BTreeMap<u32, PendingBulkPull> = BTreeMap::new();

//==================================================================================================
// Private Functions
//==================================================================================================

///
/// # Description
///
/// Returns the table of pending bulk pull requests.
///
/// # Returns
///
/// A mutable reference to the table of pending bulk pull requests.
///
/// # Safety
///
/// The caller must run on the single-core kernel with interrupts disabled and must not hold
/// another reference returned by this function at the same time.
///
unsafe fn pending_bulk_pulls<'a>() -> &'a mut BTreeMap<u32, PendingBulkPull> {
    let pending: *mut BTreeMap<u32, PendingBulkPull> = &raw mut PENDING_BULK_PULLS;
    // SAFETY: guaranteed by the caller.
    unsafe { &mut *pending }
}

///
/// # Description
///
/// Removes the pending host bulk pulls that `owned` selects, and cancels their transfers, so that
/// the host no longer writes the buffers of the pulls.
///
/// # Parameters
///
/// - `owned`: Selects the pulls to remove.
///
/// # Safety
///
/// The caller must run on the single-core kernel with interrupts disabled.
///
unsafe fn cancel_pending(owned: impl Fn(&PendingBulkPull) -> bool) {
    // SAFETY: guaranteed by the caller.
    let pending: &mut BTreeMap<u32, PendingBulkPull> = unsafe { pending_bulk_pulls() };
    pending.retain(|&transfer_id, pull| {
        if !owned(pull) {
            return true;
        }
        crate::stdio::cancel_bulk_pull(transfer_id);
        false
    });
}

//==================================================================================================
// Public Functions
//==================================================================================================

///
/// # Description
///
/// Registers a pending bulk pull for the calling thread and puts it to sleep. The thread is woken
/// by [`complete`] when the host responds with the bulk data.
///
/// A pull that ends without its completion is cancelled before this function returns, whether the
/// deadline expires, a signal interrupts the wait, or the pull cannot be registered: UserVM then
/// writes nothing to the buffer of the pull, which the caller may reuse at once, and it discards the
/// data of the reply of the host.
///
/// # Parameters
///
/// - `caller_pid`: Process identifier of the thread requesting the pull.
/// - `caller_tid`: Thread identifier of the thread requesting the pull.
/// - `transfer_id`: Transfer identifier that UserVM assigned to the pull.
/// - `alarm`: Optional absolute deadline that bounds the wait. [`None`] blocks until the host
///   responds; [`Some`] reports [`ErrorCode::OperationTimedOut`](sys::error::ErrorCode) once the
///   deadline elapses, so a slow or wedged host cannot block the guest thread forever.
///
/// # Returns
///
/// Upon successful completion (after being woken), the number of bytes transferred is returned.
/// A completion that arrives after the wait ended, but before the calling thread runs again, also
/// counts as a successful completion, because the data is in the buffer. On failure, a sleep error
/// is returned instead.
///
/// # Errors
///
/// Fails with [`ErrorCode::ResourceBusy`] if the pending table is full or already holds a pull with
/// the same transfer identifier.
///
pub fn register_and_sleep(
    caller_pid: ProcessIdentifier,
    caller_tid: ThreadIdentifier,
    transfer_id: u32,
    alarm: Option<SystemTime>,
) -> Result<usize, SleepError> {
    let condvar: Condvar = Condvar::new();
    let outcome: Arc<BulkPullOutcome> = Arc::new(BulkPullOutcome::default());

    // SAFETY: single-core system with interrupts disabled.
    let pending: &mut BTreeMap<u32, PendingBulkPull> = unsafe { pending_bulk_pulls() };

    if pending.len() >= MAX_PENDING_BULK_PULLS || pending.contains_key(&transfer_id) {
        let reason: &str = "cannot register host bulk pull";
        error!(
            "register_and_sleep(): {reason} (caller_tid={caller_tid:?}, \
             transfer_id={transfer_id}, pending={})",
            pending.len()
        );
        crate::stdio::cancel_bulk_pull(transfer_id);
        return Err(SleepError::Generic(Error::new(ErrorCode::ResourceBusy, reason)));
    }

    // Keep local clones of the condition variable and outcome, so that they remain valid after
    // `complete()` removes the entry.
    pending.insert(
        transfer_id,
        PendingBulkPull {
            pid: caller_pid,
            tid: caller_tid,
            condvar: condvar.clone(),
            outcome: outcome.clone(),
        },
    );

    trace!("bulk pull sleeping (caller_tid={caller_tid:?}, transfer_id={transfer_id})");

    // Sleep on the condition variable until the completion handler wakes us up or the deadline
    // expires. Only the completion handler notifies the condition variable, but a wakeup without
    // the completion would leave the transfer to the host, so wait again in that case.
    let error: SleepError = loop {
        // SAFETY: no global resources are held, the calling thread is not the kernel.
        match unsafe { condvar.wait(alarm) } {
            Ok(()) if outcome.completed.load(ORDER) => {
                return Ok(outcome.bytes_transferred.load(ORDER));
            },
            Ok(()) => continue,
            Err(error) => break error,
        }
    };

    // SAFETY: single-core system with interrupts disabled.
    let pending: &mut BTreeMap<u32, PendingBulkPull> = unsafe { pending_bulk_pulls() };
    // Once the completion removed the entry, UserVM may give the identifier to a later pull, whose
    // entry this thread must leave alone.
    let still_pending: bool = pending
        .get(&transfer_id)
        .is_some_and(|entry| Arc::ptr_eq(&entry.outcome, &outcome));
    if still_pending {
        // The host may still reply, and UserVM would write the reply to the buffer, which the
        // caller owns again once this function returns: cancel the transfer first.
        pending.remove(&transfer_id);
        crate::stdio::cancel_bulk_pull(transfer_id);
    } else if outcome.completed.load(ORDER)
        && !matches!(error, SleepError::Interrupted(InterruptReason::Killed))
    {
        // The completion arrived after the wait ended, but before this thread ran again, so the
        // data is in the buffer. A killed thread exits instead.
        return Ok(outcome.bytes_transferred.load(ORDER));
    }
    Err(error)
}

///
/// # Description
///
/// Completes a pending bulk pull by extracting the transfer identifier and transfer length from a
/// [`PullResponse`] message, storing the result, and waking the sleeping thread.
///
/// The message payload must contain a serialized [`DataChunkHeader`] starting at byte offset 0.
/// The `data_addr` field holds the transfer identifier of the pending request to wake, and
/// `data_len` holds the actual number of bytes transferred. The completion of a pull that was
/// cancelled, or whose thread exited, matches no pending request: UserVM discarded its data.
///
/// # Parameters
///
/// - `message`: The [`PullResponse`] message whose payload encodes the completion info.
///
/// # Returns
///
/// `true` if a matching pending pull was found and the thread was woken, `false` otherwise.
///
pub fn complete(message: &Message) -> bool {
    // Extract the DataChunkHeader from the message payload.
    let mut header_bytes: [u8; DataChunkHeader::SIZE] = [0u8; DataChunkHeader::SIZE];
    header_bytes.copy_from_slice(&message.payload[..DataChunkHeader::SIZE]);
    let header: DataChunkHeader = match DataChunkHeader::try_from_bytes(header_bytes) {
        Ok(h) => h,
        Err(e) => {
            error!("complete(): failed to parse data chunk transfer header from payload: {e:?}");
            return false;
        },
    };

    let transfer_id: u32 = header.data_addr();
    let bytes_transferred: usize = header.data_len() as usize;

    // SAFETY: single-core system with interrupts disabled.
    let pending: &mut BTreeMap<u32, PendingBulkPull> = unsafe { pending_bulk_pulls() };

    // Find and remove the exact pending pull.
    let Some(entry): Option<PendingBulkPull> = pending.remove(&transfer_id) else {
        return false;
    };

    // Store the actual bytes transferred so the woken thread can read it.
    entry
        .outcome
        .bytes_transferred
        .store(bytes_transferred, ORDER);
    entry.outcome.completed.store(true, ORDER);

    // Wake up the sleeping thread via the condition variable.
    // SAFETY: the calling process does not hold a reference to the process manager.
    if let Err(e) = unsafe { entry.condvar.notify_thread(entry.tid) } {
        error!(
            "complete(): failed to wake up sleeping pull thread (tid={:?}, error={e:?})",
            entry.tid
        );
    }

    trace!(
        "bulk pull completed (caller_tid={:?}, transfer_id={transfer_id}, \
         bytes_transferred={bytes_transferred})",
        entry.tid
    );

    true
}

///
/// # Description
///
/// Removes, and cancels, the pending host bulk pulls owned by a terminated process, whose buffers
/// the process releases.
///
/// # Parameters
///
/// - `pid`: Identifier of the terminated process.
///
/// # Safety
///
/// This function accesses global mutable state and must run on the single-core kernel with
/// interrupts disabled.
///
pub unsafe fn cleanup_process(pid: ProcessIdentifier) {
    // SAFETY: guaranteed by the caller.
    unsafe { cancel_pending(|pull| pull.pid == pid) };
}

///
/// # Description
///
/// Removes, and cancels, the pending host bulk pulls owned by an exiting thread.
///
/// # Parameters
///
/// - `tid`: Identifier of the exiting thread.
///
/// # Safety
///
/// This function accesses global mutable state and must run on the single-core kernel with
/// interrupts disabled.
///
pub unsafe fn cleanup_thread(tid: ThreadIdentifier) {
    // SAFETY: guaranteed by the caller.
    unsafe { cancel_pending(|pull| pull.tid == tid) };
}
