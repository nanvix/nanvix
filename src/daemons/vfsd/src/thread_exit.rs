// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Reclamation of the requests of client threads that terminate.
//!
//! The kernel sends vfsd a copy of every thread-termination record, ordered after every message that
//! the thread sent before it terminated. Once the record arrives, the thread can send no further
//! request and no response can reach it, so vfsd drops the requests that the thread left behind:
//! incomplete multipart requests, parked console and pipe requests, queued semaphore, `flock()`,
//! and record lock waits, the sends and receives that wait for message queues, and pending hostfs
//! operations, which become tombstones until their late replies drain. The requests of sibling
//! threads stay.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    assembler::{
        AssemblerEntry,
        AssemblerKey,
        purge_thread,
    },
    console_wait::ConsoleWaitTable,
    handler,
    pending::PendingQueue,
    pipe_wait::PipeWaitTable,
};
use ::core::mem;
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    event::ThreadTerminationInfo,
    ipc::{
        Message,
        MessageSender,
    },
    pm::{
        ProcessIdentifier,
        ThreadIdentifier,
    },
};
use alloc::collections::{
    BTreeMap,
    BTreeSet,
};

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Drops the requests that a terminated thread left in vfsd, as a thread-termination event reports,
/// and serves the requests that waited behind them.
///
/// # Errors
///
/// Returns an error if the kernel did not send the event, or if it does not carry a
/// thread-termination record.
pub(crate) fn handle_thread_termination(
    message: &Message,
    assemblers: &mut BTreeMap<AssemblerKey, AssemblerEntry>,
    pending: &mut PendingQueue,
    console_wait: &mut ConsoleWaitTable,
    pipe_wait: &mut PipeWaitTable,
) -> Result<(), Error> {
    let info: ThreadTerminationInfo = parse_thread_termination(message)?;
    let (pipes, console): (BTreeSet<u64>, bool) =
        purge_thread_requests(info.pid, info.tid, assemblers, pending, console_wait, pipe_wait);
    // A request queued behind a dropped one may proceed now: a write may fit in the free space, and
    // a console read may take an error or the input that it waits for.
    for pipe_id in pipes {
        handler::pipe::rebalance(pipe_id, pipe_wait);
    }
    if console {
        handler::service_console_readers(console_wait);
        handler::service_pending_console_input(console_wait);
    }
    ::syslog::trace!(
        "reclaimed requests of terminated thread (pid={:?}, tid={:?})",
        info.pid,
        info.tid
    );
    Ok(())
}

/// Drops the requests of thread `tid` of process `pid`.
///
/// Returns the pipes whose wait queues lost a request, and whether a console read was dropped.
fn purge_thread_requests(
    pid: ProcessIdentifier,
    tid: ThreadIdentifier,
    assemblers: &mut BTreeMap<AssemblerKey, AssemblerEntry>,
    pending: &mut PendingQueue,
    console_wait: &mut ConsoleWaitTable,
    pipe_wait: &mut PipeWaitTable,
) -> (BTreeSet<u64>, bool) {
    purge_thread(assemblers, pid, tid);
    pending.purge_tid(pid, tid);
    // Unlike a dropped pipe or console request, a dropped semaphore wait holds up no other request,
    // and a message queue already retries the delivery of a message reserved for a dropped receive,
    // which then goes to the next receive.
    handler::semaphore::purge_tid(pid, tid);
    handler::mqueue::purge_tid(pid, tid);
    handler::flock::purge_tid(pid, tid);
    handler::record_lock::purge_tid(pid, tid);
    (pipe_wait.purge_tid(pid, tid), console_wait.purge_tid(pid, tid))
}

/// Authenticates and decodes a thread-termination event.
///
/// # Errors
///
/// Returns `PermissionDenied` if the kernel did not send the event, and `InvalidMessage` if it does
/// not carry a thread-termination record.
fn parse_thread_termination(message: &Message) -> Result<ThreadTerminationInfo, Error> {
    // Local IPC stamps the real sender, so a process that selects this message type cannot pose as
    // the kernel.
    let source: MessageSender = message.source;
    if source != MessageSender::KERNEL {
        let reason: &str = "thread termination event did not originate from kernel";
        ::syslog::warn!("{reason} (source={source:?})");
        return Err(Error::new(ErrorCode::PermissionDenied, reason));
    }

    let raw_info: [u8; mem::size_of::<ThreadTerminationInfo>()] = message
        .payload
        .get(..mem::size_of::<ThreadTerminationInfo>())
        .and_then(|raw_info| raw_info.try_into().ok())
        .ok_or_else(|| {
            Error::new(ErrorCode::InvalidMessage, "invalid thread termination event payload")
        })?;
    Ok(ThreadTerminationInfo::from_ne_bytes(raw_info))
}

//==================================================================================================
// Tests
//==================================================================================================

#[cfg(test)]
mod tests;
