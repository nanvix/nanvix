// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Namespace of POSIX message queues.
//!
//! The VFS daemon keeps every message queue here: its messages, the requests that wait for it, and
//! its open descriptions. Each `mq_open()` creates an open message queue description, which holds
//! the access mode and `O_NONBLOCK`, and gives the process a descriptor for it, by which the process
//! names the queue, so the C library keeps no table of its own. `fork()` gives the child the
//! descriptors of its parent, which refer to the same descriptions, while `exec()` and process exit
//! close the descriptors of the process. A queue lives until its name is unlinked and no description
//! refers to it: the processes that have it open keep using it after `mq_unlink()`.
//!
//! A queue holds at most its maximum number of messages, and hands out the oldest message of the
//! highest priority first. A send that finds the queue full waits for room, and a receive waits for
//! a message, both in arrival order. The daemon completes them through
//! [`MessageQueueTable::admit_sender()`] and [`MessageQueueTable::pop_receiver()`] once it reached
//! their threads.

//==================================================================================================
// Imports
//==================================================================================================

use crate::parking;
use ::alloc::{
    collections::{
        BTreeMap,
        VecDeque,
    },
    string::{
        String,
        ToString,
    },
    vec::Vec,
};
use ::sys::{
    error::ErrorCode,
    ipc::RequestIdentifier,
    pm::{
        ProcessIdentifier,
        ThreadIdentifier,
    },
};
use ::sysapi::{
    fcntl::{
        file_access_mode::{
            O_ACCMODE,
            O_RDONLY,
            O_RDWR,
            O_WRONLY,
        },
        file_creation_flags::{
            O_CREAT,
            O_EXCL,
        },
        file_status_flags::O_NONBLOCK,
    },
    ffi::{
        c_int,
        c_long,
    },
    limits::{
        MQ_OPEN_MAX,
        MQ_PRIO_MAX,
    },
    mqueue::{
        mq_attr,
        mqd_t,
        MQ_MAXMSG_MAX,
        MQ_MSGSIZE_MAX,
    },
};

//==================================================================================================
// Constants
//==================================================================================================

/// Maximum number of message queues, including the unlinked ones that are still open.
pub const MESSAGE_QUEUES_MAX: usize = 256;

/// Number of bytes that the messages of all queues may take. Each queue reserves room for its
/// maximum number of messages of the maximum size.
pub const MESSAGE_QUEUE_BYTES_MAX: usize = 1024 * 1024;

//==================================================================================================
// Structures
//==================================================================================================

/// Thread whose `mq_send()` or `mq_receive()` waits for a message queue.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MessageQueueWaiter {
    /// Process of the thread.
    pub pid: ProcessIdentifier,
    /// Waiting thread.
    pub tid: ThreadIdentifier,
    /// Identifier of the waiting request.
    pub request_id: RequestIdentifier,
}

/// Message of a send that waits for room.
struct PendingMessage {
    /// Thread that sends the message.
    sender: MessageQueueWaiter,
    /// Priority of the message.
    priority: u32,
    /// Contents of the message.
    data: Vec<u8>,
}

/// Message queue.
struct MessageQueue {
    /// Whether the name of the queue is linked.
    linked: bool,
    /// Maximum number of messages.
    max_messages: usize,
    /// Maximum size of a message, in bytes.
    message_size: usize,
    /// Messages by priority, oldest first.
    messages: BTreeMap<u32, VecDeque<Vec<u8>>>,
    /// Number of messages.
    count: usize,
    /// Number of open descriptions that refer to the queue.
    descriptions: usize,
    /// Receives that wait for a message, in arrival order.
    receivers: VecDeque<MessageQueueWaiter>,
    /// Sends that wait for room, in arrival order.
    senders: VecDeque<PendingMessage>,
}

/// Open message queue description.
struct Description {
    /// Queue that the description refers to.
    queue: u64,
    /// Access mode and `O_NONBLOCK`.
    flags: c_int,
    /// Number of descriptors that refer to the description.
    references: usize,
}

/// Namespace of message queues.
#[derive(Default)]
pub struct MessageQueueTable {
    /// Queues whose names are linked.
    names: BTreeMap<String, u64>,
    /// Queues, by identifier.
    queues: BTreeMap<u64, MessageQueue>,
    /// Open descriptions, by identifier.
    descriptions: BTreeMap<u64, Description>,
    /// Descriptions that each process has open, by descriptor.
    processes: BTreeMap<ProcessIdentifier, BTreeMap<mqd_t, u64>>,
    /// Identifier of the next queue or description, which is never reused.
    next_id: u64,
    /// Number of bytes that the queues reserve.
    reserved: usize,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl MessageQueue {
    /// Returns whether the queue has room for a message.
    fn has_room(&self) -> bool {
        self.count < self.max_messages
    }

    /// Queues `data` with priority `priority`, after the messages of the same priority.
    fn push(&mut self, priority: u32, data: Vec<u8>) {
        self.messages.entry(priority).or_default().push_back(data);
        self.count += 1;
    }

    /// Returns the oldest message of the highest priority, with its priority.
    fn front(&self) -> Option<(u32, &[u8])> {
        let (priority, messages): (&u32, &VecDeque<Vec<u8>>) = self.messages.iter().next_back()?;
        Some((*priority, messages.front()?.as_slice()))
    }

    /// Removes the oldest message of the highest priority.
    fn pop(&mut self) {
        if let Some(mut entry) = self.messages.last_entry() {
            entry.get_mut().pop_front();
            if entry.get().is_empty() {
                entry.remove();
            }
            self.count -= 1;
        }
    }
}

impl MessageQueueTable {
    /// Creates an empty namespace.
    pub const fn new() -> Self {
        Self {
            names: BTreeMap::new(),
            queues: BTreeMap::new(),
            descriptions: BTreeMap::new(),
            processes: BTreeMap::new(),
            next_id: 0,
            reserved: 0,
        }
    }

    /// Opens the queue `name` (without its leading slashes) for `pid` with the access mode and the
    /// `O_NONBLOCK` flag of `oflag`, creating it with `attributes`, its maximum number of messages
    /// and their maximum size, if `oflag` has `O_CREAT`.
    ///
    /// Returns the descriptor of the new open description in the process.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::InvalidArgument`]: The access mode is invalid, or the queue is created with
    ///   attributes out of range.
    /// - [`ErrorCode::EntryExists`]: `oflag` has `O_CREAT` and `O_EXCL`, and the queue exists.
    /// - [`ErrorCode::NoSuchEntry`]: `oflag` lacks `O_CREAT`, and the queue does not exist.
    /// - [`ErrorCode::TooManyOpenFiles`]: The process has `MQ_OPEN_MAX` descriptors.
    /// - [`ErrorCode::NoSpaceOnDevice`]: There are too many queues, or too little space for the
    ///   messages, to create the queue.
    pub fn open(
        &mut self,
        pid: ProcessIdentifier,
        name: &str,
        oflag: c_int,
        attributes: (usize, usize),
    ) -> Result<mqd_t, ErrorCode> {
        let access: c_int = oflag & O_ACCMODE;
        if access != O_RDONLY && access != O_WRONLY && access != O_RDWR {
            return Err(ErrorCode::InvalidArgument);
        }
        let existing: Option<u64> = self.names.get(name).copied();
        let create: bool = (oflag & O_CREAT) != 0;
        match existing {
            Some(_) if create && (oflag & O_EXCL) != 0 => return Err(ErrorCode::EntryExists),
            None if !create => return Err(ErrorCode::NoSuchEntry),
            _ => {},
        }
        let opened: Option<&BTreeMap<mqd_t, u64>> = self.processes.get(&pid);
        let descriptor: mqd_t = (0..MQ_OPEN_MAX as mqd_t)
            .find(|descriptor| opened.is_none_or(|opened| !opened.contains_key(descriptor)))
            .ok_or(ErrorCode::TooManyOpenFiles)?;

        let queue: u64 = match existing {
            Some(queue) => queue,
            None => self.create(name, attributes)?,
        };
        let id: u64 = self.allocate_id();
        let description: Description = Description {
            queue,
            flags: oflag & (O_ACCMODE | O_NONBLOCK),
            references: 1,
        };
        self.descriptions.insert(id, description);
        if let Some(queue) = self.queues.get_mut(&queue) {
            queue.descriptions += 1;
        }
        self.processes
            .entry(pid)
            .or_default()
            .insert(descriptor, id);
        Ok(descriptor)
    }

    /// Closes the descriptor `descriptor` of `pid`.
    ///
    /// Returns the threads that still waited for the queue if this destroyed it.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::BadFile`]: The process has no descriptor `descriptor`.
    pub fn close(
        &mut self,
        pid: ProcessIdentifier,
        descriptor: mqd_t,
    ) -> Result<Vec<MessageQueueWaiter>, ErrorCode> {
        let opened: &mut BTreeMap<mqd_t, u64> =
            self.processes.get_mut(&pid).ok_or(ErrorCode::BadFile)?;
        let id: u64 = opened.remove(&descriptor).ok_or(ErrorCode::BadFile)?;
        if opened.is_empty() {
            self.processes.remove(&pid);
        }
        let mut orphans: Vec<MessageQueueWaiter> = Vec::new();
        self.release(id, &mut orphans);
        Ok(orphans)
    }

    /// Removes the name `name` (without its leading slashes). The queue is destroyed once no
    /// description refers to it, and the threads that still wait for it then are returned.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::NoSuchEntry`]: No queue has this name.
    pub fn unlink(&mut self, name: &str) -> Result<Vec<MessageQueueWaiter>, ErrorCode> {
        let id: u64 = self.names.remove(name).ok_or(ErrorCode::NoSuchEntry)?;
        let mut orphans: Vec<MessageQueueWaiter> = Vec::new();
        if let Some(queue) = self.queues.get_mut(&id) {
            queue.linked = false;
            if queue.descriptions == 0 {
                self.destroy(id, &mut orphans);
            }
        }
        Ok(orphans)
    }

    /// Returns the attributes of the queue that `pid` has open at `descriptor`, with the flags of
    /// the description, and then sets the `O_NONBLOCK` flag of the description to `nonblock`, if
    /// any.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::BadFile`]: The process has no descriptor `descriptor`.
    pub fn attributes(
        &mut self,
        pid: ProcessIdentifier,
        descriptor: mqd_t,
        nonblock: Option<bool>,
    ) -> Result<mq_attr, ErrorCode> {
        let id: u64 = self.lookup(pid, descriptor)?;
        let description: &mut Description =
            self.descriptions.get_mut(&id).ok_or(ErrorCode::BadFile)?;
        let flags: c_int = description.flags & O_NONBLOCK;
        if let Some(nonblock) = nonblock {
            description.flags &= !O_NONBLOCK;
            if nonblock {
                description.flags |= O_NONBLOCK;
            }
        }
        let queue: &MessageQueue = self
            .queues
            .get(&description.queue)
            .ok_or(ErrorCode::BadFile)?;
        // The attributes are bounded by `MQ_MAXMSG_MAX` and `MQ_MSGSIZE_MAX`.
        Ok(mq_attr {
            mq_flags: c_long::from(flags),
            mq_maxmsg: queue.max_messages as c_long,
            mq_msgsize: queue.message_size as c_long,
            mq_curmsgs: queue.count as c_long,
        })
    }

    /// Returns the maximum size of the messages of the queue that `pid` has open for writing at
    /// `descriptor`, if any.
    pub fn message_size(&self, pid: ProcessIdentifier, descriptor: mqd_t) -> Option<usize> {
        let (id, _): (u64, c_int) = self.queue_for(pid, descriptor, O_RDONLY).ok()?;
        Some(self.queues.get(&id)?.message_size)
    }

    /// Sends `data`, the message of `length` bytes and priority `priority` of `sender`, on the queue
    /// that `pid` has open at `descriptor`.
    ///
    /// Returns the queue if the message was queued, or `None` if the sender waits for room.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::BadFile`]: The process has no descriptor `descriptor` open for writing.
    /// - [`ErrorCode::MessageTooLong`]: `length` exceeds the maximum size of the messages.
    /// - [`ErrorCode::InvalidArgument`]: `priority` is not below `MQ_PRIO_MAX`.
    /// - [`ErrorCode::TryAgain`]: The queue is full, and the description has `O_NONBLOCK`.
    /// - [`ErrorCode::OutOfMemory`]: The send would wait, but as many sends wait as the queue holds
    ///   messages, so that their messages take at most the room that the queue reserves.
    /// - [`ErrorCode::ResourceBusy`]: The send would wait, but the queues hold a request of the
    ///   thread of `sender` with its identifier, or as many requests of the thread as they may (see
    ///   [`parking::admit()`]).
    pub fn send(
        &mut self,
        pid: ProcessIdentifier,
        descriptor: mqd_t,
        length: usize,
        priority: u32,
        data: Vec<u8>,
        sender: MessageQueueWaiter,
    ) -> Result<Option<u64>, ErrorCode> {
        let (id, flags): (u64, c_int) = self.queue_for(pid, descriptor, O_RDONLY)?;
        let queue: &mut MessageQueue = self.queues.get_mut(&id).ok_or(ErrorCode::BadFile)?;
        if length > queue.message_size {
            return Err(ErrorCode::MessageTooLong);
        }
        if priority >= MQ_PRIO_MAX as u32 {
            return Err(ErrorCode::InvalidArgument);
        }
        if queue.has_room() && queue.senders.is_empty() {
            queue.push(priority, data);
            return Ok(Some(id));
        }
        if (flags & O_NONBLOCK) != 0 {
            return Err(ErrorCode::TryAgain);
        }
        if queue.senders.len() >= queue.max_messages {
            return Err(ErrorCode::OutOfMemory);
        }
        self.admit(sender)?;
        let queue: &mut MessageQueue = self.queues.get_mut(&id).ok_or(ErrorCode::BadFile)?;
        queue.senders.push_back(PendingMessage {
            sender,
            priority,
            data,
        });
        Ok(None)
    }

    /// Queues `receiver`, whose buffer holds `length` bytes, for a message of the queue that `pid`
    /// has open at `descriptor`, and returns the queue.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::BadFile`]: The process has no descriptor `descriptor` open for reading.
    /// - [`ErrorCode::MessageTooLong`]: `length` is less than the maximum size of the messages.
    /// - [`ErrorCode::TryAgain`]: The description has `O_NONBLOCK`, and the receives that already
    ///   wait take every message of the queue.
    /// - [`ErrorCode::ResourceBusy`]: The queues hold a request of the thread of `receiver` with
    ///   its identifier, or as many requests of the thread as they may (see [`parking::admit()`]).
    pub fn receive(
        &mut self,
        pid: ProcessIdentifier,
        descriptor: mqd_t,
        length: usize,
        receiver: MessageQueueWaiter,
    ) -> Result<u64, ErrorCode> {
        let (id, flags): (u64, c_int) = self.queue_for(pid, descriptor, O_WRONLY)?;
        let queue: &MessageQueue = self.queues.get(&id).ok_or(ErrorCode::BadFile)?;
        if length < queue.message_size {
            return Err(ErrorCode::MessageTooLong);
        }
        if (flags & O_NONBLOCK) != 0 && queue.count <= queue.receivers.len() {
            return Err(ErrorCode::TryAgain);
        }
        self.admit(receiver)?;
        let queue: &mut MessageQueue = self.queues.get_mut(&id).ok_or(ErrorCode::BadFile)?;
        queue.receivers.push_back(receiver);
        Ok(id)
    }

    /// Returns the first send that waits for room in queue `queue`, if the queue has room.
    pub fn next_sender(&self, queue: u64) -> Option<MessageQueueWaiter> {
        let queue: &MessageQueue = self.queues.get(&queue)?;
        queue
            .senders
            .front()
            .filter(|_| queue.has_room())
            .map(|pending| pending.sender)
    }

    /// Removes the first send that waits for room in queue `queue`, and queues its message if
    /// `admit`.
    pub fn admit_sender(&mut self, queue: u64, admit: bool) {
        if let Some(queue) = self.queues.get_mut(&queue) {
            if let Some(pending) = queue.senders.pop_front().filter(|_| admit) {
                queue.push(pending.priority, pending.data);
            }
        }
    }

    /// Returns the receive at position `n` among those that wait in queue `queue`, and the message
    /// that it gets with its priority, if a queued message is reserved for that receive, as it comes
    /// before as many receives as the queue has messages. The first of these receives to be ready
    /// takes the next message, so that a receive that is not ready holds up none of the others.
    pub fn next_delivery(&self, queue: u64, n: usize) -> Option<(MessageQueueWaiter, u32, &[u8])> {
        let queue: &MessageQueue = self.queues.get(&queue)?;
        let receiver: MessageQueueWaiter = *queue.receivers.get(n).filter(|_| n < queue.count)?;
        let (priority, data): (u32, &[u8]) = queue.front()?;
        Some((receiver, priority, data))
    }

    /// Removes the receive at position `n` among those that wait in queue `queue`, and the message
    /// that it got if `delivered`.
    pub fn pop_receiver(&mut self, queue: u64, n: usize, delivered: bool) {
        if let Some(queue) = self.queues.get_mut(&queue) {
            queue.receivers.remove(n);
            if delivered {
                queue.pop();
            }
        }
    }

    /// Withdraws the waiting send or receive of `waiter`, discarding the message of a send, and
    /// returns whether it still waited. A receive that a queued message is reserved for, as it
    /// comes before as many receives as the queue has messages, is not withdrawn: it moves to the
    /// front of the receives instead, so that it takes the next delivery as soon as its thread is
    /// ready, whatever the receives before it do.
    pub fn cancel(&mut self, waiter: MessageQueueWaiter) -> bool {
        for queue in self.queues.values_mut() {
            if let Some(position) = queue
                .receivers
                .iter()
                .position(|receiver| *receiver == waiter)
            {
                queue.receivers.remove(position);
                if position < queue.count {
                    queue.receivers.push_front(waiter);
                    return false;
                }
                return true;
            }
            let senders: usize = queue.senders.len();
            queue.senders.retain(|pending| pending.sender != waiter);
            if queue.senders.len() != senders {
                return true;
            }
        }
        false
    }

    /// Gives `child` the descriptors of its parent `parent`, which refer to the same descriptions.
    pub fn fork(&mut self, parent: ProcessIdentifier, child: ProcessIdentifier) {
        let Some(inherited) = self.processes.get(&parent).cloned() else {
            return;
        };
        let opened: &mut BTreeMap<mqd_t, u64> = self.processes.entry(child).or_default();
        for (descriptor, id) in inherited {
            if opened.contains_key(&descriptor) {
                continue;
            }
            opened.insert(descriptor, id);
            if let Some(description) = self.descriptions.get_mut(&id) {
                description.references += 1;
            }
        }
    }

    /// Closes the descriptors of `pid` and drops the waiting requests of its threads, as `exec()`
    /// and process exit require. Returns the threads that still waited for a destroyed queue.
    pub fn release_process(&mut self, pid: ProcessIdentifier) -> Vec<MessageQueueWaiter> {
        self.drop_waits(|waiter| waiter.pid == pid);
        let opened: BTreeMap<mqd_t, u64> = self.processes.remove(&pid).unwrap_or_default();
        let mut orphans: Vec<MessageQueueWaiter> = Vec::new();
        for id in opened.into_values() {
            self.release(id, &mut orphans);
        }
        orphans
    }

    /// Drops the waiting sends and receives of thread `tid` of `pid`, which terminated while its
    /// siblings keep running, so the descriptors of the process stay open.
    pub fn purge_tid(&mut self, pid: ProcessIdentifier, tid: ThreadIdentifier) {
        self.drop_waits(|waiter| waiter.pid == pid && waiter.tid == tid);
    }

    /// Drops the waiting sends and receives of the threads that `dropped` selects, and the messages
    /// of the sends.
    fn drop_waits(&mut self, dropped: impl Fn(&MessageQueueWaiter) -> bool) {
        for queue in self.queues.values_mut() {
            queue.receivers.retain(|receiver| !dropped(receiver));
            queue.senders.retain(|pending| !dropped(&pending.sender));
        }
    }

    /// Checks whether `waiter` may wait (see [`parking::admit()`]): the sends and the receives of
    /// its thread that wait for any queue count alike.
    fn admit(&self, waiter: MessageQueueWaiter) -> Result<(), ErrorCode> {
        parking::admit(
            self.queues
                .values()
                .flat_map(|queue| {
                    queue
                        .receivers
                        .iter()
                        .chain(queue.senders.iter().map(|pending| &pending.sender))
                })
                .map(|queued| (queued.pid, queued.tid, queued.request_id)),
            waiter.pid,
            waiter.tid,
            waiter.request_id,
        )
    }

    /// Returns the description that `pid` has open at `descriptor`.
    fn lookup(&self, pid: ProcessIdentifier, descriptor: mqd_t) -> Result<u64, ErrorCode> {
        self.processes
            .get(&pid)
            .and_then(|opened| opened.get(&descriptor))
            .copied()
            .ok_or(ErrorCode::BadFile)
    }

    /// Returns the queue that `pid` has open at `descriptor`, with the flags of the description,
    /// unless the description has the access mode `excluded`.
    fn queue_for(
        &self,
        pid: ProcessIdentifier,
        descriptor: mqd_t,
        excluded: c_int,
    ) -> Result<(u64, c_int), ErrorCode> {
        let id: u64 = self.lookup(pid, descriptor)?;
        let description: &Description = self.descriptions.get(&id).ok_or(ErrorCode::BadFile)?;
        if (description.flags & O_ACCMODE) == excluded {
            return Err(ErrorCode::BadFile);
        }
        Ok((description.queue, description.flags))
    }

    /// Creates the queue `name` with `attributes`, its maximum number of messages and their maximum
    /// size, and returns it.
    fn create(&mut self, name: &str, attributes: (usize, usize)) -> Result<u64, ErrorCode> {
        let (max_messages, message_size): (usize, usize) = attributes;
        if !(1..=MQ_MAXMSG_MAX).contains(&max_messages)
            || !(1..=MQ_MSGSIZE_MAX).contains(&message_size)
        {
            return Err(ErrorCode::InvalidArgument);
        }
        let bytes: usize = max_messages * message_size;
        if self.queues.len() >= MESSAGE_QUEUES_MAX
            || self.reserved + bytes > MESSAGE_QUEUE_BYTES_MAX
        {
            return Err(ErrorCode::NoSpaceOnDevice);
        }
        self.reserved += bytes;
        let id: u64 = self.allocate_id();
        self.names.insert(name.to_string(), id);
        let queue: MessageQueue = MessageQueue {
            linked: true,
            max_messages,
            message_size,
            messages: BTreeMap::new(),
            count: 0,
            descriptions: 0,
            receivers: VecDeque::new(),
            senders: VecDeque::new(),
        };
        self.queues.insert(id, queue);
        Ok(id)
    }

    /// Drops a reference to description `id`. The last one destroys the description, and the queue
    /// with it if the queue is unlinked and no other description refers to it.
    fn release(&mut self, id: u64, orphans: &mut Vec<MessageQueueWaiter>) {
        let Some(description) = self.descriptions.get_mut(&id) else {
            return;
        };
        description.references -= 1;
        if description.references > 0 {
            return;
        }
        let queue_id: u64 = description.queue;
        self.descriptions.remove(&id);
        if let Some(queue) = self.queues.get_mut(&queue_id) {
            queue.descriptions -= 1;
            if queue.descriptions == 0 && !queue.linked {
                self.destroy(queue_id, orphans);
            }
        }
    }

    /// Destroys queue `id`, collecting the threads that still wait for it.
    fn destroy(&mut self, id: u64, orphans: &mut Vec<MessageQueueWaiter>) {
        if let Some(queue) = self.queues.remove(&id) {
            self.reserved -= queue.max_messages * queue.message_size;
            orphans.extend(queue.receivers);
            orphans.extend(queue.senders.into_iter().map(|pending| pending.sender));
        }
    }

    /// Returns a new identifier.
    fn allocate_id(&mut self) -> u64 {
        let id: u64 = self.next_id;
        self.next_id += 1;
        id
    }
}

//==================================================================================================
// Tests
//==================================================================================================

#[cfg(test)]
mod tests;
