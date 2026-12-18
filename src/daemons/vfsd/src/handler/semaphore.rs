// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Named semaphores.
//!
//! The namespace of named semaphores lives in [`SemaphoreTable`]; this module serves the requests
//! of the C library on it. A `sem_wait()` that finds the value of its semaphore at zero is queued
//! in the table, as a blocking pipe read is parked in the pipe wait table, while the caller stays
//! blocked in a tagged pull. A post that hands the semaphore over to a queued waiter, or an error
//! that fails it, releases that pull with a deferred empty push and then sends the response, so
//! the event loop never blocks on a waiter.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    error::{
        ResponseContext,
        build_error,
    },
    pending::register_deferred_empty,
};
use ::alloc::vec::Vec;
use ::sys::{
    error::ErrorCode,
    ipc::{
        Message,
        MessageSender,
    },
    pm::{
        ProcessIdentifier,
        ThreadIdentifier,
    },
};
use ::syscall::{
    SystemCallMessageKind,
    semaphore::message::{
        SemaphoreOpenRequest,
        SemaphoreRequest,
        SemaphoreResponse,
        SemaphoreUnlinkRequest,
        semaphore_name,
    },
};
use ::vfs::semaphore::{
    SemaphoreTable,
    SemaphoreWaiter,
};

//==================================================================================================
// Global Variables
//==================================================================================================

/// Named semaphores of the system.
///
/// The event loop serves every request in one thread, so this lock is never contended. It keeps
/// the table reachable from the multipart dispatch path and from the process-management handlers.
static SEMAPHORES: ::spin::Mutex<SemaphoreTable> = ::spin::Mutex::new(SemaphoreTable::new());

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Handles a request of `sem_open()`.
pub(crate) fn handle_open(context: ResponseContext, request: SemaphoreOpenRequest) -> Message {
    let tid: ThreadIdentifier = context.source_tid();
    let opened: Result<u64, ErrorCode> = semaphore_name(&request.name)
        .map_err(|error| error.code)
        .and_then(|name| {
            let pid: ProcessIdentifier = context.source_pid();
            SEMAPHORES
                .lock()
                .open(pid, name, request.oflag, request.value, request.address)
        });
    match opened {
        Ok(address) => {
            SemaphoreResponse::build(tid, SystemCallMessageKind::SemaphoreOpenResponse, address)
        },
        Err(code) => build_error(tid, code),
    }
}

/// Handles a request of `sem_unlink()`.
pub(crate) fn handle_unlink(context: ResponseContext, request: SemaphoreUnlinkRequest) -> Message {
    let tid: ThreadIdentifier = context.source_tid();
    let unlinked: Result<Vec<SemaphoreWaiter>, ErrorCode> = semaphore_name(&request.name)
        .map_err(|error| error.code)
        .and_then(|name| SEMAPHORES.lock().unlink(name));
    match unlinked {
        Ok(orphans) => {
            fail_orphans(orphans);
            SemaphoreResponse::build(tid, SystemCallMessageKind::SemaphoreUnlinkResponse, 0)
        },
        Err(code) => build_error(tid, code),
    }
}

/// Handles a request on a named semaphore that the caller has open, and returns the response to
/// send at once, if any: a `sem_wait()` is answered once the caller acquires the semaphore.
pub(crate) fn handle_request(
    context: ResponseContext,
    kind: SystemCallMessageKind,
    request: SemaphoreRequest,
) -> Option<Message> {
    let pid: ProcessIdentifier = context.source_pid();
    let tid: ThreadIdentifier = context.source_tid();
    let address: u64 = request.address();
    let mut semaphores: ::spin::MutexGuard<'_, SemaphoreTable> = SEMAPHORES.lock();
    let answer: Result<(SystemCallMessageKind, u64), ErrorCode> = match kind {
        SystemCallMessageKind::SemaphoreWaitRequest => {
            let waiter: SemaphoreWaiter = SemaphoreWaiter {
                pid,
                tid,
                request_id: context.request_id(),
            };
            match semaphores.wait(pid, address, Some(waiter)) {
                // Give the semaphore back if the caller is gone already.
                Ok(true) => {
                    if !grant(waiter) {
                        let _ = post(&mut semaphores, pid, address);
                    }
                },
                Ok(false) => {},
                Err(code) => fail(waiter, code),
            }
            return None;
        },
        SystemCallMessageKind::SemaphorePostRequest => post(&mut semaphores, pid, address)
            .map(|()| (SystemCallMessageKind::SemaphorePostResponse, 0)),
        SystemCallMessageKind::SemaphoreTryWaitRequest => semaphores
            .wait(pid, address, None)
            .map(|_| (SystemCallMessageKind::SemaphoreTryWaitResponse, 0)),
        SystemCallMessageKind::SemaphoreGetValueRequest => semaphores
            .value(pid, address)
            .map(|value| (SystemCallMessageKind::SemaphoreGetValueResponse, u64::from(value))),
        SystemCallMessageKind::SemaphoreCloseRequest => {
            semaphores.close(pid, address).map(|(released, orphans)| {
                fail_orphans(orphans);
                (SystemCallMessageKind::SemaphoreCloseResponse, u64::from(released))
            })
        },
        SystemCallMessageKind::SemaphoreWaitCancelRequest => {
            let cancelled: bool = semaphores.cancel(SemaphoreWaiter {
                pid,
                tid,
                request_id: request.target(),
            });
            Ok((SystemCallMessageKind::SemaphoreWaitCancelResponse, u64::from(cancelled)))
        },
        _ => Err(ErrorCode::InvalidMessage),
    };
    Some(match answer {
        Ok((kind, value)) => SemaphoreResponse::build(tid, kind, value),
        Err(code) => build_error(tid, code),
    })
}

/// Gives a forked child the named semaphores that its parent has open.
pub(crate) fn fork(parent: ProcessIdentifier, child: ProcessIdentifier) {
    SEMAPHORES.lock().fork(parent, child);
}

/// Closes the named semaphores of a process that replaces its image or exits, and drops the waits
/// of its threads.
pub(crate) fn release_process(pid: ProcessIdentifier) {
    let orphans: Vec<SemaphoreWaiter> = SEMAPHORES.lock().release_process(pid);
    fail_orphans(orphans);
}

/// Drops the waits of thread `tid` of process `pid`, which terminated.
pub(crate) fn purge_tid(pid: ProcessIdentifier, tid: ThreadIdentifier) {
    SEMAPHORES.lock().purge_tid(pid, tid);
}

/// Posts a semaphore, handing it over to its waiters until one of them takes it.
fn post(table: &mut SemaphoreTable, pid: ProcessIdentifier, address: u64) -> Result<(), ErrorCode> {
    while let Some(waiter) = table.post(pid, address)? {
        if grant(waiter) {
            break;
        }
    }
    Ok(())
}

/// Answers a waiter that acquired its semaphore, and returns whether the waiter still exists.
fn grant(waiter: SemaphoreWaiter) -> bool {
    let context: ResponseContext = context(waiter);
    if let Err(error) = register_deferred_empty(context) {
        ::syslog::warn!("semaphore waiter is gone (waiter={waiter:?}, error={error:?})");
        return false;
    }
    let kind: SystemCallMessageKind = SystemCallMessageKind::SemaphoreWaitResponse;
    context.send(&SemaphoreResponse::build(waiter.tid, kind, 0));
    true
}

/// Fails a waiter with `code`.
fn fail(waiter: SemaphoreWaiter, code: ErrorCode) {
    let context: ResponseContext = context(waiter);
    match register_deferred_empty(context) {
        Ok(()) => context.send(&build_error(waiter.tid, code)),
        // The thread holds as many unpulled deferred pushes as the kernel allows, as a client that
        // sends requests without pulling their transfers does, which must not flood the log.
        Err(error) if error.code == ErrorCode::ResourceBusy => {},
        Err(error) => {
            ::syslog::warn!("semaphore waiter is gone (waiter={waiter:?}, error={error:?})")
        },
    }
}

/// Fails the waiters of a semaphore that was destroyed.
fn fail_orphans(orphans: Vec<SemaphoreWaiter>) {
    for waiter in orphans {
        fail(waiter, ErrorCode::InvalidArgument);
    }
}

/// Returns the routing metadata of the response to a waiter.
fn context(waiter: SemaphoreWaiter) -> ResponseContext {
    ResponseContext::new(MessageSender::new(waiter.pid, waiter.tid), waiter.request_id)
}

//==================================================================================================
// Tests
//==================================================================================================

#[cfg(test)]
mod tests;
