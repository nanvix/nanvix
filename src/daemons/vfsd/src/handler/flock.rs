// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! `flock()` locks.
//!
//! The locks live in the [`FileLockTable`] of the VFS library, by the lock targets of the
//! descriptors that the C library locks; this module serves the requests of the C library on them.
//! A request for a lock that conflicts with the lock of another description waits in the table, as
//! a blocking pipe read is parked, while the caller stays blocked in a tagged pull. Once vfsd
//! grants the lock, or fails the request, it releases that pull with a deferred empty push and
//! then sends the response, so the event loop never blocks on a waiter. vfsd takes a lock back if
//! the thread of a request, whether it waited or not, terminates before it gets the response, as no
//! thread would know of the lock.
//!
//! vfsd grants the waiting requests that no longer conflict each time a lock is given up: by
//! `LOCK_UN`, by a request for the other kind of lock, or by a description that loses its last
//! descriptor to `close()`, `dup2()`, `exec()`, or exit, which the VFS library reports after the
//! event that dropped it (see [`serve_released()`]).

//==================================================================================================
// Imports
//==================================================================================================

// Kernel calls fault on the host, so the unit tests replace the functions that make them.
#[cfg(test)]
use self::tests::{
    register_deferred_empty,
    send,
};
use crate::error::{
    ResponseContext,
    build_error,
    fat32_to_error_code,
};
#[cfg(not(test))]
use crate::pending::register_deferred_empty;
use ::alloc::{
    collections::BTreeSet,
    vec::Vec,
};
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
use ::sysapi::{
    ffi::c_int,
    sys_file::{
        LOCK_EX,
        LOCK_NB,
        LOCK_SH,
        LOCK_UN,
    },
};
use ::syscall::{
    SystemCallMessageKind,
    sys::file::message::{
        FileLockRequest,
        FileLockResponse,
    },
};
use ::vfs::flock::{
    FileKey,
    FileLockTable,
    FileLockWaiter,
    Grant,
    LockKind,
    LockTarget,
};

//==================================================================================================
// Global Variables
//==================================================================================================

/// `flock()` locks of the system.
///
/// The event loop serves every request in one thread, so this lock is never contended. It keeps
/// the table reachable from the process-management handlers.
static LOCKS: ::spin::Mutex<FileLockTable> = ::spin::Mutex::new(FileLockTable::new());

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Handles a request of `flock()`, or the cancellation of one, and returns the response to send at
/// once, if any: vfsd answers a request for a lock itself once it completes, so as to take the lock
/// back if the caller is gone.
pub(crate) fn handle_request(
    context: ResponseContext,
    kind: SystemCallMessageKind,
    request: FileLockRequest,
) -> Option<Message> {
    let tid: ThreadIdentifier = context.source_tid();
    let answer: Result<(SystemCallMessageKind, u32), ErrorCode> = match kind {
        SystemCallMessageKind::FileLockRequest if FileLockRequest::waits(request.operation()) => {
            lock_waiting(context, request.fd(), request.operation());
            return None;
        },
        SystemCallMessageKind::FileLockRequest => {
            lock(context, request.fd(), request.operation());
            return None;
        },
        SystemCallMessageKind::FileLockCancelRequest => {
            let waiter: FileLockWaiter = FileLockWaiter {
                pid: context.source_pid(),
                tid,
                request_id: request.target(),
            };
            // A withdrawn request held up no other one.
            let cancelled: bool = LOCKS.lock().cancel(waiter);
            Ok((SystemCallMessageKind::FileLockCancelResponse, u32::from(cancelled)))
        },
        _ => Err(ErrorCode::InvalidMessage),
    };
    Some(match answer {
        Ok((kind, value)) => FileLockResponse::build(tid, kind, value),
        Err(code) => build_error(tid, code),
    })
}

/// Grants the requests that wait for the locks that the descriptions which lost their last
/// descriptor gave up, and fails the requests of these descriptions.
///
/// The event loop calls it after each event, as any of them may drop a description.
pub(crate) fn serve_released() {
    let released: Vec<LockTarget> = ::vfs::flock::take_released();
    if released.is_empty() {
        return;
    }
    let mut locks: ::spin::MutexGuard<'_, FileLockTable> = LOCKS.lock();
    // Every description that the event dropped gives its lock and its requests up before any
    // request is granted, so that no request of such a description gets a lock.
    for &target in &released {
        for waiter in locks.release(target) {
            answer(waiter, Err(ErrorCode::BadFile));
        }
    }
    let files: BTreeSet<FileKey> = released.iter().map(|target| target.key).collect();
    for key in files {
        serve(&mut locks, key);
    }
}

/// Drops the waiting requests of process `pid`, which replaces its image or exits.
pub(crate) fn purge_pid(pid: ProcessIdentifier) {
    LOCKS.lock().purge_pid(pid);
}

/// Drops the waiting requests of thread `tid` of process `pid`, which terminated.
pub(crate) fn purge_tid(pid: ProcessIdentifier, tid: ThreadIdentifier) {
    LOCKS.lock().purge_tid(pid, tid);
}

/// Serves a request that never waits, one with `LOCK_NB` or with `LOCK_UN`, and answers it at once.
fn lock(context: ResponseContext, fd: c_int, operation: c_int) {
    let tid: ThreadIdentifier = context.source_tid();
    let request: Result<(Option<LockKind>, LockTarget), ErrorCode> =
        lock_kind(operation).and_then(|kind| Ok((kind, lock_target(fd)?)));
    let mut locks: ::spin::MutexGuard<'_, FileLockTable> = LOCKS.lock();
    let locked: Result<Option<Grant>, ErrorCode> = match request {
        Ok((Some(kind), target)) => locks.lock(target, kind, None),
        Ok((None, target)) => {
            locks.unlock(target);
            Ok(None)
        },
        Err(code) => Err(code),
    };
    let response: Message = match locked {
        Ok(_) => FileLockResponse::build(tid, SystemCallMessageKind::FileLockResponse, 0),
        Err(code) => build_error(tid, code),
    };
    // Take the lock back if the caller is gone already, before any request depends on it.
    let delivered: bool = send(context, &response);
    if let (false, Ok(Some(grant))) = (delivered, locked) {
        locks.revert(grant);
    }
    if let Ok((_, target)) = request {
        serve(&mut locks, target.key);
    }
}

/// Serves a request that may wait for its lock, which is answered once it completes.
fn lock_waiting(context: ResponseContext, fd: c_int, operation: c_int) {
    let waiter: FileLockWaiter = FileLockWaiter {
        pid: context.source_pid(),
        tid: context.source_tid(),
        request_id: context.request_id(),
    };
    // A request that may wait requests a lock, unless its operation is invalid.
    let request: Result<(LockTarget, LockKind), ErrorCode> = lock_kind(operation)
        .and_then(|kind| kind.ok_or(ErrorCode::InvalidArgument))
        .and_then(|kind| Ok((lock_target(fd)?, kind)));
    let (target, kind): (LockTarget, LockKind) = match request {
        Ok(request) => request,
        Err(code) => {
            answer(waiter, Err(code));
            return;
        },
    };
    let mut locks: ::spin::MutexGuard<'_, FileLockTable> = LOCKS.lock();
    match locks.lock(target, kind, Some(waiter)) {
        // Take the lock back if the caller is gone already.
        Ok(Some(grant)) => {
            if !answer(waiter, Ok(())) {
                locks.revert(grant);
            }
        },
        Ok(None) => {},
        Err(code) => {
            answer(waiter, Err(code));
        },
    }
    serve(&mut locks, target.key);
}

/// Returns the kind of lock that a `flock()` operation requests, or `None` for `LOCK_UN`.
///
/// # Errors
///
/// - [`ErrorCode::InvalidArgument`]: The operation is neither `LOCK_SH`, `LOCK_EX`, nor
///   `LOCK_UN`, with or without `LOCK_NB`.
fn lock_kind(operation: c_int) -> Result<Option<LockKind>, ErrorCode> {
    match operation & !LOCK_NB {
        LOCK_SH => Ok(Some(LockKind::Shared)),
        LOCK_EX => Ok(Some(LockKind::Exclusive)),
        LOCK_UN => Ok(None),
        _ => Err(ErrorCode::InvalidArgument),
    }
}

/// Returns the lock target of descriptor `fd` of the caller.
fn lock_target(fd: c_int) -> Result<LockTarget, ErrorCode> {
    ::vfs::flock::lock_target(fd).map_err(|error| fat32_to_error_code(&error))
}

/// Grants the locks of the requests that wait for file `key` and no longer conflict.
fn serve(locks: &mut FileLockTable, key: FileKey) {
    while let Some((waiter, grant)) = locks.grant_next(key) {
        if !answer(waiter, Ok(())) {
            locks.revert(grant);
        }
    }
}

/// Answers a request that may wait with `result`, and returns whether its thread got the answer: a
/// thread that is gone, or that terminates once its push is registered, gets none.
fn answer(waiter: FileLockWaiter, result: Result<(), ErrorCode>) -> bool {
    let context: ResponseContext =
        ResponseContext::new(MessageSender::new(waiter.pid, waiter.tid), waiter.request_id);
    match register_deferred_empty(context) {
        Ok(()) => {},
        // The thread holds as many unpulled deferred pushes as the kernel allows, as a client that
        // sends requests without pulling their transfers does, which must not flood the log.
        Err(error) if error.code == ErrorCode::ResourceBusy => return false,
        Err(error) => {
            ::syslog::warn!("flock waiter is gone (waiter={waiter:?}, error={error:?})");
            return false;
        },
    }
    let response: Message = match result {
        Ok(()) => FileLockResponse::build(waiter.tid, SystemCallMessageKind::FileLockResponse, 0),
        Err(code) => build_error(waiter.tid, code),
    };
    send(context, &response)
}

/// Sends `response` to the thread of `context`, and returns whether the kernel delivered it.
#[cfg(not(test))]
fn send(context: ResponseContext, response: &Message) -> bool {
    match context.try_send(response) {
        Ok(()) => true,
        Err(error) => {
            ::syslog::warn!("flock caller is gone (context={context:?}, error={error:?})");
            false
        },
    }
}

//==================================================================================================
// Tests
//==================================================================================================

#[cfg(test)]
mod tests;
