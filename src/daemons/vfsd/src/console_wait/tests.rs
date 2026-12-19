// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use ::sys::ipc::{
    MessageSender,
    RequestIdentifier,
};
use ::vfs::parking::PARKED_PER_THREAD_MAX;

/// Returns a read of a byte, the request `request_id` of thread `tid`.
fn reader(tid: i32, request_id: u32) -> BlockedConsoleReader {
    let (pid, tid): (ProcessIdentifier, ThreadIdentifier) =
        (ProcessIdentifier::from(10), ThreadIdentifier::from(tid));
    BlockedConsoleReader {
        response_context: ResponseContext::new(
            MessageSender::new(pid, tid),
            RequestIdentifier::from_raw(request_id),
        ),
        source_pid: pid,
        source_tid: tid,
        fd: 0,
        count: 1,
        error: None,
    }
}

#[test]
fn reads_of_a_thread_are_bounded_and_distinct() {
    let mut table: ConsoleWaitTable = ConsoleWaitTable::new();
    let refused: Result<(), ErrorCode> = Err(ErrorCode::ResourceBusy);

    let bound: u32 = PARKED_PER_THREAD_MAX as u32;
    for request_id in 1..=bound {
        assert_eq!(table.park(reader(20, request_id)), Ok(()), "read {request_id}");
    }
    assert_eq!(table.park(reader(20, bound + 1)), refused, "read past bound");
    assert_eq!(table.park(reader(21, 1)), Ok(()), "another thread");

    // A read that leaves the queue makes room for another.
    let served: Option<RequestIdentifier> = table
        .pop()
        .map(|parked| parked.response_context.request_id());
    assert_eq!(served, Some(RequestIdentifier::from_raw(1)), "first read");
    assert_eq!(table.park(reader(20, bound + 1)), Ok(()), "room was made");

    // A read with the identity of a parked one is refused.
    assert_eq!(table.park(reader(21, 1)), refused, "duplicate read");
    assert_eq!(table.readers.len(), bound as usize + 1, "refused reads are not parked");
}
