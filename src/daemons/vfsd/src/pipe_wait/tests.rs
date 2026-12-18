// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use ::sys::ipc::{
    MessageSender,
    RequestIdentifier,
};
use alloc::vec;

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
    pipe_wait.park_reader(read_pipe, blocked_reader(process, reader));
    pipe_wait.park_writer(write_pipe, blocked_writer(process, writer, 2));
    pipe_wait.park_writer(write_pipe, blocked_writer(queued_process, queued_writer, 0));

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
