// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use ::hostfs_api::{
    StatResponse,
    set_kind,
};
use ::sys::ipc::{
    MessageSender,
    RequestIdentifier,
};
use ::syscall::{
    SystemCallMessage,
    SystemCallMessageKind,
    unistd::message::PartialReadResponse,
};
use ::vfs::path::vfs_resolve_path;

/// Stands in for the monotonic clock of the guest kernel.
pub(super) fn monotonic_now() -> SystemTime {
    SystemTime::default()
}

/// Stands in for the HostFS timer thread of the guest, which accepts every deadline.
pub(super) fn schedule_read_retry(
    _op_id: OperationId,
    _delay: Duration,
) -> Result<(), ::sys::error::Error> {
    Ok(())
}

fn pending(kind: PendingOpKind) -> PendingOp {
    let process = ProcessIdentifier::from(10);
    let thread = ThreadIdentifier::from(20);
    PendingOp {
        response_context: ResponseContext::new(
            MessageSender::new(process, thread),
            RequestIdentifier::from_raw(1),
        ),
        source_tid: thread,
        source_pid: process,
        kind,
    }
}

fn stat_payload(status: i32) -> [u8; Message::PAYLOAD_SIZE] {
    let mut payload = [0; Message::PAYLOAD_SIZE];
    set_kind(&mut payload, SystemCallMessageKind::HostFsStatResponse as u16);
    StatResponse {
        status,
        size: 42,
        mode: 0o644,
        is_dir: 0,
    }
    .encode(&mut payload);
    payload
}

fn lstat_payload(kind: SystemCallMessageKind) -> [u8; Message::PAYLOAD_SIZE] {
    let mut payload = [0; Message::PAYLOAD_SIZE];
    set_kind(&mut payload, kind as u16);
    LstatResponse {
        status: 0,
        size: 42,
        mode: 0o644,
        kind: file_kind::REGULAR,
    }
    .encode(&mut payload);
    payload
}

#[test]
fn bad_fd_protocol_error_maps_to_bad_file() {
    assert_eq!(hostfs_error_to_code(::hostfs_api::HOSTFS_ERR_BAD_FD), ErrorCode::BadFile);
}

#[test]
fn successful_stat_waits_for_timestamps() {
    let mut op = pending(PendingOpKind::Stat);
    let payload = stat_payload(0);

    assert!(matches!(stage_stat_metadata(&mut op, &payload), StatMetadataStep::Wait));
    assert!(matches!(op.kind, PendingOpKind::StatTimes { .. }));
}

#[test]
fn failed_stat_completes_without_timestamps() {
    let mut op = pending(PendingOpKind::Stat);
    let payload = stat_payload(::hostfs_api::HOSTFS_ERR_NOT_FOUND);

    assert!(matches!(stage_stat_metadata(&mut op, &payload), StatMetadataStep::Complete));
    assert!(matches!(op.kind, PendingOpKind::Stat));
}

#[test]
fn path_stat_variants_wait_for_timestamps() {
    let mut lstat = pending(PendingOpKind::Lstat);
    let payload = lstat_payload(SystemCallMessageKind::HostFsLstatResponse);
    assert!(matches!(stage_stat_metadata(&mut lstat, &payload), StatMetadataStep::Wait));
    assert!(matches!(lstat.kind, PendingOpKind::LstatTimes { .. }));

    let mut pathstat = pending(PendingOpKind::PathStat);
    let payload = lstat_payload(SystemCallMessageKind::HostFsPathStatResponse);
    assert!(matches!(stage_stat_metadata(&mut pathstat, &payload), StatMetadataStep::Wait));
    assert!(matches!(pathstat.kind, PendingOpKind::PathStatTimes { .. }));
}

#[test]
fn chdir_retains_path_while_waiting_for_timestamps() {
    // No filesystem lookup happens here. The guest path stays `/mnt/dir/../child//`, while
    // stripping the mount prefix produces `dir/../child//` for the host. If `dir` is an
    // ordinary directory this reaches `/mnt/child`; a symlink may select a different parent.
    // Both spellings must survive the pending metadata/timestamp round trip unchanged.
    let guest = vfs_resolve_path(0, "/mnt/dir/../child//").expect("anchor hostfs directory");
    let path = RoutedHostPath::new(guest).expect("route hostfs directory");
    assert_eq!(path.host_path().path(), b"dir/../child//");
    assert_eq!(path.clone().into_guest_path().as_str(), "/mnt/dir/../child//");
    let mut op = pending(PendingOpKind::Chdir { path: path.clone() });
    let payload = lstat_payload(SystemCallMessageKind::HostFsPathStatResponse);

    assert!(matches!(stage_stat_metadata(&mut op, &payload), StatMetadataStep::Wait));
    match op.kind {
        PendingOpKind::ChdirTimes { path: actual, .. } => assert_eq!(actual, path),
        _ => panic!("chdir should wait for timestamps"),
    }
}

#[test]
fn paths_relative_to_a_host_directory_keep_their_base() {
    // hostfsd resolves the path from the directory of the remote descriptor, wherever a rename
    // took it; the guest path joined to the path that the directory was opened with stays for the
    // bookkeeping of a deferred open.
    let guest = vfs_resolve_path(0, "/mnt/dir/child").expect("anchor hostfs path");
    let path = RoutedHostPath::new(guest).expect("route hostfs path");
    let path = path.at(5, "child").expect("anchor at a directory");
    assert_eq!(path.host_path(), ::hostfs_api::long_msg::RequestPath::at(5, b"child"));
    assert_eq!(path.into_guest_path().as_str(), "/mnt/dir/child");
}

#[test]
fn purged_staged_stat_is_discarded_on_metadata() {
    let mut queue = PendingQueue::new();
    let op_id = OperationId::from_raw(7);
    let op = pending(PendingOpKind::Stat);
    let process = op.source_pid;
    queue.insert(op_id, op).unwrap();
    let payload = stat_payload(0);
    let step = stage_stat_metadata(queue.get_mut(op_id).unwrap(), &payload);
    assert!(matches!(step, StatMetadataStep::Wait));

    queue.purge_pid(process);

    assert!(queue.discard_abandoned_operation(op_id));
    assert!(!queue.discard_abandoned_operation(op_id));
}

#[test]
fn purged_thread_open_is_closed_when_it_completes_late() {
    let mut queue = PendingQueue::new();
    let guest = vfs_resolve_path(0, "/mnt/file").expect("anchor hostfs path");
    let path = RoutedHostPath::new(guest).expect("route hostfs path");
    let open_id = OperationId::from_raw(7);
    let open = pending(PendingOpKind::Open { path, flags: 0 });
    let (process, thread) = (open.source_pid, open.source_tid);
    queue.insert(open_id, open).expect("queue should have room");
    let sibling = ThreadIdentifier::from(21);
    let sibling_id = OperationId::from_raw(8);
    let sibling_op = PendingOp {
        response_context: ResponseContext::new(
            MessageSender::new(process, sibling),
            RequestIdentifier::from_raw(2),
        ),
        source_tid: sibling,
        source_pid: process,
        kind: PendingOpKind::Stat,
    };
    queue
        .insert(sibling_id, sibling_op)
        .expect("queue should have room");

    queue.purge_tid(process, thread);

    // The late reply of the open must close the descriptor that it returns.
    assert!(queue.get_mut(open_id).is_none(), "the open should be abandoned");
    assert_eq!(queue.table.take_tombstone(open_id), Some(LateReply::CloseOpened));
    assert!(queue.get_mut(sibling_id).is_some(), "the sibling operation should stay pending");
}

#[test]
fn positional_read_reply_carries_at_most_the_requested_bytes() {
    let thread = ThreadIdentifier::from(20);
    let mut data = [0; ::hostfs_api::MAX_INLINE_READ_DATA];
    data[..6].copy_from_slice(b"hostfs");
    let response = ::hostfs_api::ReadResponse {
        bytes_read: 6,
        data,
    };

    let reply = partial_read_reply(thread, 4, &response);

    let status: i32 = reply.status;
    assert_eq!(status, 0, "a successful positional read must not report an error");
    let message = SystemCallMessage::try_from_bytes(reply.payload).expect("parse reply");
    assert_eq!(message.kind(), SystemCallMessageKind::PartialReadResponse);
    let reply = PartialReadResponse::from_bytes(message.payload);
    let count: i32 = reply.count;
    assert_eq!(count, 4, "the reply must not carry more bytes than the request asked for");
    assert_eq!(&reply.buffer[..4], b"host");
}

#[test]
fn failed_positional_io_reports_the_host_error() {
    let thread = ThreadIdentifier::from(20);
    let read = ::hostfs_api::ReadResponse {
        bytes_read: ::hostfs_api::HOSTFS_ERR_BAD_FD,
        data: [0; ::hostfs_api::MAX_INLINE_READ_DATA],
    };
    let write = ::hostfs_api::WriteResponse {
        bytes_written: ::hostfs_api::HOSTFS_ERR_PERMISSION,
        offset: -1,
    };

    let read_status: i32 = partial_read_reply(thread, 4, &read).status;
    let write_status: i32 = partial_write_reply(thread, &write).status;

    assert_eq!(read_status, ErrorCode::BadFile.get());
    assert_eq!(write_status, ErrorCode::PermissionDenied.get());
}

#[test]
fn positional_io_does_not_hold_back_offset_sensitive_io() {
    const REMOTE_FD: i32 = 3;
    let mut queue = PendingQueue::new();
    let read = pending(PendingOpKind::PartialRead { count: 4 });
    let process = read.source_pid;
    queue.insert(OperationId::from_raw(7), read).unwrap();
    queue
        .insert(OperationId::from_raw(8), pending(PendingOpKind::PartialWrite))
        .unwrap();
    assert!(!queue.has_active_io(REMOTE_FD), "positional I/O must not serialize offset updates");

    // The late replies of abandoned positional I/O do not hold the descriptor either.
    queue.purge_pid(process);

    assert!(!queue.has_active_io(REMOTE_FD), "late positional replies must not block I/O");
    assert!(queue.discard_abandoned_operation(OperationId::from_raw(7)));
    assert!(queue.discard_abandoned_operation(OperationId::from_raw(8)));
}
