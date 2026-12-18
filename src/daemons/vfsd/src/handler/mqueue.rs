// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! POSIX message queues.
//!
//! The namespace of message queues lives in [`MessageQueueTable`]; this module serves the requests
//! of the C library on it. A send pushes its message after its request, and vfsd pulls it with a
//! bounded wait before anything else, as it does for a pipe write. A send that finds its queue full
//! and a receive that finds no message for it wait in the table, as blocking pipe operations are
//! parked, while their callers stay blocked in tagged pulls. vfsd releases the pull of a send with
//! a deferred empty push and then sends the response, as it does for a failed request, and pushes
//! the message to a receive. That push only probes the pull of the receiver: if the receiver has
//! not registered its pull yet, the message stays queued, and vfsd retries through its event loop,
//! so the event loop never blocks on a caller.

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
use ::alloc::{
    collections::BTreeSet,
    vec,
    vec::Vec,
};
use ::core::time::Duration;
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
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
    fcntl::file_status_flags::O_NONBLOCK,
    ffi::c_long,
    mqueue::{
        mq_attr,
        mqd_t,
    },
};
use ::syscall::{
    SystemCallMessageKind,
    mqueue::message::{
        MessageQueueOpenRequest,
        MessageQueueRequest,
        MessageQueueResponse,
        MessageQueueUnlinkRequest,
        queue_name,
    },
};
use ::vfs::mqueue::{
    MessageQueueTable,
    MessageQueueWaiter,
};

//==================================================================================================
// Constants
//==================================================================================================

/// Maximum time that vfsd waits for the message that follows a send, as for the data of a pipe
/// write. A request whose message does not arrive in time is dropped, and the caller submits it
/// again.
const MESSAGE_PULL_TIMEOUT: Duration = Duration::from_millis(100);

//==================================================================================================
// Structures
//==================================================================================================

/// Message queues of the system.
struct MessageQueues {
    /// Namespace of the queues.
    table: MessageQueueTable,
    /// Queues whose deliveries a pending retry resumes.
    retries: BTreeSet<u64>,
}

//==================================================================================================
// Global Variables
//==================================================================================================

/// Message queues of the system.
///
/// The event loop serves every request in one thread, so this lock is never contended. It keeps
/// the table reachable from the multipart dispatch path and from the process-management handlers.
static QUEUES: ::spin::Mutex<MessageQueues> = ::spin::Mutex::new(MessageQueues {
    table: MessageQueueTable::new(),
    retries: BTreeSet::new(),
});

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Handles a request of `mq_open()`.
pub(crate) fn handle_open(context: ResponseContext, request: MessageQueueOpenRequest) -> Message {
    let tid: ThreadIdentifier = context.source_tid();
    // A negative attribute is out of range, as zero is.
    let attributes: (usize, usize) = (
        usize::try_from(request.max_messages).unwrap_or(0),
        usize::try_from(request.message_size).unwrap_or(0),
    );
    let opened: Result<mqd_t, ErrorCode> = queue_name(&request.name)
        .map_err(|error| error.code)
        .and_then(|name| {
            let pid: ProcessIdentifier = context.source_pid();
            QUEUES
                .lock()
                .table
                .open(pid, name, request.oflag, attributes)
        });
    match opened {
        Ok(descriptor) => {
            let kind: SystemCallMessageKind = SystemCallMessageKind::MessageQueueOpenResponse;
            MessageQueueResponse::build(tid, kind, [descriptor as u32, 0, 0, 0])
        },
        Err(code) => build_error(tid, code),
    }
}

/// Handles a request of `mq_unlink()`.
pub(crate) fn handle_unlink(
    context: ResponseContext,
    request: MessageQueueUnlinkRequest,
) -> Message {
    let tid: ThreadIdentifier = context.source_tid();
    let unlinked: Result<Vec<MessageQueueWaiter>, ErrorCode> = queue_name(&request.name)
        .map_err(|error| error.code)
        .and_then(|name| QUEUES.lock().table.unlink(name));
    match unlinked {
        Ok(orphans) => {
            fail_orphans(orphans);
            let kind: SystemCallMessageKind = SystemCallMessageKind::MessageQueueUnlinkResponse;
            MessageQueueResponse::build(tid, kind, [0; 4])
        },
        Err(code) => build_error(tid, code),
    }
}

/// Handles a request on a message queue that the caller has open, and returns the response to send
/// at once, if any: a send or a receive is answered once it completes.
pub(crate) fn handle_request(
    context: ResponseContext,
    kind: SystemCallMessageKind,
    request: MessageQueueRequest,
) -> Option<Message> {
    let pid: ProcessIdentifier = context.source_pid();
    let tid: ThreadIdentifier = context.source_tid();
    let descriptor: mqd_t = request.descriptor();
    let waiter: MessageQueueWaiter = MessageQueueWaiter {
        pid,
        tid,
        request_id: context.request_id(),
    };
    let answer: Result<(SystemCallMessageKind, [u32; 4]), ErrorCode> = match kind {
        SystemCallMessageKind::MessageQueueSendRequest => {
            send(waiter, &request);
            return None;
        },
        SystemCallMessageKind::MessageQueueReceiveRequest => {
            let length: usize = request.length() as usize;
            let received: Result<u64, ErrorCode> =
                QUEUES.lock().table.receive(pid, descriptor, length, waiter);
            match received {
                Ok(queue) => serve(queue),
                Err(code) => fail(waiter, code),
            }
            return None;
        },
        SystemCallMessageKind::MessageQueueCloseRequest => {
            let closed: Result<Vec<MessageQueueWaiter>, ErrorCode> =
                QUEUES.lock().table.close(pid, descriptor);
            closed.map(|orphans| {
                fail_orphans(orphans);
                (SystemCallMessageKind::MessageQueueCloseResponse, [0; 4])
            })
        },
        SystemCallMessageKind::MessageQueueGetAttrRequest
        | SystemCallMessageKind::MessageQueueSetAttrRequest => {
            // `mq_setattr()` sets only `O_NONBLOCK`, and answers with the attributes before.
            let (nonblock, kind): (Option<bool>, SystemCallMessageKind) =
                if kind == SystemCallMessageKind::MessageQueueSetAttrRequest {
                    let nonblock: bool = (request.flags() & O_NONBLOCK) != 0;
                    (Some(nonblock), SystemCallMessageKind::MessageQueueSetAttrResponse)
                } else {
                    (None, SystemCallMessageKind::MessageQueueGetAttrResponse)
                };
            let attributes: Result<mq_attr, ErrorCode> =
                QUEUES.lock().table.attributes(pid, descriptor, nonblock);
            // The attributes are not negative.
            attributes.map(|attributes| {
                let values: [c_long; 4] = [
                    attributes.mq_flags,
                    attributes.mq_maxmsg,
                    attributes.mq_msgsize,
                    attributes.mq_curmsgs,
                ];
                (kind, values.map(|value| value as u32))
            })
        },
        SystemCallMessageKind::MessageQueueCancelRequest => {
            let target: MessageQueueWaiter = MessageQueueWaiter {
                pid,
                tid,
                request_id: request.target(),
            };
            // A withdrawn receive had no queued message reserved for it, so it held up no delivery.
            let cancelled: bool = QUEUES.lock().table.cancel(target);
            let values: [u32; 4] = [u32::from(cancelled), 0, 0, 0];
            Ok((SystemCallMessageKind::MessageQueueCancelResponse, values))
        },
        SystemCallMessageKind::MessageQueueRetry if pid == ProcessIdentifier::VFSD => {
            QUEUES.lock().retries.remove(&request.queue());
            serve(request.queue());
            return None;
        },
        SystemCallMessageKind::MessageQueueRetry => Err(ErrorCode::PermissionDenied),
        _ => Err(ErrorCode::InvalidMessage),
    };
    Some(match answer {
        Ok((kind, values)) => MessageQueueResponse::build(tid, kind, values),
        Err(code) => build_error(tid, code),
    })
}

/// Gives a forked child the message queue descriptors of its parent.
pub(crate) fn fork(parent: ProcessIdentifier, child: ProcessIdentifier) {
    QUEUES.lock().table.fork(parent, child);
}

/// Closes the message queue descriptors of a process that replaces its image or exits, and drops
/// the waiting requests of its threads.
pub(crate) fn release_process(pid: ProcessIdentifier) {
    let orphans: Vec<MessageQueueWaiter> = QUEUES.lock().table.release_process(pid);
    fail_orphans(orphans);
}

/// Drops the waiting sends and receives of thread `tid` of process `pid`, which terminated.
pub(crate) fn purge_tid(pid: ProcessIdentifier, tid: ThreadIdentifier) {
    QUEUES.lock().table.purge_tid(pid, tid);
}

/// Pulls the message of a send, and queues it or keeps the send waiting for room.
fn send(waiter: MessageQueueWaiter, request: &MessageQueueRequest) {
    let length: usize = request.length() as usize;
    // Take the message before anything else, which releases the push of the caller: all of it if
    // the queue can hold it, or a byte otherwise. Nothing follows an empty message.
    let size: Option<usize> = QUEUES
        .lock()
        .table
        .message_size(waiter.pid, request.descriptor());
    let wanted: usize = match size {
        Some(size) if length <= size => length,
        _ => length.min(1),
    };
    let mut data: Vec<u8> = vec![0; wanted];
    if wanted > 0 {
        let pulled: Result<usize, Error> = ::sys::kcall::ipc::__kcall_pull_tagged_timed(
            waiter.pid,
            waiter.tid,
            &mut data,
            waiter.request_id,
            Some(MESSAGE_PULL_TIMEOUT),
        );
        match pulled {
            Ok(count) => data.truncate(count),
            // The caller gave up its push or never registered it, and does not wait for a response.
            Err(error) => {
                ::syslog::warn!("mq_send(): dropped request (waiter={waiter:?}, error={error:?})");
                return;
            },
        }
    }

    let priority: u32 = request.priority();
    let sent: Result<Option<u64>, ErrorCode> =
        QUEUES
            .lock()
            .table
            .send(waiter.pid, request.descriptor(), length, priority, data, waiter);
    match sent {
        Ok(Some(queue)) => {
            complete_send(waiter);
            serve(queue);
        },
        Ok(None) => {},
        Err(code) => fail(waiter, code),
    }
}

/// Completes the sends that wait for room in queue `queue` while it has room, and hands its
/// messages to the receives that wait for them.
fn serve(queue: u64) {
    let mut queues: ::spin::MutexGuard<'_, MessageQueues> = QUEUES.lock();
    // Position of the next receive to try: a receive that is not ready yet holds up no other.
    let mut position: usize = 0;
    loop {
        if let Some(sender) = queues.table.next_sender(queue) {
            let admitted: bool = complete_send(sender);
            queues.table.admit_sender(queue, admitted);
            continue;
        }
        let Some((receiver, priority, data)) = queues.table.next_delivery(queue, position) else {
            if position > 0 {
                schedule_retry(&mut queues, queue);
            }
            return;
        };
        // A message never exceeds `MQ_MSGSIZE_MAX` bytes.
        let length: u32 = data.len() as u32;
        let pushed: Result<(), Error> = ::sys::kcall::ipc::__kcall_push_tagged_timed(
            receiver.pid,
            receiver.tid,
            data,
            receiver.request_id,
            Some(Duration::ZERO),
        );
        match pushed {
            Ok(()) => {
                queues.table.pop_receiver(queue, position, true);
                let kind: SystemCallMessageKind =
                    SystemCallMessageKind::MessageQueueReceiveResponse;
                let response: Message =
                    MessageQueueResponse::build(receiver.tid, kind, [length, priority, 0, 0]);
                context(receiver).send(&response);
            },
            // The receiver has not registered its pull yet, or a signal ended it and the receiver
            // will cancel the receive.
            Err(error) if error.code == ErrorCode::OperationTimedOut => position += 1,
            // The receive fails, if its thread still exists, and its message stays queued.
            Err(error) => {
                ::syslog::warn!("failed to deliver a message (waiter={receiver:?}, {error:?})");
                queues.table.pop_receiver(queue, position, false);
                fail(receiver, error.code);
            },
        }
    }
}

/// Resumes the deliveries of queue `queue` through the event loop, once the receives that were not
/// ready had a chance to register their pulls.
fn schedule_retry(queues: &mut MessageQueues, queue: u64) {
    if !queues.retries.insert(queue) {
        return;
    }
    if let Err(error) = ::sys::kcall::sched::__kcall_sched_yield() {
        ::syslog::warn!("message queue: failed to yield before a retry (error={error:?})");
    }
    let kind: SystemCallMessageKind = SystemCallMessageKind::MessageQueueRetry;
    let scheduled: Result<(), Error> = ::sys::kcall::pm::__kcall_gettid().and_then(|tid| {
        ::sys::kcall::ipc::__kcall_send(&MessageQueueRequest::targeting(queue).build(tid, kind))
    });
    if let Err(error) = scheduled {
        queues.retries.remove(&queue);
        ::syslog::error!("message queue: failed to schedule a retry (error={error:?})");
    }
}

/// Releases the pull of a send whose message was queued and answers it, and returns whether its
/// thread still exists.
fn complete_send(waiter: MessageQueueWaiter) -> bool {
    let context: ResponseContext = context(waiter);
    if let Err(error) = register_deferred_empty(context) {
        ::syslog::warn!("message queue waiter is gone (waiter={waiter:?}, error={error:?})");
        return false;
    }
    let kind: SystemCallMessageKind = SystemCallMessageKind::MessageQueueSendResponse;
    context.send(&MessageQueueResponse::build(waiter.tid, kind, [0; 4]));
    true
}

/// Fails the send or the receive of `waiter` with `code`.
fn fail(waiter: MessageQueueWaiter, code: ErrorCode) {
    let context: ResponseContext = context(waiter);
    match register_deferred_empty(context) {
        Ok(()) => context.send(&build_error(waiter.tid, code)),
        // The thread holds as many unpulled deferred pushes as the kernel allows, as a client that
        // sends requests without pulling their transfers does, which must not flood the log.
        Err(error) if error.code == ErrorCode::ResourceBusy => {},
        Err(error) => {
            ::syslog::warn!("message queue waiter is gone (waiter={waiter:?}, error={error:?})")
        },
    }
}

/// Fails the requests that waited for a queue that was destroyed.
fn fail_orphans(orphans: Vec<MessageQueueWaiter>) {
    for waiter in orphans {
        fail(waiter, ErrorCode::BadFile);
    }
}

/// Returns the routing metadata of the response to a waiting request.
fn context(waiter: MessageQueueWaiter) -> ResponseContext {
    ResponseContext::new(MessageSender::new(waiter.pid, waiter.tid), waiter.request_id)
}
