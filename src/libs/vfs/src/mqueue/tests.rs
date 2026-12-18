// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;

/// Attributes of the queues that the tests create: four messages of eight bytes.
const ATTRIBUTES: (usize, usize) = (4, 8);

/// Returns the process that the tests use by default.
fn pid() -> ProcessIdentifier {
    ProcessIdentifier::from(10)
}

/// Returns another process.
fn other_pid() -> ProcessIdentifier {
    ProcessIdentifier::from(11)
}

/// Returns a request of thread `tid` of `pid`.
fn waiter(pid: ProcessIdentifier, tid: i32) -> MessageQueueWaiter {
    MessageQueueWaiter {
        pid,
        tid: ThreadIdentifier::from(tid),
        request_id: RequestIdentifier::from_raw(1),
    }
}

/// Returns the request `request_id` of thread `tid` of the default process.
fn request(tid: i32, request_id: u32) -> MessageQueueWaiter {
    MessageQueueWaiter {
        request_id: RequestIdentifier::from_raw(request_id),
        ..waiter(pid(), tid)
    }
}

/// Returns a namespace in which the default process created `queue` and opened it at descriptor 0
/// with `oflag`.
fn table_with(oflag: c_int) -> MessageQueueTable {
    let mut table: MessageQueueTable = MessageQueueTable::new();
    let opened: Result<mqd_t, ErrorCode> =
        table.open(pid(), "queue", O_CREAT | O_EXCL | oflag, ATTRIBUTES);
    assert_eq!(opened, Ok(0), "create");
    table
}

/// Sends `data` with `priority` on descriptor 0 of the default process.
fn send(table: &mut MessageQueueTable, priority: u32, data: &[u8]) -> Result<bool, ErrorCode> {
    let sender: MessageQueueWaiter = waiter(pid(), 20);
    table
        .send(pid(), 0, data.len(), priority, data.to_vec(), sender)
        .map(|queued| queued.is_some())
}

/// Receives a message on descriptor 0 of the default process, as the daemon does if it can, and
/// returns it with its priority, or `None` if the receive waits.
fn receive(table: &mut MessageQueueTable) -> Result<Option<(u32, Vec<u8>)>, ErrorCode> {
    let receiver: MessageQueueWaiter = waiter(pid(), 21);
    let queue: u64 = table.receive(pid(), 0, ATTRIBUTES.1, receiver)?;
    let delivery: Option<(u32, Vec<u8>)> = table.next_delivery(queue, 0).map(
        |(waiting, priority, data): (MessageQueueWaiter, u32, &[u8])| {
            assert_eq!(waiting, receiver, "first receiver");
            (priority, data.to_vec())
        },
    );
    if delivery.is_some() {
        table.pop_receiver(queue, 0, true);
    }
    Ok(delivery)
}

#[test]
fn open_checks_flags_names_and_attributes() {
    let mut table: MessageQueueTable = MessageQueueTable::new();
    assert_eq!(table.open(pid(), "queue", O_RDWR, ATTRIBUTES), Err(ErrorCode::NoSuchEntry));
    let invalid: [(c_int, (usize, usize)); 5] = [
        (O_ACCMODE, ATTRIBUTES),
        (O_RDWR, (0, 8)),
        (O_RDWR, (4, 0)),
        (O_RDWR, (MQ_MAXMSG_MAX + 1, 8)),
        (O_RDWR, (4, MQ_MSGSIZE_MAX + 1)),
    ];
    for (oflag, attributes) in invalid {
        let opened: Result<mqd_t, ErrorCode> =
            table.open(pid(), "queue", O_CREAT | oflag, attributes);
        assert_eq!(opened, Err(ErrorCode::InvalidArgument), "{oflag:#x} {attributes:?}");
    }
    table = table_with(O_RDWR);
    let opened: Result<mqd_t, ErrorCode> =
        table.open(pid(), "queue", O_CREAT | O_EXCL | O_RDWR, ATTRIBUTES);
    assert_eq!(opened, Err(ErrorCode::EntryExists));
    assert_eq!(table.open(pid(), "queue", O_CREAT | O_RDONLY, (0, 0)), Ok(1), "existing queue");
    assert_eq!(table.open(other_pid(), "queue", O_WRONLY, ATTRIBUTES), Ok(0), "other process");
    let queue: &MessageQueue = &table.queues[&table.names["queue"]];
    assert_eq!((queue.max_messages, queue.message_size), ATTRIBUTES, "attributes are kept");
}

#[test]
fn descriptors_are_limited_per_process() {
    let mut table: MessageQueueTable = table_with(O_RDWR);
    for descriptor in 1..MQ_OPEN_MAX as mqd_t {
        assert_eq!(table.open(pid(), "queue", O_RDWR, ATTRIBUTES), Ok(descriptor));
    }
    let opened: Result<mqd_t, ErrorCode> = table.open(pid(), "queue", O_RDWR, ATTRIBUTES);
    assert_eq!(opened, Err(ErrorCode::TooManyOpenFiles));
    assert_eq!(table.close(pid(), 3), Ok(Vec::new()));
    assert_eq!(table.close(pid(), 3), Err(ErrorCode::BadFile), "already closed");
    assert_eq!(table.open(pid(), "queue", O_RDWR, ATTRIBUTES), Ok(3), "lowest free descriptor");
}

#[test]
fn creation_is_limited_by_count_and_space() {
    let mut table: MessageQueueTable = MessageQueueTable::new();
    for index in 0..MESSAGE_QUEUES_MAX {
        let name: String = ::alloc::format!("queue{index}");
        assert_eq!(table.open(pid(), &name, O_CREAT | O_RDWR, (1, 1)), Ok(0), "{name}");
        assert_eq!(table.close(pid(), 0), Ok(Vec::new()), "a closed queue persists");
    }
    let opened: Result<mqd_t, ErrorCode> = table.open(pid(), "last", O_CREAT | O_RDWR, (1, 1));
    assert_eq!(opened, Err(ErrorCode::NoSpaceOnDevice), "too many queues");

    table = MessageQueueTable::new();
    let all: (usize, usize) = (MESSAGE_QUEUE_BYTES_MAX / MQ_MSGSIZE_MAX, MQ_MSGSIZE_MAX);
    assert_eq!(table.open(pid(), "all", O_CREAT | O_RDWR, all), Ok(0));
    let opened: Result<mqd_t, ErrorCode> = table.open(pid(), "one", O_CREAT | O_RDWR, (1, 1));
    assert_eq!(opened, Err(ErrorCode::NoSpaceOnDevice), "no space left");
    assert_eq!(table.unlink("all"), Ok(Vec::new()));
    assert_eq!(table.close(pid(), 0), Ok(Vec::new()));
    assert_eq!(table.open(pid(), "one", O_CREAT | O_RDWR, (1, 1)), Ok(0), "space was reclaimed");
}

#[test]
fn unlinked_queue_lives_while_open() {
    let mut table: MessageQueueTable = table_with(O_RDWR);
    assert_eq!(table.unlink("queue"), Ok(Vec::new()));
    assert_eq!(table.unlink("queue"), Err(ErrorCode::NoSuchEntry));
    assert_eq!(table.open(pid(), "queue", O_RDWR, ATTRIBUTES), Err(ErrorCode::NoSuchEntry));
    assert_eq!(send(&mut table, 0, b"kept"), Ok(true), "still usable");
    assert_eq!(table.open(pid(), "queue", O_CREAT | O_RDWR, ATTRIBUTES), Ok(1), "new queue");
    assert_eq!(table.queues[&table.names["queue"]].count, 0, "the new queue is empty");
    assert_eq!(receive(&mut table), Ok(Some((0, b"kept".to_vec()))));
    assert_eq!(table.close(pid(), 0), Ok(Vec::new()));
    assert_eq!(table.queues.len(), 1, "the unlinked queue is destroyed");
    assert_eq!(table.reserved, ATTRIBUTES.0 * ATTRIBUTES.1);
}

#[test]
fn messages_come_out_by_priority_then_age() {
    let mut table: MessageQueueTable = table_with(O_RDWR);
    for (priority, data) in [(1, b"1a"), (5, b"5a"), (1, b"1b"), (5, b"5b")] {
        assert_eq!(send(&mut table, priority, data), Ok(true));
    }
    for (priority, data) in [(5, b"5a"), (5, b"5b"), (1, b"1a"), (1, b"1b")] {
        assert_eq!(receive(&mut table), Ok(Some((priority, data.to_vec()))));
    }
    assert_eq!(send(&mut table, 0, b""), Ok(true), "empty message");
    assert_eq!(receive(&mut table), Ok(Some((0, Vec::new()))));
}

#[test]
fn send_and_receive_check_access_length_and_priority() {
    let mut table: MessageQueueTable = table_with(O_RDONLY);
    assert_eq!(table.open(pid(), "queue", O_WRONLY, ATTRIBUTES), Ok(1));
    assert_eq!(send(&mut table, 0, b"m"), Err(ErrorCode::BadFile), "read-only");
    assert_eq!(table.message_size(pid(), 0), None);
    assert_eq!(table.message_size(pid(), 1), Some(ATTRIBUTES.1));
    let receiver: MessageQueueWaiter = waiter(pid(), 21);
    assert_eq!(table.receive(pid(), 1, 8, receiver), Err(ErrorCode::BadFile), "write-only");
    assert_eq!(table.receive(pid(), 0, 7, receiver), Err(ErrorCode::MessageTooLong));
    assert_eq!(table.receive(pid(), 2, 8, receiver), Err(ErrorCode::BadFile), "not open");
    let sender: MessageQueueWaiter = waiter(pid(), 20);
    let sent: Result<Option<u64>, ErrorCode> = table.send(pid(), 1, 9, 0, Vec::new(), sender);
    assert_eq!(sent, Err(ErrorCode::MessageTooLong));
    let priority: u32 = MQ_PRIO_MAX as u32;
    let sent: Result<Option<u64>, ErrorCode> =
        table.send(pid(), 1, 1, priority, Vec::new(), sender);
    assert_eq!(sent, Err(ErrorCode::InvalidArgument));
    let sent: Result<Option<u64>, ErrorCode> =
        table.send(pid(), 1, 1, priority - 1, Vec::new(), sender);
    assert!(sent.is_ok_and(|queued| queued.is_some()), "highest priority");
}

#[test]
fn full_and_empty_queues_wait_or_fail() {
    let mut table: MessageQueueTable = table_with(O_RDWR | O_NONBLOCK);
    assert_eq!(receive(&mut table), Err(ErrorCode::TryAgain), "empty");
    for index in 0..ATTRIBUTES.0 {
        assert_eq!(send(&mut table, 0, &[index as u8]), Ok(true));
    }
    assert_eq!(send(&mut table, 0, b"full"), Err(ErrorCode::TryAgain), "full");

    // Without `O_NONBLOCK`, the send waits for room, which a receive makes.
    for description in table.descriptions.values_mut() {
        description.flags &= !O_NONBLOCK;
    }
    assert_eq!(send(&mut table, 7, b"late"), Ok(false));
    let queue: u64 = table.names["queue"];
    assert_eq!(table.next_sender(queue), None, "no room yet");
    assert_eq!(receive(&mut table), Ok(Some((0, ::alloc::vec![0]))));
    assert_eq!(table.next_sender(queue), Some(waiter(pid(), 20)));
    table.admit_sender(queue, true);
    assert_eq!(receive(&mut table), Ok(Some((7, b"late".to_vec()))), "admitted message");

    // The receive waits for a message, which a send brings.
    for _ in 1..ATTRIBUTES.0 {
        assert!(receive(&mut table).is_ok_and(|message| message.is_some()));
    }
    assert_eq!(receive(&mut table), Ok(None), "waits");
    assert_eq!(table.next_delivery(queue, 0), None);
    assert_eq!(send(&mut table, 3, b"wake"), Ok(true));
    let delivery: Option<(MessageQueueWaiter, u32, &[u8])> = table.next_delivery(queue, 0);
    assert_eq!(delivery, Some((waiter(pid(), 21), 3, b"wake".as_slice())));
}

#[test]
fn as_many_sends_wait_as_the_queue_holds_messages() {
    let mut table: MessageQueueTable = table_with(O_RDWR);
    // Each send comes from a thread of its own, as a thread may have few requests waiting.
    for index in 0..2 * ATTRIBUTES.0 {
        let sender: MessageQueueWaiter = request(40 + index as i32, 1);
        let sent: Result<Option<u64>, ErrorCode> =
            table.send(pid(), 0, 1, 0, b"m".to_vec(), sender);
        assert_eq!(sent.map(|queued| queued.is_some()), Ok(index < ATTRIBUTES.0), "send {index}");
    }
    assert_eq!(send(&mut table, 0, b"m"), Err(ErrorCode::OutOfMemory));
}

#[test]
fn requests_of_a_thread_are_bounded_and_distinct() {
    let mut table: MessageQueueTable = table_with(O_RDWR);
    let queue: u64 = table.names["queue"];
    // A full queue of two messages, on which sends wait.
    assert_eq!(table.open(pid(), "full", O_CREAT | O_RDWR, (2, 8)), Ok(1));
    let full: u64 = table.names["full"];
    for request_id in 1..=2 {
        let sender: MessageQueueWaiter = request(30, request_id);
        assert_eq!(table.send(pid(), 1, 1, 0, b"m".to_vec(), sender), Ok(Some(full)));
    }

    // The receives and the sends of a thread that wait for any queue count alike.
    let bound: u32 = parking::PARKED_PER_THREAD_MAX as u32;
    for request_id in 1..bound {
        let receiver: MessageQueueWaiter = request(20, request_id);
        assert_eq!(table.receive(pid(), 0, 8, receiver), Ok(queue), "receive {request_id}");
    }
    let sender: MessageQueueWaiter = request(20, bound);
    assert_eq!(table.send(pid(), 1, 1, 0, b"m".to_vec(), sender), Ok(None), "send");
    let extra: MessageQueueWaiter = request(20, bound + 1);
    let refused: Result<u64, ErrorCode> = Err(ErrorCode::ResourceBusy);
    assert_eq!(table.receive(pid(), 0, 8, extra), refused, "receive past bound");
    let sent: Result<Option<u64>, ErrorCode> = table.send(pid(), 1, 1, 0, b"m".to_vec(), extra);
    assert_eq!(sent, Err(ErrorCode::ResourceBusy), "send past bound");
    let other: MessageQueueWaiter = request(21, 1);
    assert_eq!(table.receive(pid(), 0, 8, other), Ok(queue), "another thread");

    // A request that stops waiting makes room for another.
    assert!(table.cancel(sender), "waiting send");
    assert_eq!(table.receive(pid(), 0, 8, extra), Ok(queue), "room was made");

    // A request with the identity of a waiting one is refused, send or receive.
    assert_eq!(table.receive(pid(), 0, 8, other), refused, "duplicate receive");
    let sent: Result<Option<u64>, ErrorCode> = table.send(pid(), 1, 1, 0, b"m".to_vec(), other);
    assert_eq!(sent, Err(ErrorCode::ResourceBusy), "duplicate send");
    let receivers: usize = table.queues[&queue].receivers.len();
    assert_eq!(receivers, bound as usize + 1, "refused receives do not wait");
    assert!(table.queues[&full].senders.is_empty(), "refused sends do not wait");
}

#[test]
fn cancel_removes_the_exact_request() {
    let mut table: MessageQueueTable = table_with(O_RDWR);
    let queue: u64 = table.names["queue"];
    let receiver: MessageQueueWaiter = waiter(pid(), 21);
    assert_eq!(table.receive(pid(), 0, 8, receiver), Ok(queue));
    let mut other: MessageQueueWaiter = receiver;
    other.request_id = RequestIdentifier::from_raw(2);
    assert!(!table.cancel(other), "another request");
    assert!(table.cancel(receiver));
    assert!(!table.cancel(receiver), "already cancelled");

    for _ in 0..=ATTRIBUTES.0 {
        assert!(send(&mut table, 0, b"m").is_ok());
    }
    assert!(table.cancel(waiter(pid(), 20)), "waiting send");
    assert_eq!(table.queues[&queue].count, ATTRIBUTES.0);
    assert!(receive(&mut table).is_ok());
    assert_eq!(table.next_sender(queue), None, "the message of the send is discarded");

    // A receive that a queued message is reserved for stays, and takes the next delivery.
    let (first, second): (MessageQueueWaiter, MessageQueueWaiter) =
        (waiter(pid(), 30), waiter(pid(), 31));
    assert_eq!(table.receive(pid(), 0, 8, first), Ok(queue));
    assert_eq!(table.receive(pid(), 0, 8, second), Ok(queue));
    assert!(!table.cancel(second), "reserved message");
    let delivery: Option<MessageQueueWaiter> = table
        .next_delivery(queue, 0)
        .map(|(receiver, _, _)| receiver);
    assert_eq!(delivery, Some(second));
    let behind: Option<MessageQueueWaiter> = table
        .next_delivery(queue, 1)
        .map(|(receiver, _, _)| receiver);
    assert_eq!(behind, Some(first), "a receive that is not ready holds up none behind it");
}

#[test]
fn fork_shares_descriptions_and_exit_releases_them() {
    let mut table: MessageQueueTable = table_with(O_RDWR);
    let queue: u64 = table.names["queue"];
    table.fork(pid(), other_pid());
    let shared: bool = table.processes[&pid()][&0] == table.processes[&other_pid()][&0];
    assert!(shared, "the child refers to the description of its parent");

    assert_eq!(table.receive(pid(), 0, 8, waiter(pid(), 20)), Ok(queue));
    let survivor: MessageQueueWaiter = waiter(other_pid(), 30);
    assert_eq!(table.receive(other_pid(), 0, 8, survivor), Ok(queue));
    assert_eq!(table.unlink("queue"), Ok(Vec::new()));
    assert_eq!(table.release_process(pid()), Vec::new());
    assert!(table
        .send(other_pid(), 0, 1, 0, b"m".to_vec(), survivor)
        .is_ok());
    let delivery: Option<MessageQueueWaiter> = table
        .next_delivery(queue, 0)
        .map(|(receiver, _, _)| receiver);
    assert_eq!(delivery, Some(survivor), "the waits of the exited process are dropped");
    assert_eq!(table.release_process(other_pid()), Vec::new());
    assert!(table.queues.is_empty(), "unlinked and closed");
    assert!(table.descriptions.is_empty() && table.processes.is_empty());
    assert_eq!(table.reserved, 0);
}

#[test]
fn destroying_a_queue_returns_its_waiters() {
    let mut table: MessageQueueTable = table_with(O_RDWR);
    let orphan: MessageQueueWaiter = waiter(pid(), 20);
    assert!(table.receive(pid(), 0, 8, orphan).is_ok());
    assert_eq!(table.close(pid(), 0), Ok(Vec::new()), "still linked");
    assert_eq!(table.unlink("queue"), Ok(::alloc::vec![orphan]));
}

#[test]
fn purge_tid_drops_only_the_waits_of_the_thread() {
    let mut table: MessageQueueTable = table_with(O_RDWR);
    let queue: u64 = table.names["queue"];
    let (dead, sibling): (MessageQueueWaiter, MessageQueueWaiter) =
        (waiter(pid(), 22), waiter(pid(), 21));
    for receiver in [dead, sibling] {
        assert_eq!(table.receive(pid(), 0, 8, receiver), Ok(queue));
    }
    table.purge_tid(pid(), dead.tid);
    assert_eq!(send(&mut table, 0, b"m"), Ok(true));
    let delivery: Option<MessageQueueWaiter> = table
        .next_delivery(queue, 0)
        .map(|(receiver, _, _)| receiver);
    assert_eq!(delivery, Some(sibling), "a dead receive takes no message");

    // On a full queue of one message, a dead send no longer takes the only room for a waiting send.
    assert_eq!(table.open(pid(), "one", O_CREAT | O_RDWR, (1, 8)), Ok(1));
    let one: u64 = table.names["one"];
    for (sender, queued) in [(sibling, Some(one)), (dead, None)] {
        assert_eq!(table.send(pid(), 1, 1, 0, b"m".to_vec(), sender), Ok(queued));
    }
    table.purge_tid(pid(), dead.tid);
    // The receive of the sibling still waits, so its send is another request.
    let sent: Result<Option<u64>, ErrorCode> =
        table.send(pid(), 1, 1, 0, b"m".to_vec(), request(21, 2));
    assert_eq!(sent, Ok(None), "the send waits");
}
