// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use ::alloc::vec;
use ::sys::ipc::{
    MessageSender,
    RequestIdentifier,
};
use ::vfs::parking::PARKED_PER_THREAD_MAX;

/// Identifier of the request that each test thread parks.
const REQUEST: RequestIdentifier = RequestIdentifier::from_raw(1);

/// Read-end and write-end descriptors of the test threads.
const READ_FD: i32 = 3;
const WRITE_FD: i32 = 4;

fn blocked_reader(pid: ProcessIdentifier, tid: ThreadIdentifier) -> BlockedReader {
    BlockedReader {
        response_context: ResponseContext::new(MessageSender::new(pid, tid), REQUEST),
        source_tid: tid,
        source_pid: pid,
        fd: READ_FD,
        count: 1,
        error: None,
    }
}

fn blocked_writer(pid: ProcessIdentifier, tid: ThreadIdentifier, written: usize) -> BlockedWriter {
    BlockedWriter {
        response_context: ResponseContext::new(MessageSender::new(pid, tid), REQUEST),
        source_tid: tid,
        source_pid: pid,
        fd: WRITE_FD,
        data: vec![0xa7; 4],
        written,
        total: 4,
    }
}

#[test]
fn cancel_reports_the_pipe_of_the_cancelled_request() {
    let (read_pipe, write_pipe): (u64, u64) = (3, 5);
    let process: ProcessIdentifier = ProcessIdentifier::from(10);
    let (reader, writer): (ThreadIdentifier, ThreadIdentifier) =
        (ThreadIdentifier::from(20), ThreadIdentifier::from(21));
    let queued_process: ProcessIdentifier = ProcessIdentifier::from(11);
    let queued_writer: ThreadIdentifier = ThreadIdentifier::from(30);
    let mut pipe_wait: PipeWaitTable = PipeWaitTable::new();
    assert_eq!(pipe_wait.park_reader(read_pipe, blocked_reader(process, reader)), Ok(()));
    assert_eq!(pipe_wait.park_writer(write_pipe, blocked_writer(process, writer, 2)), Ok(()));
    assert_eq!(
        pipe_wait.park_writer(write_pipe, blocked_writer(queued_process, queued_writer, 0)),
        Ok(())
    );

    assert_eq!(
        pipe_wait.cancel(process, writer, REQUEST),
        Some((write_pipe, 2)),
        "a cancelled writer should report its pipe and the bytes that the pipe accepted"
    );
    assert_eq!(
        pipe_wait.front_writer_meta(write_pipe),
        Some((queued_process, WRITE_FD)),
        "the writer queued behind the cancelled one should head the pipe"
    );
    assert_eq!(
        pipe_wait.cancel(process, reader, REQUEST),
        Some((read_pipe, 0)),
        "a cancelled reader should report its pipe"
    );
    assert_eq!(pipe_wait.cancel(process, writer, REQUEST), None, "a request is cancelled once");
}

/// Pipes on which the tests park requests.
const PIPE: u64 = 5;
const OTHER_PIPE: u64 = 6;

/// Returns the process of the tests.
fn pid() -> ProcessIdentifier {
    ProcessIdentifier::from(10)
}

/// Returns the routing metadata of the request `request_id` of thread `tid`.
fn context(tid: i32, request_id: u32) -> ResponseContext {
    let sender: MessageSender = MessageSender::new(pid(), ThreadIdentifier::from(tid));
    ResponseContext::new(sender, RequestIdentifier::from_raw(request_id))
}

/// Returns a read of a byte, the request `request_id` of thread `tid`.
fn reader(tid: i32, request_id: u32) -> BlockedReader {
    BlockedReader {
        response_context: context(tid, request_id),
        source_tid: ThreadIdentifier::from(tid),
        source_pid: pid(),
        fd: 3,
        count: 1,
        error: None,
    }
}

/// Returns a write of a byte, the request `request_id` of thread `tid`.
fn writer(tid: i32, request_id: u32) -> BlockedWriter {
    BlockedWriter {
        response_context: context(tid, request_id),
        source_tid: ThreadIdentifier::from(tid),
        source_pid: pid(),
        fd: 4,
        data: vec![0xa7],
        written: 0,
        total: 1,
    }
}

#[test]
fn requests_of_a_thread_are_bounded_and_distinct() {
    let mut table: PipeWaitTable = PipeWaitTable::new();
    let refused: Result<(), ErrorCode> = Err(ErrorCode::ResourceBusy);

    // The reads and the writes of a thread on every pipe count alike.
    let bound: u32 = PARKED_PER_THREAD_MAX as u32;
    for request_id in 1..bound {
        assert_eq!(table.park_reader(PIPE, reader(20, request_id)), Ok(()), "read {request_id}");
    }
    assert_eq!(table.park_writer(OTHER_PIPE, writer(20, bound)), Ok(()), "write");
    assert_eq!(table.park_reader(OTHER_PIPE, reader(20, bound + 1)), refused, "read past bound");
    assert_eq!(table.park_writer(PIPE, writer(20, bound + 1)), refused, "write past bound");
    assert_eq!(table.park_reader(PIPE, reader(21, 1)), Ok(()), "another thread");

    // A request that leaves the table makes room for another.
    let thread: ThreadIdentifier = ThreadIdentifier::from(20);
    assert_eq!(
        table.cancel(pid(), thread, RequestIdentifier::from_raw(bound)),
        Some((OTHER_PIPE, 0))
    );
    assert_eq!(table.park_writer(PIPE, writer(20, bound + 1)), Ok(()), "room was made");

    // A request with the identity of a parked one is refused, whatever its direction.
    assert_eq!(table.park_reader(OTHER_PIPE, reader(21, 1)), refused, "duplicate read");
    assert_eq!(table.park_writer(OTHER_PIPE, writer(21, 1)), refused, "duplicate write");

    let readers: usize = table.readers.values().map(VecDeque::len).sum();
    let writers: usize = table.writers.values().map(VecDeque::len).sum();
    assert_eq!((readers, writers), (bound as usize, 1), "refused requests are not parked");
}

/// Tests that failing readers moves them, with the error, ahead of the readers that keep waiting,
/// and that taking writers keeps the others queued in order and drops a queue that it empties.
#[test]
fn displaced_requests_leave_the_others_queued() {
    let mut table: PipeWaitTable = PipeWaitTable::new();
    for tid in 20..24 {
        let fd: i32 = if tid % 2 == 1 { 7 } else { 3 };
        let blocked_writer: BlockedWriter = BlockedWriter {
            fd,
            written: 1,
            ..writer(tid, 2)
        };
        assert_eq!(
            table.park_reader(
                PIPE,
                BlockedReader {
                    fd,
                    ..reader(tid, 1)
                }
            ),
            Ok(())
        );
        assert_eq!(table.park_writer(OTHER_PIPE, blocked_writer), Ok(()));
    }

    table.fail_readers(PIPE, |reader| reader.fd == 7, ErrorCode::BadFile);
    let readers: Vec<(i32, Option<ErrorCode>)> = table.readers[&PIPE]
        .iter()
        .map(|reader| (i32::from(reader.source_tid), reader.error))
        .collect();
    let failed: Option<ErrorCode> = Some(ErrorCode::BadFile);
    assert_eq!(readers, [(21, failed), (23, failed), (20, None), (22, None)]);

    let taken: VecDeque<BlockedWriter> = table.take_writers(OTHER_PIPE, |writer| writer.fd == 7);
    let taken: Vec<i32> = taken
        .iter()
        .map(|writer| i32::from(writer.source_tid))
        .collect();
    assert_eq!(taken, [21, 23]);
    assert_eq!(table.front_writer_meta(OTHER_PIPE), Some((pid(), 3)), "the others stay in order");
    assert_eq!(table.take_writers(OTHER_PIPE, |_| true).len(), 2);
    assert!(!table.writers.contains_key(&OTHER_PIPE), "an emptied queue is dropped");
}
