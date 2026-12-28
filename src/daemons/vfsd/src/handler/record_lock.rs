// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Record locks of `fcntl()`.
//!
//! The locks live in the [`RecordLockTable`] of the VFS library, by the files of the descriptors
//! that the C library locks through; this module serves the `F_GETLK`, `F_SETLK`, and `F_SETLKW`
//! requests of the C library on them. A request of `F_SETLKW` for a lock that conflicts with the
//! lock of another process waits in the table, as a blocking `flock()` does (see [`super::flock`]):
//! once vfsd grants the lock, or fails the request, it releases the tagged pull of the caller with a
//! deferred empty push and then sends the response. vfsd changes the locks of a request only once
//! its thread got the response, whether the request waited or not, as no thread would know of the
//! change otherwise.
//!
//! vfsd grants the waiting requests that no longer conflict each time locks are given up: by
//! `F_UNLCK`, by a lock that replaces locks of its process, by a process that exits, or by a process
//! that closes a descriptor of the file, which the VFS library reports after the event that closed
//! it (see [`serve_closed()`]).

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
    fcntl::{
        file_control_request::{
            F_GETLK,
            F_SETLK,
            F_SETLKW,
        },
        file_lock_type::{
            F_RDLCK,
            F_UNLCK,
            F_WRLCK,
        },
        flock,
    },
    ffi::{
        c_int,
        c_short,
    },
    sys_types::off_t,
    unistd::file_seek::{
        SEEK_CUR,
        SEEK_SET,
    },
};
use ::syscall::{
    SystemCallMessageKind,
    fcntl::message::{
        RecordLockRequest,
        RecordLockResponse,
    },
};
use ::vfs::{
    flock::{
        FileKey,
        FileLockWaiter,
    },
    record_lock::{
        ByteRange,
        ClosedDescriptor,
        RecordKind,
        RecordLock,
        RecordLockTable,
        RecordTarget,
    },
};

//==================================================================================================
// Global Variables
//==================================================================================================

/// Record locks of the system.
///
/// The event loop serves every request in one thread, so this lock is never contended. It keeps
/// the table reachable from the process-management handlers.
static LOCKS: ::spin::Mutex<RecordLockTable> = ::spin::Mutex::new(RecordLockTable::new());

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Handles a record lock command of `fcntl()`, or the cancellation of one, and returns the
/// response to send at once, if any: vfsd answers a request that may change locks itself once it
/// completes, so as to change no lock if the caller is gone.
pub(crate) fn handle_request(
    context: ResponseContext,
    kind: SystemCallMessageKind,
    request: RecordLockRequest,
) -> Option<Message> {
    let (pid, tid): (ProcessIdentifier, ThreadIdentifier) =
        (context.source_pid(), context.source_tid());
    let lock: flock = request.lock();
    let answer: Result<(SystemCallMessageKind, bool, flock), ErrorCode> = match kind {
        SystemCallMessageKind::RecordLockRequest
            if RecordLockRequest::waits(request.command(), lock.l_type) =>
        {
            lock_waiting(context, request.fd(), &lock);
            return None;
        },
        SystemCallMessageKind::RecordLockRequest
            if matches!(request.command(), F_SETLK | F_SETLKW) =>
        {
            set(context, request.fd(), &lock);
            return None;
        },
        SystemCallMessageKind::RecordLockRequest if request.command() == F_GETLK => {
            let reported: Result<flock, ErrorCode> = test(pid, request.fd(), &lock);
            reported.map(|reported| (SystemCallMessageKind::RecordLockResponse, false, reported))
        },
        SystemCallMessageKind::RecordLockRequest => Err(ErrorCode::InvalidArgument),
        SystemCallMessageKind::RecordLockCancelRequest => {
            let waiter: FileLockWaiter = FileLockWaiter {
                pid,
                tid,
                request_id: request.target(),
            };
            // A withdrawn request held up no other one.
            let cancelled: bool = LOCKS.lock().cancel(waiter);
            Ok((SystemCallMessageKind::RecordLockCancelResponse, cancelled, flock::default()))
        },
        _ => Err(ErrorCode::InvalidMessage),
    };
    Some(match answer {
        Ok((kind, waited, reported)) => RecordLockResponse::build(tid, kind, waited, &reported),
        Err(code) => build_error(tid, code),
    })
}

/// Gives up the locks of the processes that closed descriptors of their files, fails their requests
/// that waited through these descriptors, and grants the requests that the locks held up.
///
/// The event loop calls it after each event, as any of them may close descriptors.
pub(crate) fn serve_closed() {
    let closed: Vec<ClosedDescriptor> = ::vfs::record_lock::take_closed();
    if closed.is_empty() {
        return;
    }
    let mut locks: ::spin::MutexGuard<'_, RecordLockTable> = LOCKS.lock();
    // Every process that the event closed descriptors of gives its locks and its requests up before
    // any request is granted, so that no request through a closed descriptor gets a lock.
    for descriptor in &closed {
        for waiter in locks.close(descriptor.pid, descriptor.fd, descriptor.key) {
            answer(waiter, Err(ErrorCode::BadFile));
        }
    }
    let files: BTreeSet<FileKey> = closed.iter().map(|descriptor| descriptor.key).collect();
    for key in files {
        serve(&mut locks, key);
    }
}

/// Gives up the locks of process `pid`, which exits, drops its waiting requests, and grants the
/// requests that its locks held up.
pub(crate) fn release_process(pid: ProcessIdentifier) {
    let mut locks: ::spin::MutexGuard<'_, RecordLockTable> = LOCKS.lock();
    for key in locks.release_pid(pid) {
        serve(&mut locks, key);
    }
}

/// Drops the waiting requests of process `pid`, which replaces its image and keeps its locks.
pub(crate) fn purge_pid(pid: ProcessIdentifier) {
    LOCKS.lock().purge_pid(pid);
}

/// Drops the waiting requests of thread `tid` of process `pid`, which terminated.
pub(crate) fn purge_tid(pid: ProcessIdentifier, tid: ThreadIdentifier) {
    LOCKS.lock().purge_tid(pid, tid);
}

/// Serves `F_GETLK`: returns the lock of another process that conflicts with `lock` on the file of
/// descriptor `fd` of process `pid` and starts first, or a lock of type `F_UNLCK` if there is none.
fn test(pid: ProcessIdentifier, fd: c_int, lock: &flock) -> Result<flock, ErrorCode> {
    let kind: RecordKind = record_kind(lock.l_type)?.ok_or(ErrorCode::InvalidArgument)?;
    let (key, range): (FileKey, ByteRange) = target(fd, lock, None)?;
    let request: RecordLock = RecordLock {
        owner: pid,
        kind,
        range,
    };
    Ok(match LOCKS.lock().conflict(key, &request) {
        Some(held) => flock {
            l_type: lock_type(held.kind),
            l_start: held.range.start(),
            l_len: held.range.length(),
            l_pid: i32::from(held.owner),
            ..flock::default()
        },
        None => flock {
            l_type: F_UNLCK,
            ..flock::default()
        },
    })
}

/// Serves a request that never waits, `F_SETLK`, or `F_SETLKW` for `F_UNLCK`, and answers it at
/// once.
fn set(context: ResponseContext, fd: c_int, lock: &flock) {
    let reply = |outcome: Result<(), ErrorCode>| send(context, &response(context, outcome));
    let request: Result<(Option<RecordKind>, (FileKey, ByteRange)), ErrorCode> =
        record_kind(lock.l_type).and_then(|kind| Ok((kind, target(fd, lock, kind)?)));
    let (kind, (key, range)): (Option<RecordKind>, (FileKey, ByteRange)) = match request {
        Ok(request) => request,
        Err(code) => {
            reply(Err(code));
            return;
        },
    };
    let mut locks: ::spin::MutexGuard<'_, RecordLockTable> = LOCKS.lock();
    if locks
        .set(key, context.source_pid(), kind, range, reply)
        .is_ok()
    {
        serve(&mut locks, key);
    }
}

/// Serves a request of `F_SETLKW` for a lock, which is answered once it completes.
fn lock_waiting(context: ResponseContext, fd: c_int, lock: &flock) {
    let waiter: FileLockWaiter = FileLockWaiter {
        pid: context.source_pid(),
        tid: context.source_tid(),
        request_id: context.request_id(),
    };
    let request: Result<(FileKey, RecordLock), ErrorCode> = record_kind(lock.l_type)
        .and_then(|kind| kind.ok_or(ErrorCode::InvalidArgument))
        .and_then(|kind| {
            let (key, range): (FileKey, ByteRange) = target(fd, lock, Some(kind))?;
            let owner: ProcessIdentifier = waiter.pid;
            Ok((key, RecordLock { owner, kind, range }))
        });
    let (key, request): (FileKey, RecordLock) = match request {
        Ok(request) => request,
        Err(code) => {
            answer(waiter, Err(code));
            return;
        },
    };
    let mut locks: ::spin::MutexGuard<'_, RecordLockTable> = LOCKS.lock();
    // A request that conflicts with no lock is granted at once.
    match locks.wait(key, request, waiter, fd) {
        Ok(()) => serve(&mut locks, key),
        Err(code) => {
            answer(waiter, Err(code));
        },
    }
}

/// Returns the kind of lock that a lock of type `l_type` sets, or `None` for `F_UNLCK`.
///
/// # Errors
///
/// - [`ErrorCode::InvalidArgument`]: The type is neither `F_RDLCK`, `F_WRLCK`, nor `F_UNLCK`.
fn record_kind(l_type: c_short) -> Result<Option<RecordKind>, ErrorCode> {
    match l_type {
        F_RDLCK => Ok(Some(RecordKind::Read)),
        F_WRLCK => Ok(Some(RecordKind::Write)),
        F_UNLCK => Ok(None),
        _ => Err(ErrorCode::InvalidArgument),
    }
}

/// Returns the type of a lock of kind `kind`.
fn lock_type(kind: RecordKind) -> c_short {
    match kind {
        RecordKind::Read => F_RDLCK,
        RecordKind::Write => F_WRLCK,
    }
}

/// Returns the file of descriptor `fd` of the caller, whose open file description must permit the
/// locks of `kind`, if any, and the range of `lock` on it.
///
/// # Errors
///
/// - [`ErrorCode::BadFile`]: The caller has no descriptor `fd`, or its description does not permit
///   the locks of `kind`.
/// - [`ErrorCode::OperationNotSupported`]: The descriptor refers to a file that has no key.
/// - [`ErrorCode::InvalidArgument`]: The origin of the range is neither `SEEK_SET` nor `SEEK_CUR`,
///   or the range starts before the start of the file.
/// - [`ErrorCode::ValueOverflow`]: The range starts or ends past the largest offset.
fn target(
    fd: c_int,
    lock: &flock,
    kind: Option<RecordKind>,
) -> Result<(FileKey, ByteRange), ErrorCode> {
    let target: RecordTarget =
        ::vfs::record_lock::lock_target(fd, kind).map_err(|error| fat32_to_error_code(&error))?;
    let origin: off_t = match c_int::from(lock.l_whence) {
        SEEK_SET => 0,
        SEEK_CUR => target.offset,
        _ => return Err(ErrorCode::InvalidArgument),
    };
    let start: off_t = origin
        .checked_add(lock.l_start)
        .ok_or(ErrorCode::ValueOverflow)?;
    Ok((target.key, ByteRange::new(start, lock.l_len)?))
}

/// Grants the requests that wait for file `key` and no longer conflict.
fn serve(locks: &mut RecordLockTable, key: FileKey) {
    while locks.grant_next(key, answer).is_some() {}
}

/// Answers the request of `waiter`, which may wait, with `outcome`: releases its tagged pull with a
/// deferred empty push, then sends the response. Returns whether its thread got the response: a
/// thread that is gone, or that terminates once its push is registered, gets none.
fn answer(waiter: FileLockWaiter, outcome: Result<(), ErrorCode>) -> bool {
    let context: ResponseContext =
        ResponseContext::new(MessageSender::new(waiter.pid, waiter.tid), waiter.request_id);
    match register_deferred_empty(context) {
        Ok(()) => send(context, &response(context, outcome)),
        // The thread holds as many unpulled deferred pushes as the kernel allows, as a client that
        // sends requests without pulling their transfers does, which must not flood the log.
        Err(error) if error.code == ErrorCode::ResourceBusy => false,
        Err(error) => {
            ::syslog::warn!("record lock waiter is gone (waiter={waiter:?}, error={error:?})");
            false
        },
    }
}

/// Returns the response to the request of `context` that carries `outcome`.
fn response(context: ResponseContext, outcome: Result<(), ErrorCode>) -> Message {
    let tid: ThreadIdentifier = context.source_tid();
    match outcome {
        Ok(()) => {
            let kind: SystemCallMessageKind = SystemCallMessageKind::RecordLockResponse;
            RecordLockResponse::build(tid, kind, false, &flock::default())
        },
        Err(code) => build_error(tid, code),
    }
}

/// Sends `response` to the thread of `context`, and returns whether the kernel delivered it.
#[cfg(not(test))]
fn send(context: ResponseContext, response: &Message) -> bool {
    match context.try_send(response) {
        Ok(()) => true,
        Err(error) => {
            ::syslog::warn!("record lock caller is gone (context={context:?}, error={error:?})");
            false
        },
    }
}

//==================================================================================================
// Tests
//==================================================================================================

#[cfg(test)]
mod tests;
