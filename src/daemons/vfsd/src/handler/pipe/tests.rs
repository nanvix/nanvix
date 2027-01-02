// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use crate::{
    console_wait::ConsoleWaitTable,
    ipc::handle_ipc_message,
    pending::PendingQueue,
    tests::VFS_SERIAL,
};
use ::alloc::{
    collections::BTreeMap,
    format,
    vec,
    vec::Vec,
};
use ::spin::MutexGuard;
use ::sys::ipc::MessageSender;
use ::sysapi::fcntl::file_access_mode::O_RDWR;
use ::syscall::{
    SystemCallMessageKind,
    unistd::message::{
        CloseRequest,
        Dup2Request,
        ReadRequest,
        WriteRequest,
    },
};

//==================================================================================================
// Helpers
//==================================================================================================

/// Destination of the requests.
const VFSD: ProcessIdentifier = ProcessIdentifier::VFSD;

/// Process of the tests, and its child.
const PARENT: i32 = 0x3964;
const CHILD: i32 = 0x3965;

/// Thread that closes and replaces the descriptors on which the requests of other threads wait.
/// Each thread is given by its process and its identifier.
const MAIN: (i32, i32) = (PARENT, 10);

/// Answer of vfsd to a request.
#[derive(Debug, Eq, PartialEq)]
enum Answer {
    /// The descriptor was closed, or replaced.
    Done,
    /// The read returns the bytes.
    Read(Vec<u8>),
    /// The read fails, after an empty push, without which its caller would stay in its pull.
    ReadFailed(ErrorCode),
    /// The write wrote the number of bytes, and its caller submits the rest, if any.
    Wrote(i32),
    /// The write ends after the number of bytes, and its caller does not submit the rest.
    Ended(i32),
    /// The write fails.
    WriteFailed(ErrorCode),
}
use self::Answer::*;

/// Answers to requests whose descriptor is gone.
const BAD_READ: Answer = ReadFailed(ErrorCode::BadFile);
const BAD_WRITE: Answer = WriteFailed(ErrorCode::BadFile);

/// The daemon, which serves the processes of one test at a time.
struct Daemon {
    pipe_wait: PipeWaitTable,
    _serial: MutexGuard<'static, ()>,
}

impl Daemon {
    fn new() -> Self {
        Self {
            _serial: VFS_SERIAL.lock(),
            pipe_wait: PipeWaitTable::new(),
        }
    }

    /// Serves a request of `thread`, and returns the answers that vfsd sends meanwhile, in order,
    /// each with the identifier of the thread that gets it.
    fn serve(
        &mut self,
        (pid, tid): (i32, i32),
        build: impl FnOnce(ThreadIdentifier) -> Message,
    ) -> Vec<(i32, Answer)> {
        let mut request: Message = build(tid.into());
        request.source = MessageSender::new(pid.into(), tid.into());
        RequestIdentifier::from_raw(1).write_to(&mut request);
        let served: Result<bool, Error> = handle_ipc_message(
            request,
            &mut BTreeMap::new(),
            &mut PendingQueue::new(),
            &mut ConsoleWaitTable::new(),
            &mut self.pipe_wait,
        );
        assert_eq!(served.ok(), Some(false), "the daemon should go on");
        assert!(kcall::PUSHED.lock().is_empty(), "an answer should follow each push");
        let sent: Vec<(Message, Option<Vec<u8>>)> = kcall::SENT.lock().drain(..).collect();
        sent.into_iter().map(decode).collect()
    }

    /// Serves a read of at most `count` bytes from descriptor `fd`.
    fn read(&mut self, thread: (i32, i32), fd: i32, count: usize) -> Vec<(i32, Answer)> {
        self.serve(thread, |tid| ReadRequest::build(tid, fd, count as u32, VFSD, MessageType::Ipc))
    }

    /// Serves a write of `data` to descriptor `fd`.
    fn write(&mut self, thread: (i32, i32), fd: i32, data: &[u8]) -> Vec<(i32, Answer)> {
        *kcall::PAYLOAD.lock() = data.to_vec();
        let inline: [u8; WriteRequest::BUFFER_SIZE] = [0; WriteRequest::BUFFER_SIZE];
        self.serve(thread, |tid| {
            WriteRequest::build(tid, fd, data.len() as u32, inline, VFSD, MessageType::Ipc)
        })
    }

    /// Serves a `close()` of descriptor `fd`.
    fn close(&mut self, thread: (i32, i32), fd: i32) -> Vec<(i32, Answer)> {
        self.serve(thread, |tid| CloseRequest::build(tid, fd, VFSD, MessageType::Ipc))
    }

    /// Serves a `dup2()` of descriptor `oldfd` onto `newfd`.
    fn dup2(&mut self, thread: (i32, i32), oldfd: i32, newfd: i32) -> Vec<(i32, Answer)> {
        self.serve(thread, |tid| Dup2Request::build(tid, oldfd, newfd, 0, VFSD, MessageType::Ipc))
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        for pid in [PARENT, CHILD] {
            let _reclaim: ::vfs::fd::ProcessExitReclaim = ::vfs::fd::vfs_process_exit(pid.into());
        }
        kcall::SENT.lock().clear();
        kcall::PUSHED.lock().clear();
        *kcall::UNREADY.lock() = None;
    }
}

/// Decodes `message`, before which vfsd pushed `data` to the thread that gets it, if any.
fn decode((message, data): (Message, Option<Vec<u8>>)) -> (i32, Answer) {
    let tid: i32 = { message.destination }.tid.into();
    let status: i32 = message.status;
    if status != 0 {
        let error: ErrorCode = ErrorCode::try_from(status).expect("an error code");
        assert!(data.as_ref().is_none_or(Vec::is_empty), "a failed read should get no data");
        return (tid, data.map_or(WriteFailed(error), |_| ReadFailed(error)));
    }
    let message: SystemCallMessage =
        SystemCallMessage::try_from_bytes(message.payload).expect("a system call message");
    let answer: Answer = match message.kind() {
        SystemCallMessageKind::ReadResponse => {
            let data: Vec<u8> = data.expect("a push should come before the answer to a read");
            let count: i32 = ReadResponse::from_bytes(message.payload).count;
            assert_eq!(usize::try_from(count), Ok(data.len()));
            Read(data)
        },
        SystemCallMessageKind::WriteResponse => {
            let response: WriteResponse = WriteResponse::from_bytes(message.payload);
            match response.ends_write() {
                true => Ended(response.count),
                false => Wrote(response.count),
            }
        },
        SystemCallMessageKind::CloseResponse | SystemCallMessageKind::Dup2Response => Done,
        kind => panic!("unexpected message {kind:?}"),
    };
    (tid, answer)
}

/// Creates a pipe in the parent process, and returns its read end and its write end.
fn pipe() -> (i32, i32) {
    set_current_process(PARENT.into());
    ::vfs::fd::vfs_pipe().expect("create a pipe")
}

/// Duplicates descriptor `fd` of the parent process.
fn dup(fd: i32) -> i32 {
    set_current_process(PARENT.into());
    ::vfs::fd::vfs_dup(fd).expect("duplicate a descriptor")
}

/// Fills the pipe whose write end is descriptor `fd` of the parent process with zeros.
fn fill(fd: i32) {
    set_current_process(PARENT.into());
    while let Ok(PipeWriteOutcome::Wrote(_)) = vfs_pipe_write(fd, &[0; PIPE_BULK_SIZE]) {}
}

//==================================================================================================
// Tests
//==================================================================================================

/// Tests that closing a descriptor fails the reads that its process parked on it, even one whose
/// caller runs a signal handler, and that those parked through another descriptor, or by another
/// process on the same number, go on in order.
#[test]
fn closing_a_descriptor_fails_only_the_reads_parked_on_it() {
    let mut daemon: Daemon = Daemon::new();
    let (reader, writer): (i32, i32) = pipe();
    let duplicate: i32 = dup(reader);
    ::vfs::fd::vfs_fork_clone(PARENT.into(), CHILD.into()).expect("fork the child process");
    for (pid, tid, fd) in [
        (PARENT, 20, duplicate),
        (PARENT, 21, reader),
        (CHILD, 30, reader),
        (PARENT, 22, reader),
    ] {
        assert_eq!(daemon.read((pid, tid), fd, 1), [], "the read should wait");
    }

    let closed: Vec<(i32, Answer)> = daemon.close((CHILD, 31), duplicate);
    assert_eq!(closed, [(31, Done)], "the parent waits on a descriptor of its own");
    *kcall::UNREADY.lock() = Some(21.into());
    assert_eq!(daemon.close(MAIN, reader), [(21, BAD_READ), (22, BAD_READ), (10, Done)]);
    let served: [(i32, Answer); 3] = [(20, Read(vec![1])), (30, Read(vec![2])), (10, Wrote(3))];
    assert_eq!(daemon.write(MAIN, writer, &[1, 2, 3]), served);
}

/// Tests that replacing a descriptor fails the request parked on it, which neither takes data from
/// the pipe that the descriptor then refers to nor adds any to it, and that the request goes on if
/// a duplicate replaces the descriptor, which then keeps its open file description.
#[test]
fn replacing_a_descriptor_redirects_no_request() {
    let mut daemon: Daemon = Daemon::new();
    let (other_reader, other_writer): (i32, i32) = pipe();
    assert_eq!(daemon.write(MAIN, other_writer, &[1]), [(10, Wrote(1))]);

    let (reader, _): (i32, i32) = pipe();
    assert_eq!(daemon.read((PARENT, 20), reader, 1), [], "the read should wait");
    assert_eq!(daemon.dup2(MAIN, dup(reader), reader), [(10, Done)], "the read should go on");
    assert_eq!(daemon.dup2(MAIN, other_reader, reader), [(20, BAD_READ), (10, Done)]);
    let (_, writer): (i32, i32) = pipe();
    fill(writer);
    assert_eq!(daemon.write((PARENT, 20), writer, &[2]), [], "the write should wait");
    assert_eq!(daemon.dup2(MAIN, other_writer, writer), [(20, BAD_WRITE), (10, Done)]);
    assert_eq!(daemon.read(MAIN, reader, 2), [(10, Read(vec![1]))], "the other pipe is intact");
}

/// Tests that a write parked behind one that fails proceeds if it fits, and that the one that fails
/// adds nothing to the pipe.
#[test]
fn displaced_writes_make_way_for_the_others() {
    let mut daemon: Daemon = Daemon::new();
    let (reader, writer): (i32, i32) = pipe();
    let duplicate: i32 = dup(writer);
    fill(writer);
    let page: [u8; PIPE_BULK_SIZE] = [1; PIPE_BULK_SIZE];
    assert_eq!(daemon.write((PARENT, 20), writer, &page), [], "the write should wait");
    assert_eq!(daemon.write((PARENT, 21), duplicate, &[2]), [], "the write should wait");
    assert_eq!(daemon.read(MAIN, reader, 1), [(10, Read(vec![0]))], "only the second one fits");

    assert_eq!(daemon.close(MAIN, writer), [(20, BAD_WRITE), (21, Wrote(1)), (10, Done)]);
    let mut left: Vec<u8> = vec![0; PIPE_READ_SIZE];
    left[PIPE_READ_SIZE - 1] = 2;
    assert!(daemon.read(MAIN, reader, PIPE_READ_SIZE) == [(10, Read(left))], "the data left");
}

/// Tests that a parked write that wrote part of its data, as a pseudo-terminal lets it, returns how
/// much once its descriptor is closed, and does not go on with the rest.
#[test]
fn displaced_writes_return_the_bytes_that_they_wrote() {
    let mut daemon: Daemon = Daemon::new();
    set_current_process(PARENT.into());
    let master: i32 = ::vfs::fd::vfs_open("/dev/ptmx", O_RDWR).expect("open a master");
    ::vfs::fd::vfs_pty_set_locked(master, false).expect("unlock the slave");
    let index: u32 = ::vfs::fd::vfs_pty_index(master).expect("index of the pair");
    let slave: i32 =
        ::vfs::fd::vfs_open(&format!("/dev/pts/{index}"), O_RDWR).expect("open the slave");

    // The output of the slave has room for a page.
    let page: [u8; PIPE_BULK_SIZE] = [1; PIPE_BULK_SIZE];
    assert_eq!(daemon.write(MAIN, slave, &page[..16]), [(10, Wrote(16))]);
    assert_eq!(daemon.write((PARENT, 20), slave, &page), [], "the write should wait");
    let written: i32 = PIPE_BULK_SIZE as i32 - 16;
    assert_eq!(daemon.close(MAIN, slave), [(20, Ended(written)), (10, Done)]);
}

/// Tests that closing or replacing the last descriptor of an end wakes the requests that wait on
/// the other end: reads get end-of-file, and writes fail with `EPIPE`.
#[test]
fn displacing_the_last_descriptor_wakes_the_other_end() {
    for replace in [false, true] {
        let mut daemon: Daemon = Daemon::new();
        let (reader, writer): (i32, i32) = pipe();
        let (full_reader, full_writer): (i32, i32) = pipe();
        fill(full_writer);
        for tid in [20, 21] {
            assert_eq!(daemon.read((PARENT, tid), reader, 1), [], "the read should wait");
            assert_eq!(daemon.write((PARENT, tid + 2), full_writer, &[1]), [], "so should it");
        }

        let (spare, _): (i32, i32) = pipe();
        let mut displace = |fd: i32| match replace {
            true => daemon.dup2(MAIN, spare, fd),
            false => daemon.close(MAIN, fd),
        };
        assert_eq!(displace(writer), [(20, Read(vec![])), (21, Read(vec![])), (10, Done)]);
        let broken = || WriteFailed(ErrorCode::BrokenPipe);
        assert_eq!(displace(full_reader), [(22, broken()), (23, broken()), (10, Done)]);
    }
}
