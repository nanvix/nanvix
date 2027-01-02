// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! HostFs-aware handler wrappers.
//!
//! These functions check whether a file descriptor is backed by the host filesystem
//! and forward operations via IKC to hostfsd. If the FD is not hostfs-backed, they
//! delegate to the standard FAT32 handlers.
//!
//! # Inline Data Limits
//!
//! Read operations are limited to [`MAX_INLINE_READ_DATA`](::hostfs_api::MAX_INLINE_READ_DATA)
//! bytes per request, and write operations to
//! [`MAX_INLINE_WRITE_DATA`](::hostfs_api::MAX_INLINE_WRITE_DATA) bytes. Larger requests are
//! silently clamped. Callers (the guest VFS layer) must handle short reads/writes and issue
//! additional requests for the remainder: a read reply that fills the clamped request asks the
//! caller to do so (see `ReadResponse::MORE`).
//!
//! When forwarding to hostfsd, these handlers send the IKC request and push a
//! [`PendingOp`] onto the pending queue. They return `None` to indicate that no
//! immediate response should be sent — the main event loop will complete the
//! operation when the IKC response arrives.

extern crate alloc;

use crate::{
    console_wait::ConsoleWaitTable,
    error::{
        ResponseContext,
        build_error,
        fat32_to_error_code,
    },
    hostfs::{
        self,
        RoutedPath,
    },
    pending::{
        PendingOp,
        PendingOpKind,
        PendingQueue,
        prepare_read_error,
    },
    pipe_wait::PipeWaitTable,
};
use ::core::time::Duration;
use ::sys::{
    error::ErrorCode,
    ipc::{
        Message,
        MessageType,
    },
    pm::{
        ProcessIdentifier,
        ThreadIdentifier,
    },
};
use ::sysapi::{
    fcntl::{
        atflags::{
            self,
            AT_FDCWD,
        },
        file_access_mode,
        file_status_flags::O_APPEND,
    },
    sys_stat::UTIME_OMIT,
    unistd::{
        access_mode,
        file_seek::{
            SEEK_CUR,
            SEEK_SET,
        },
    },
};
use ::syscall::{
    SystemCallMessage,
    unistd::message::{
        ChangeDirectoryRequest,
        CloseRequest,
        Dup2Request,
        Dup2Response,
        FileChdirRequest,
        FileSyncRequest,
        FileTruncateRequest,
        PartialReadRequest,
        PartialReadResponse,
        PartialWriteRequest,
        ReadRequest,
        SeekRequest,
        WriteRequest,
    },
};

/// Maximum time an initial request handler waits for the caller to register its bulk transfer.
const BULK_REQUEST_TIMEOUT: Duration = Duration::from_millis(100);

//==================================================================================================
// HostFs-Aware Short Request Handlers
//==================================================================================================

pub(crate) fn handle_close_with_hostfs(
    response_context: ResponseContext,
    msg: SystemCallMessage,
    pending: &mut PendingQueue,
    pipe_wait: &mut PipeWaitTable,
) -> Option<Message> {
    let source_pid: ProcessIdentifier = response_context.source_pid();
    let source: ThreadIdentifier = response_context.source_tid();
    let req: CloseRequest = CloseRequest::from_bytes(msg.payload);
    let (fd, flags): (i32, u32) = (req.fd, req.flags);

    // Pipe close: if this drops the last reference to an end, fire the matching wakeup so any
    // suspended counterparts observe EOF (write end gone) or `EPIPE` (read end gone).
    if let Some((pipe_id, is_write)) = ::vfs::fd::vfs_pipe_id(fd) {
        let last_ref: bool = ::vfs::fd::vfs_pipe_is_last_ref(fd);
        let response: Message = super::short::handle_close(source, msg);
        if last_ref {
            if is_write {
                super::pipe::wake_all_readers_eof(pipe_id, pipe_wait);
            } else {
                super::pipe::fail_all_writers_epipe(pipe_id, pipe_wait);
            }
        }
        return Some(response);
    }

    // Pseudo-terminal close: the requests suspended on the descriptor fail, and closing the last
    // descriptor of an end may hang its pair up, so the callers parked on the pair are revived to
    // observe it.
    if let Some(channels) = ::vfs::fd::vfs_pty_channels(fd) {
        let response: Message = super::short::handle_close(source, msg);
        super::pipe::fail_displaced_requests(source_pid, fd, channels, pipe_wait);
        return Some(response);
    }

    if let Some(remote_fd) = ::vfs::fd::vfs_hostfs_remote_fd(fd) {
        // A forked child may share this open file description with its parent. Only forward the
        // close to hostfsd when this is the last descriptor referencing it; otherwise just drop the
        // local descriptor and acknowledge.
        if !::vfs::fd::vfs_hostfs_is_last_ref(fd) {
            return Some(super::short::handle_close(source, msg));
        }
        // A lost backend may never reply, and the C library cannot try again to close one of its
        // internal descriptors when vfsd cannot forward the close yet, as a failed close may have
        // released the descriptor, and its number been reused: release the descriptor locally and
        // close the remote handle on a best-effort basis then.
        let internal: bool = ::vfs::fd::is_internal_fd(fd);
        if pending.is_lost() {
            return Some(close_locally(source, msg, fd, remote_fd));
        }
        if let Err(error) = pending.admit() {
            return Some(match internal {
                true => close_locally(source, msg, fd, remote_fd),
                false => build_error(source, error),
            });
        }
        let op_id: ::hostfs_api::OperationId = pending.alloc_op_id();
        // Reserve the pending slot BEFORE sending the IKC request so that insert
        // cannot fail after send, avoiding orphaned IKC requests with no completion record.
        if pending
            .insert(
                op_id,
                PendingOp {
                    response_context,
                    source_tid: source,
                    source_pid,
                    kind: PendingOpKind::Close,
                },
            )
            .is_err()
        {
            return Some(match internal {
                true => close_locally(source, msg, fd, remote_fd),
                false => build_error(source, ErrorCode::ResourceBusy),
            });
        }
        // Send the IKC close request. If the send fails, remove the pending slot and return an
        // error so the caller can retry, unless the descriptor is internal.
        if hostfs::send_close_request(remote_fd, op_id).is_err() {
            ::syslog::error!("hostfs close: IKC send failed (fd={}, remote_fd={})", fd, remote_fd);
            pending.remove(op_id);
            return Some(match internal {
                true => close_locally(source, msg, fd, remote_fd),
                false => build_error(source, ErrorCode::IoErr),
            });
        }
        // Release the local FD only after both the pending insert and IKC send succeed.
        if let Err(e) = super::short::close_descriptor(fd, flags) {
            ::syslog::warn!("hostfs close: local vfs_close failed (fd={}, error={:?})", fd, e);
        }
        return None;
    }

    // Socket close: the slot is a flat descriptor vfsd owns, but the endpoint lives in networkd.
    // Capture whether this drops the last reference before releasing the slot; if so, forward the
    // endpoint close to networkd so the remote descriptor does not leak. The networkd close is
    // fire-and-forget, so the response is returned synchronously.
    if let Some(remote_fd) = ::vfs::fd::vfs_socket_remote_fd(fd) {
        let last_ref: bool = ::vfs::fd::vfs_socket_is_last_ref(fd);
        let response: Message = super::short::handle_close(source, msg);
        if last_ref && let Err(e) = crate::networkd::send_close_request(remote_fd) {
            ::syslog::warn!(
                "socket close: failed to forward endpoint close to networkd (remote_fd={}, \
                 error={:?})",
                remote_fd,
                e
            );
        }
        return Some(response);
    }

    Some(super::short::handle_close(source, msg))
}

/// Releases the descriptor `fd`, the last one of a HostFS file, without waiting for the host:
/// closes the remote handle `remote_fd` of the file on a best-effort basis, and replies to `source`
/// as for a local close.
fn close_locally(
    source: ThreadIdentifier,
    msg: SystemCallMessage,
    fd: i32,
    remote_fd: i32,
) -> Message {
    if let Err(error) =
        hostfs::send_close_request(remote_fd, ::hostfs_api::OperationId::FIRE_AND_FORGET)
    {
        ::syslog::warn!(
            "hostfs close: remote close failed (fd={}, remote_fd={}, error={:?})",
            fd,
            remote_fd,
            error
        );
    }
    super::short::handle_close(source, msg)
}

/// Handles `dup2(oldfd, newfd)` and `dup3(oldfd, newfd, flags)` as an authoritative slot-table
/// operation.
///
/// `newfd` is re-pointed at `oldfd`'s open file description, which works uniformly across every
/// backend — including the cross-backend redirections the old split descriptor model could not
/// express (e.g. `dup2(file_fd, 1)` so a subsequent `write(1)` lands in the file). `newfd` gets the
/// per-descriptor flags that the request carries (none for `dup2`), set as its slot is re-pointed,
/// so the flags of `dup3()` take effect atomically. Unknown flags are rejected with `EINVAL`. The
/// descriptor previously held by `newfd` is closed with the *same* last-reference accounting as a
/// real `close`: a displaced pipe end fires its EOF/`EPIPE` wakeup, a displaced pseudo-terminal
/// descriptor fails the requests suspended on it, and a displaced host-backed last reference has
/// its remote handle closed on hostfsd. That remote close is fire-and-forget — POSIX specifies that
/// `dup2`'s implicit close ignores errors — so no pending op is registered and the main loop
/// discards hostfsd's acknowledgement via the `FIRE_AND_FORGET` sentinel.
///
/// Because the remote reclaim never blocks, this returns a response synchronously rather than
/// deferring like the hostfs-aware close path.
pub(crate) fn handle_dup2(
    source_pid: ProcessIdentifier,
    source: ThreadIdentifier,
    msg: SystemCallMessage,
    pipe_wait: &mut PipeWaitTable,
) -> Message {
    let req: Dup2Request = Dup2Request::from_bytes(msg.payload);
    let oldfd: i32 = req.oldfd;
    let newfd: i32 = req.newfd;
    let fd_flags: ::vfs::fd::FdFlags = match ::vfs::fd::FdFlags::try_from_bits(req.fd_flags) {
        Ok(fd_flags) => fd_flags,
        Err(e) => return build_error(source, fat32_to_error_code(&e)),
    };

    // POSIX: an invalid source descriptor fails with `EBADF` and leaves `newfd` untouched.
    if ::vfs::fd::vfs_resolve(oldfd).is_none() {
        return build_error(source, ErrorCode::BadFile);
    }

    // `dup2(fd, fd)` returns `fd` and performs no implicit close.
    if oldfd == newfd {
        return Dup2Response::build(source, newfd, ProcessIdentifier::VFSD, MessageType::Ipc);
    }

    // Capture whatever last-reference reclaim the descriptor displaced from `newfd` owes — exactly
    // as a close of `newfd` would — before re-pointing the slot. If `newfd` already aliases
    // `oldfd`'s description it is not a last reference, so nothing is reclaimed.
    let displaced_pipe: Option<(u64, bool)> =
        ::vfs::fd::vfs_pipe_id(newfd).filter(|_| ::vfs::fd::vfs_pipe_is_last_ref(newfd));
    let displaced_hostfs: Option<i32> =
        ::vfs::fd::vfs_hostfs_remote_fd(newfd).filter(|_| ::vfs::fd::vfs_hostfs_is_last_ref(newfd));
    let displaced_socket: Option<i32> =
        ::vfs::fd::vfs_socket_remote_fd(newfd).filter(|_| ::vfs::fd::vfs_socket_is_last_ref(newfd));
    let displaced_pty: Option<(u64, u64)> = ::vfs::fd::vfs_pty_channels(newfd);

    // Perform the authoritative table mutation: `newfd` now aliases `oldfd`'s description. This
    // drops the displaced description locally; its external reclaim is performed below.
    if let Err(e) = ::vfs::fd::vfs_dup2_with_flags(oldfd, newfd, fd_flags) {
        return build_error(source, fat32_to_error_code(&e));
    }

    // A displaced pipe end fires the same EOF/`EPIPE` wakeup that closing it would.
    if let Some((pipe_id, was_write)) = displaced_pipe {
        if was_write {
            super::pipe::wake_all_readers_eof(pipe_id, pipe_wait);
        } else {
            super::pipe::fail_all_writers_epipe(pipe_id, pipe_wait);
        }
    }

    // A displaced pseudo-terminal descriptor fails the requests suspended on it, and revives the
    // callers parked on its pair, as closing it would.
    if let Some(channels) = displaced_pty {
        super::pipe::fail_displaced_requests(source_pid, newfd, channels, pipe_wait);
    }

    // A displaced host-backed last reference must have its remote handle closed so it does not leak.
    if let Some(remote_fd) = displaced_hostfs
        && let Err(e) =
            hostfs::send_close_request(remote_fd, ::hostfs_api::OperationId::FIRE_AND_FORGET)
    {
        ::syslog::warn!(
            "dup2: failed to close displaced hostfs handle (remote_fd={}, error={:?})",
            remote_fd,
            e
        );
    }

    // A displaced socket last reference must have its networkd endpoint closed so it does not leak.
    if let Some(remote_fd) = displaced_socket
        && let Err(e) = crate::networkd::send_close_request(remote_fd)
    {
        ::syslog::warn!(
            "dup2: failed to close displaced socket endpoint (remote_fd={}, error={:?})",
            remote_fd,
            e
        );
    }

    Dup2Response::build(source, newfd, ProcessIdentifier::VFSD, MessageType::Ipc)
}

pub(crate) fn handle_seek_with_hostfs(
    response_context: ResponseContext,
    msg: SystemCallMessage,
    pending: &mut PendingQueue,
) -> Option<Message> {
    let source_pid: ProcessIdentifier = response_context.source_pid();
    let source: ThreadIdentifier = response_context.source_tid();
    let req: SeekRequest = SeekRequest::from_bytes(msg.payload);
    let fd: i32 = req.fd;

    // The position of a hostfs directory is the listing cursor that vfsd keeps, not the offset of
    // the host handle, so the VFS serves the seek (seeking to the start rewinds the listing).
    if ::vfs::fd::vfs_hostfs_readdir_offset(fd).is_some() {
        return Some(super::short::handle_seek(source, msg));
    }

    // A pipe or a pseudo-terminal is not seekable: report `ESPIPE` without touching the buffer.
    if ::vfs::fd::vfs_pipe_id(fd).is_some() || ::vfs::fd::vfs_pty_channels(fd).is_some() {
        return Some(build_error(source, ErrorCode::IllegalSeek));
    }

    if let Some(remote_fd) = ::vfs::fd::vfs_hostfs_remote_fd(fd) {
        if let Err(error) = pending.admit() {
            return Some(build_error(source, error));
        }
        if pending.has_active_io(remote_fd) {
            return Some(build_error(source, ErrorCode::OperationAlreadyInProgress));
        }
        let previous_offset: i64 = match ::vfs::fd::vfs_lseek(fd, 0, SEEK_CUR) {
            Ok(offset) => offset,
            Err(error) => return Some(build_error(source, fat32_to_error_code(&error))),
        };
        let (offset, whence): (i64, i32) = if req.whence == SEEK_CUR {
            match previous_offset.checked_add(req.offset) {
                Some(offset) => (offset, SEEK_SET),
                None => return Some(build_error(source, ErrorCode::ValueOverflow)),
            }
        } else {
            (req.offset, req.whence)
        };
        let op_id: ::hostfs_api::OperationId = pending.alloc_op_id();
        if hostfs::send_lseek_request(remote_fd, offset, whence, op_id).is_err() {
            return Some(build_error(source, ErrorCode::IoErr));
        }
        if pending
            .insert(
                op_id,
                PendingOp {
                    response_context,
                    source_tid: source,
                    source_pid,
                    kind: PendingOpKind::Seek {
                        fd,
                        remote_fd,
                        previous_offset,
                    },
                },
            )
            .is_err()
        {
            return Some(build_error(source, ErrorCode::ResourceBusy));
        }
        return None;
    }

    Some(super::short::handle_seek(source, msg))
}

pub(crate) fn handle_fsync_with_hostfs(
    response_context: ResponseContext,
    msg: SystemCallMessage,
    pending: &mut PendingQueue,
) -> Option<Message> {
    let source_pid: ProcessIdentifier = response_context.source_pid();
    let source: ThreadIdentifier = response_context.source_tid();
    let req: FileSyncRequest = FileSyncRequest::from_bytes(msg.payload);
    let fd: i32 = req.fd;

    if let Some(remote_fd) = ::vfs::fd::vfs_hostfs_remote_fd(fd) {
        if let Err(error) = pending.admit() {
            return Some(build_error(source, error));
        }
        let op_id: ::hostfs_api::OperationId = pending.alloc_op_id();
        if hostfs::send_flush_request(remote_fd, op_id).is_err() {
            return Some(build_error(source, ErrorCode::IoErr));
        }
        if pending
            .insert(
                op_id,
                PendingOp {
                    response_context,
                    source_tid: source,
                    source_pid,
                    kind: PendingOpKind::Flush,
                },
            )
            .is_err()
        {
            return Some(build_error(source, ErrorCode::ResourceBusy));
        }
        return None;
    }

    Some(super::short::handle_fsync(source, msg))
}

pub(crate) fn handle_futimens_with_hostfs(
    response_context: ResponseContext,
    msg: SystemCallMessage,
    pending: &mut PendingQueue,
) -> Option<Message> {
    let source_pid: ProcessIdentifier = response_context.source_pid();
    let source: ThreadIdentifier = response_context.source_tid();
    let request: UpdateFileAccessTimeRequest =
        match UpdateFileAccessTimeRequest::from_bytes(msg.payload) {
            Ok(request) => request,
            Err(error) => return Some(build_error(source, error.code)),
        };

    if let Some(remote_fd) = ::vfs::fd::vfs_hostfs_remote_fd(request.fd) {
        if let Err(error) = pending.admit() {
            return Some(build_error(source, error));
        }
        let op_id: ::hostfs_api::OperationId = pending.alloc_op_id();
        if pending
            .insert(
                op_id,
                PendingOp {
                    response_context,
                    source_tid: source,
                    source_pid,
                    kind: PendingOpKind::UpdateTimes,
                },
            )
            .is_err()
        {
            return Some(build_error(source, ErrorCode::ResourceBusy));
        }
        if hostfs::send_update_times_request(remote_fd, &request.times, op_id).is_err() {
            pending.remove(op_id);
            return Some(build_error(source, ErrorCode::IoErr));
        }
        return None;
    }

    Some(super::short::handle_futimens(source, msg))
}

pub(crate) fn handle_fchmod_with_hostfs(
    response_context: ResponseContext,
    msg: SystemCallMessage,
    pending: &mut PendingQueue,
) -> Option<Message> {
    let source_pid: ProcessIdentifier = response_context.source_pid();
    let source: ThreadIdentifier = response_context.source_tid();
    let req: ::syscall::sys::stat::message::FileChmodRequest =
        ::syscall::sys::stat::message::FileChmodRequest::from_bytes(msg.payload);

    if ::vfs::fd::vfs_resolve(req.fd).is_none() {
        return Some(build_error(source, ErrorCode::BadFile));
    }

    if let Some(remote_fd) = ::vfs::fd::vfs_hostfs_remote_fd(req.fd) {
        if let Err(error) = pending.admit() {
            return Some(build_error(source, error));
        }
        let op_id: ::hostfs_api::OperationId = pending.alloc_op_id();
        if hostfs::send_fchmod_request(remote_fd, req.mode, op_id).is_err() {
            return Some(build_error(source, ErrorCode::IoErr));
        }
        if pending
            .insert(
                op_id,
                PendingOp {
                    response_context,
                    source_tid: source,
                    source_pid,
                    kind: PendingOpKind::Fchmod,
                },
            )
            .is_err()
        {
            return Some(build_error(source, ErrorCode::ResourceBusy));
        }
        return None;
    }

    Some(super::short::handle_fchmod(source, msg))
}

pub(crate) fn handle_ftruncate_with_hostfs(
    response_context: ResponseContext,
    msg: SystemCallMessage,
    pending: &mut PendingQueue,
) -> Option<Message> {
    let source_pid: ProcessIdentifier = response_context.source_pid();
    let source: ThreadIdentifier = response_context.source_tid();
    let req: FileTruncateRequest = FileTruncateRequest::from_bytes(msg.payload);
    let fd: i32 = req.fd;

    // A shared-memory object is resized through its memory object.
    if ::vfs::shm::is_shared_memory(fd) {
        return Some(super::shm::handle_truncate(source, fd, req.length));
    }

    if let Some(remote_fd) = ::vfs::fd::vfs_hostfs_remote_fd(fd) {
        if req.length < 0 {
            return Some(build_error(source, ErrorCode::InvalidArgument));
        }
        if let Err(error) = pending.admit() {
            return Some(build_error(source, error));
        }
        let op_id: ::hostfs_api::OperationId = pending.alloc_op_id();
        if hostfs::send_truncate_request(remote_fd, req.length, op_id).is_err() {
            return Some(build_error(source, ErrorCode::IoErr));
        }
        if pending
            .insert(
                op_id,
                PendingOp {
                    response_context,
                    source_tid: source,
                    source_pid,
                    kind: PendingOpKind::Truncate,
                },
            )
            .is_err()
        {
            return Some(build_error(source, ErrorCode::ResourceBusy));
        }
        return None;
    }

    Some(super::short::handle_ftruncate(source, msg))
}

//==================================================================================================
// HostFs-Aware Read/Write Handlers
//==================================================================================================

pub(crate) fn handle_fchown_with_hostfs(
    response_context: ResponseContext,
    msg: SystemCallMessage,
    pending: &mut PendingQueue,
) -> Option<Message> {
    let source_pid: ProcessIdentifier = response_context.source_pid();
    let source: ThreadIdentifier = response_context.source_tid();
    let req: ::syscall::unistd::message::FileChownRequest =
        ::syscall::unistd::message::FileChownRequest::from_bytes(msg.payload);

    if let Some(remote_fd) = ::vfs::fd::vfs_hostfs_remote_fd(req.fd) {
        if let Err(error) = pending.admit() {
            return Some(build_error(source, error));
        }
        let op_id: ::hostfs_api::OperationId = pending.alloc_op_id();
        if pending
            .insert(
                op_id,
                PendingOp {
                    response_context,
                    source_tid: source,
                    source_pid,
                    kind: PendingOpKind::Chown,
                },
            )
            .is_err()
        {
            return Some(build_error(source, ErrorCode::ResourceBusy));
        }
        if hostfs::send_chown_request(remote_fd, req.owner, req.group, op_id).is_err() {
            pending.remove(op_id);
            return Some(build_error(source, ErrorCode::IoErr));
        }
        return None;
    }

    Some(super::short::handle_fchown(source, msg))
}

pub(crate) fn handle_fstat_with_hostfs(
    response_context: ResponseContext,
    msg: SystemCallMessage,
    pending: &mut PendingQueue,
) -> Option<Vec<Message>> {
    let source: ThreadIdentifier = response_context.source_tid();
    let req: FileStatRequest = FileStatRequest::from_bytes(msg.payload);
    let fd: i32 = req.fd;

    if let Some(remote_fd) = ::vfs::fd::vfs_hostfs_remote_fd(fd) {
        return forward_hostfs_stat(response_context, remote_fd, pending);
    }

    Some(super::long::handle_fstat(source, msg))
}

/// Forwards a stat of an open hostfs descriptor to hostfsd and defers the reply.
///
/// Returns `None` once the request is pending, or the error reply to send immediately.
fn forward_hostfs_stat(
    response_context: ResponseContext,
    remote_fd: i32,
    pending: &mut PendingQueue,
) -> Option<Vec<Message>> {
    let source_pid: ProcessIdentifier = response_context.source_pid();
    let source: ThreadIdentifier = response_context.source_tid();
    if let Err(error) = pending.admit() {
        return Some(vec![build_error(source, error)]);
    }
    let op_id: ::hostfs_api::OperationId = pending.alloc_op_id();
    if hostfs::send_stat_request(remote_fd, op_id).is_err() {
        return Some(vec![build_error(source, ErrorCode::IoErr)]);
    }
    if pending
        .insert(
            op_id,
            PendingOp {
                response_context,
                source_tid: source,
                source_pid,
                kind: PendingOpKind::Stat,
            },
        )
        .is_err()
    {
        return Some(vec![build_error(source, ErrorCode::ResourceBusy)]);
    }
    None
}

pub(crate) fn handle_utimensat_with_hostfs(
    response_context: ResponseContext,
    request: UpdateFileAccessTimeAtRequest,
    pending: &mut PendingQueue,
) -> Option<Vec<Message>> {
    let source_pid = response_context.source_pid();
    let source = response_context.source_tid();
    if request.flag & !atflags::AT_SYMLINK_NOFOLLOW != 0 {
        return Some(vec![build_error(source, ErrorCode::InvalidArgument)]);
    }
    if request.times.iter().all(|time| time.tv_nsec == UTIME_OMIT) {
        return Some(long::handle_utimensat(source, request));
    }
    let resolved = match resolve_path(request.dirfd, &request.path) {
        Ok(resolved) => resolved,
        Err(error) => return Some(vec![build_error(source, error)]),
    };

    let resolved = match resolved {
        RoutedPath::Local(_) => return Some(long::handle_utimensat(source, request)),
        RoutedPath::Host(host) => host,
    };
    if let Err(error) = pending.admit() {
        return Some(vec![build_error(source, error)]);
    }
    let op_id = pending.alloc_op_id();
    if pending
        .insert(
            op_id,
            PendingOp {
                response_context,
                source_tid: source,
                source_pid,
                kind: PendingOpKind::UpdateTimesAt,
            },
        )
        .is_err()
    {
        return Some(vec![build_error(source, ErrorCode::ResourceBusy)]);
    }
    if let Err(error) = hostfs::send_update_times_at_request(
        resolved.host_path(),
        request.flag,
        &request.times,
        op_id,
    ) {
        pending.remove(op_id);
        return Some(vec![build_error(source, error)]);
    }
    None
}

pub(crate) fn handle_fstatat_with_hostfs(
    response_context: ResponseContext,
    request: FileStatAtRequest,
    pending: &mut PendingQueue,
) -> Option<Vec<Message>> {
    let source_pid = response_context.source_pid();
    let source = response_context.source_tid();
    let resolved = match resolve_path(request.dirfd, &request.path) {
        Ok(r) => r,
        Err(e) => return Some(vec![build_error(source, e)]),
    };

    let resolved = match resolved {
        RoutedPath::Local(local) => {
            // A standard-descriptor alias reports its descriptor's metadata, which only hostfsd
            // has for a host-backed descriptor.
            if let Some(remote_fd) = ::vfs::fd::vfs_descriptor_alias_hostfs_remote_fd(&local) {
                return forward_hostfs_stat(response_context, remote_fd, pending);
            }
            return Some(long::handle_fstatat(source, local));
        },
        RoutedPath::Host(host) => host,
    };
    // Both stat modes are supported over hostfs. No-follow (`AT_SYMLINK_NOFOLLOW`)
    // maps to a path-based lstat; following stat (the default for `stat(2)`) maps to
    // a path-based following stat. Both reuse the same response wire format
    // (`LstatResponse`) and completion path (`complete_lstat`); only the host-side
    // resolution differs (no-follow vs follow of the final component).
    let no_follow = request.flag & atflags::AT_SYMLINK_NOFOLLOW != 0;
    if let Err(error) = pending.admit() {
        return Some(vec![build_error(source, error)]);
    }
    let op_id = pending.alloc_op_id();
    let (send_result, kind) = if no_follow {
        (hostfs::send_lstat_request(resolved.host_path(), op_id), PendingOpKind::Lstat)
    } else {
        (hostfs::send_pathstat_request(resolved.host_path(), op_id), PendingOpKind::PathStat)
    };
    match send_result {
        Ok(()) => {
            if pending
                .insert(
                    op_id,
                    PendingOp {
                        response_context,
                        source_tid: source,
                        source_pid,
                        kind,
                    },
                )
                .is_err()
            {
                return Some(vec![build_error(source, ErrorCode::ResourceBusy)]);
            }
            None
        },
        Err(e) => Some(vec![build_error(source, e)]),
    }
}

/// hostfs-aware `statvfs`.
///
/// The statistics of a path routed to hostfsd, or of a standard-descriptor alias of a host
/// descriptor, are those of the host filesystem, so the request is forwarded to hostfsd. Other
/// paths are served by the local VFS.
pub(crate) fn handle_statvfs_with_hostfs(
    response_context: ResponseContext,
    request: FileSystemStatAtRequest,
    pending: &mut PendingQueue,
) -> Option<Vec<Message>> {
    let source: ThreadIdentifier = response_context.source_tid();
    match resolve_path(request.dirfd, &request.path) {
        Ok(RoutedPath::Local(local)) => {
            match ::vfs::fd::vfs_descriptor_alias_hostfs_remote_fd(&local) {
                Some(remote_fd) => forward_hostfs_statvfs(response_context, pending, |op_id| {
                    hostfs::send_statvfs_request(remote_fd, op_id)
                }),
                None => Some(long::handle_statvfs(source, local)),
            }
        },
        Ok(RoutedPath::Host(host)) => forward_hostfs_statvfs(response_context, pending, |op_id| {
            hostfs::send_path_statvfs_request(host.host_path(), op_id)
        }),
        Err(error) => Some(vec![build_error(source, error)]),
    }
}

/// hostfs-aware `fstatvfs`.
///
/// The statistics of a host descriptor are those of the host filesystem, so the request is
/// forwarded to hostfsd.
pub(crate) fn handle_fstatvfs_with_hostfs(
    response_context: ResponseContext,
    msg: SystemCallMessage,
    pending: &mut PendingQueue,
) -> Option<Vec<Message>> {
    let req: FileSystemStatRequest = FileSystemStatRequest::from_bytes(msg.payload);
    match ::vfs::fd::vfs_hostfs_remote_fd(req.fd) {
        Some(remote_fd) => forward_hostfs_statvfs(response_context, pending, |op_id| {
            hostfs::send_statvfs_request(remote_fd, op_id)
        }),
        None => Some(long::handle_fstatvfs(response_context.source_tid(), msg)),
    }
}

/// Forwards a file-system statistics request to hostfsd with `send`, and defers the reply.
///
/// Returns `None` once the request is pending, or the error reply to send immediately.
fn forward_hostfs_statvfs(
    response_context: ResponseContext,
    pending: &mut PendingQueue,
    send: impl FnOnce(::hostfs_api::OperationId) -> Result<(), ErrorCode>,
) -> Option<Vec<Message>> {
    let source: ThreadIdentifier = response_context.source_tid();
    if let Err(error) = pending.admit() {
        return Some(vec![build_error(source, error)]);
    }
    let op_id: ::hostfs_api::OperationId = pending.alloc_op_id();
    if let Err(error) = send(op_id) {
        return Some(vec![build_error(source, error)]);
    }
    let op: PendingOp = PendingOp {
        response_context,
        source_tid: source,
        source_pid: response_context.source_pid(),
        kind: PendingOpKind::StatVfs,
    };
    if pending.insert(op_id, op).is_err() {
        return Some(vec![build_error(source, ErrorCode::ResourceBusy)]);
    }
    None
}

/// hostfs-aware `chdir`.
///
/// For a target under the hostfs mount, forwards a path-based stat to hostfsd and
/// defers (returns `None`); the completion (`complete_chdir`) sets the cwd when the
/// target is a directory and returns `ENOTDIR` otherwise. Non-hostfs targets fall
/// through to the local VFS handler, which validates against the FAT mount table.
pub(crate) fn handle_chdir_with_hostfs(
    response_context: ResponseContext,
    request: ChangeDirectoryRequest,
    pending: &mut PendingQueue,
) -> Option<Vec<Message>> {
    let source_pid = response_context.source_pid();
    let source = response_context.source_tid();
    let resolved = match resolve_path(AT_FDCWD, &request.path) {
        Ok(r) => r,
        Err(e) => return Some(vec![build_error(source, e)]),
    };

    let resolved = match resolved {
        RoutedPath::Local(_) => return Some(long::handle_chdir(source, request)),
        RoutedPath::Host(host) => host,
    };
    if let Err(error) = pending.admit() {
        return Some(vec![build_error(source, error)]);
    }
    let op_id = pending.alloc_op_id();
    match hostfs::send_pathstat_request(resolved.host_path(), op_id) {
        Ok(()) => {
            if pending
                .insert(
                    op_id,
                    PendingOp {
                        response_context,
                        source_tid: source,
                        source_pid,
                        kind: PendingOpKind::Chdir { path: resolved },
                    },
                )
                .is_err()
            {
                return Some(vec![build_error(source, ErrorCode::ResourceBusy)]);
            }
            None
        },
        Err(e) => Some(vec![build_error(source, e)]),
    }
}

/// hostfs-aware `fchdir`.
///
/// The working directory of a hostfs directory descriptor is the current path of the directory,
/// which only hostfsd knows, as the directory follows renames: asks hostfsd for that path and
/// defers (returns `None`); the completion (`complete_fchdir`) commits it. Other descriptors fall
/// through to the local VFS handler.
pub(crate) fn handle_fchdir_with_hostfs(
    response_context: ResponseContext,
    msg: SystemCallMessage,
    pending: &mut PendingQueue,
) -> Option<Message> {
    let source: ThreadIdentifier = response_context.source_tid();
    let req: FileChdirRequest = FileChdirRequest::from_bytes(msg.payload);
    let Some(remote_fd) = ::vfs::fd::vfs_hostfs_search_directory(req.fd) else {
        return Some(super::short::handle_fchdir(source, msg));
    };
    if let Err(error) = pending.admit() {
        return Some(build_error(source, error));
    }
    let op_id: ::hostfs_api::OperationId = pending.alloc_op_id();
    let op: PendingOp = PendingOp {
        response_context,
        source_tid: source,
        source_pid: response_context.source_pid(),
        kind: PendingOpKind::Fchdir,
    };
    if pending.insert(op_id, op).is_err() {
        return Some(build_error(source, ErrorCode::ResourceBusy));
    }
    if let Err(error) = hostfs::send_directory_path_request(remote_fd, op_id) {
        pending.remove(op_id);
        return Some(build_error(source, error));
    }
    None
}

pub(crate) fn handle_read_with_hostfs(
    response_context: ResponseContext,
    msg: SystemCallMessage,
    pending: &mut PendingQueue,
    console_wait: &mut ConsoleWaitTable,
    pipe_wait: &mut PipeWaitTable,
) -> Option<Message> {
    let source_pid: ProcessIdentifier = response_context.source_pid();
    let source_tid: ThreadIdentifier = response_context.source_tid();
    let req: ReadRequest = ReadRequest::from_bytes(msg.payload);
    let fd: i32 = req.fd;

    if let Ok((readable, _)) = ::vfs::fd::vfs_terminal_access(fd) {
        return super::readwrite::handle_console_read(
            response_context,
            fd,
            readable,
            req.count as usize,
            console_wait,
        );
    }

    // Pseudo-terminal: served by the pipe handler on the channel of the queue that it reads.
    if let Some((read_channel, _)) = ::vfs::fd::vfs_pty_channels(fd) {
        return super::pipe::handle_pipe_read(
            response_context,
            fd,
            req.count as usize,
            false,
            read_channel,
            pipe_wait,
        );
    }

    // Pipe read end: served by the pipe handler (which may park the caller).
    if let Some((pipe_id, is_write)) = ::vfs::fd::vfs_pipe_id(fd) {
        return super::pipe::handle_pipe_read(
            response_context,
            fd,
            req.count as usize,
            is_write,
            pipe_id,
            pipe_wait,
        );
    }

    if let Some(remote_fd) = ::vfs::fd::vfs_hostfs_remote_fd(fd) {
        let (readable, _): (bool, bool) = hostfs_access(fd);
        if !readable {
            return prepare_read_error(response_context, ErrorCode::BadFile);
        }
        if let Err(error) = pending.admit() {
            return prepare_read_error(response_context, error);
        }
        if pending.has_active_io(remote_fd) {
            return prepare_read_error(response_context, ErrorCode::OperationAlreadyInProgress);
        }
        let op_id: ::hostfs_api::OperationId = pending.alloc_op_id();
        let count: usize = req.count as usize;
        let buf_size: usize = count.min(::hostfs_api::MAX_INLINE_READ_DATA);
        let offset: i64 = match ::vfs::fd::vfs_lseek(fd, 0, SEEK_CUR) {
            Ok(offset) => offset,
            Err(error) => {
                return prepare_read_error(response_context, fat32_to_error_code(&error));
            },
        };
        if hostfs::send_read_request(remote_fd, buf_size, offset, op_id).is_err() {
            return prepare_read_error(response_context, ErrorCode::IoErr);
        }
        if pending
            .insert(
                op_id,
                PendingOp {
                    response_context,
                    source_tid,
                    source_pid,
                    kind: PendingOpKind::Read {
                        count: buf_size,
                        fd,
                        remote_fd,
                        offset,
                        response: None,
                        delivery_error: None,
                        delivery_retries: 0,
                    },
                },
            )
            .is_err()
        {
            return prepare_read_error(response_context, ErrorCode::ResourceBusy);
        }
        return None;
    }

    super::readwrite::handle_read(response_context, msg)
}

pub(crate) fn handle_write_with_hostfs(
    response_context: ResponseContext,
    msg: SystemCallMessage,
    pending: &mut PendingQueue,
    pipe_wait: &mut PipeWaitTable,
) -> Option<Message> {
    let source_pid: ProcessIdentifier = response_context.source_pid();
    let source_tid: ThreadIdentifier = response_context.source_tid();
    let req: WriteRequest = WriteRequest::from_bytes(msg.payload);
    let fd: i32 = req.fd;

    if let Ok((_, writable)) = ::vfs::fd::vfs_terminal_access(fd) {
        return super::readwrite::handle_terminal_write(response_context, msg, writable);
    }

    // Pseudo-terminal: served by the pipe handler on the channel of the queue that it writes.
    if let Some((_, write_channel)) = ::vfs::fd::vfs_pty_channels(fd) {
        return super::pipe::handle_pipe_write(
            response_context,
            fd,
            req.count as usize,
            true,
            write_channel,
            pipe_wait,
        );
    }

    // Pipe write end: served by the pipe handler (which may park the caller).
    if let Some((pipe_id, is_write)) = ::vfs::fd::vfs_pipe_id(fd) {
        return super::pipe::handle_pipe_write(
            response_context,
            fd,
            req.count as usize,
            is_write,
            pipe_id,
            pipe_wait,
        );
    }

    if let Some(remote_fd) = ::vfs::fd::vfs_hostfs_remote_fd(fd) {
        let count: usize = req.count as usize;
        let buf_size: usize = count.min(::hostfs_api::MAX_INLINE_WRITE_DATA);
        let mut buf: [u8; ::hostfs_api::MAX_INLINE_WRITE_DATA] =
            [0u8; ::hostfs_api::MAX_INLINE_WRITE_DATA];

        // Pull the data from the caller BEFORE sending the IKC request.
        match ::sys::kcall::ipc::__kcall_pull_tagged_timed(
            source_pid,
            source_tid,
            &mut buf[..buf_size],
            response_context.request_id(),
            Some(BULK_REQUEST_TIMEOUT),
        ) {
            Ok(pulled) => {
                let write_len: usize = pulled.min(buf_size);
                let (_, writable): (bool, bool) = hostfs_access(fd);
                if !writable {
                    return Some(build_error(source_tid, ErrorCode::BadFile));
                }
                if let Err(error) = pending.admit() {
                    return Some(build_error(source_tid, error));
                }
                if pending.has_active_io(remote_fd) {
                    return Some(build_error(source_tid, ErrorCode::OperationAlreadyInProgress));
                }
                let offset: i64 = match ::vfs::fd::vfs_lseek(fd, 0, SEEK_CUR) {
                    Ok(offset) => offset,
                    Err(error) => {
                        return Some(build_error(source_tid, fat32_to_error_code(&error)));
                    },
                };
                // A write through a descriptor with `O_APPEND`, which `open()` or `F_SETFL` set,
                // goes to the end of the file, which only hostfsd knows, so it is sent without an
                // offset, and hostfsd appends it. The virtual offset then moves to the end of the
                // file that it reports.
                let request_offset: i64 = if ::vfs::fd::vfs_get_status_flags(fd) & O_APPEND != 0 {
                    -1
                } else {
                    offset
                };
                let op_id: ::hostfs_api::OperationId = pending.alloc_op_id();
                if hostfs::send_write_request(remote_fd, &buf[..write_len], request_offset, op_id)
                    .is_err()
                {
                    return Some(build_error(source_tid, ErrorCode::IoErr));
                }
                if pending
                    .insert(
                        op_id,
                        PendingOp {
                            response_context,
                            source_tid,
                            source_pid,
                            kind: PendingOpKind::Write {
                                fd,
                                remote_fd,
                                offset,
                            },
                        },
                    )
                    .is_err()
                {
                    return Some(build_error(source_tid, ErrorCode::ResourceBusy));
                }
                return None;
            },
            Err(e) if e.code == ErrorCode::OperationTimedOut => {
                super::log_dropped_write(
                    "hostfs write",
                    response_context,
                    fd,
                    BULK_REQUEST_TIMEOUT,
                );
                return None;
            },
            Err(e) => {
                ::syslog::error!("hostfs write: pull failed (error={:?})", e);
                return Some(build_error(source_tid, ErrorCode::IoErr));
            },
        }
    }

    super::readwrite::handle_write(response_context, msg)
}

//==================================================================================================
// HostFs-Aware Positional Read/Write Handlers
//==================================================================================================

// The caller of `pread()` stops at a reply that does not fill its request, as at the end of the
// file, so one hostfs read must be able to fill the inline buffer of a reply.
const _: () = assert!(::hostfs_api::MAX_INLINE_READ_DATA >= PartialReadResponse::BUFFER_SIZE);

/// Handles a `pread()` with hostfs awareness.
///
/// A positional read of a hostfs descriptor is forwarded to hostfsd at the offset of the request.
/// It neither uses nor changes the file offset, so, unlike a `read()`, it does not wait for the
/// reads, writes, and seeks of the descriptor. Other descriptors are read by the local VFS.
///
/// Returns `None` once the request is pending: the main event loop sends the reply, which carries
/// the data inline, when hostfsd answers.
pub(crate) fn handle_pread_with_hostfs(
    response_context: ResponseContext,
    msg: SystemCallMessage,
    pending: &mut PendingQueue,
) -> Option<Message> {
    let source_tid: ThreadIdentifier = response_context.source_tid();
    let req: PartialReadRequest = PartialReadRequest::from_bytes(msg.payload);
    let Some(remote_fd) = ::vfs::fd::vfs_hostfs_remote_fd(req.fd) else {
        return Some(super::readwrite::handle_pread(source_tid, msg));
    };
    let (readable, _): (bool, bool) = hostfs_access(req.fd);
    if !readable {
        return Some(build_error(source_tid, ErrorCode::BadFile));
    }
    // hostfsd fails reads of directories with a generic error, which maps to `EPERM`.
    if ::vfs::fd::vfs_hostfs_readdir_offset(req.fd).is_some() {
        return Some(build_error(source_tid, ErrorCode::IsDirectory));
    }
    // hostfsd reads a negative offset as the position of its own handle.
    let offset: i64 = req.offset;
    if offset < 0 {
        return Some(build_error(source_tid, ErrorCode::InvalidArgument));
    }
    let count: usize = (req.count as usize).min(PartialReadResponse::BUFFER_SIZE);
    forward_positional_io(
        response_context,
        pending,
        PendingOpKind::PartialRead { count },
        |op_id| hostfs::send_read_request(remote_fd, count, offset, op_id),
    )
}

/// Handles a `pwrite()` with hostfs awareness.
///
/// A positional write of a hostfs descriptor is forwarded to hostfsd at the offset of the request,
/// with as many bytes as one hostfs write carries: the caller writes the rest with further
/// requests. As for `pread()`, the file offset is neither used nor changed. Other descriptors are
/// written by the local VFS.
///
/// Returns `None` once the request is pending: the main event loop replies when hostfsd answers.
pub(crate) fn handle_pwrite_with_hostfs(
    response_context: ResponseContext,
    msg: SystemCallMessage,
    pending: &mut PendingQueue,
) -> Option<Message> {
    let source_tid: ThreadIdentifier = response_context.source_tid();
    let req: PartialWriteRequest = PartialWriteRequest::from_bytes(msg.payload);
    let Some(remote_fd) = ::vfs::fd::vfs_hostfs_remote_fd(req.fd) else {
        return Some(super::readwrite::handle_pwrite(source_tid, msg));
    };
    let (_, writable): (bool, bool) = hostfs_access(req.fd);
    if !writable {
        return Some(build_error(source_tid, ErrorCode::BadFile));
    }
    // hostfsd reads a negative offset as the position of its own handle.
    let offset: i64 = req.offset;
    if offset < 0 {
        return Some(build_error(source_tid, ErrorCode::InvalidArgument));
    }
    let count: usize = (req.count as usize).min(PartialWriteRequest::BUFFER_SIZE);
    let data: &[u8] = &req.buffer[..count];
    forward_positional_io(response_context, pending, PendingOpKind::PartialWrite, |op_id| {
        hostfs::send_write_request(remote_fd, data, offset, op_id)
    })
}

/// Returns whether hostfs descriptor `fd` permits reads and writes, respectively.
///
/// hostfsd reports the `EBADF` of an I/O through a host handle that does not permit it as a generic
/// failure, which maps to `EPERM`, and a write through a descriptor of a read-only mount as `EROFS`,
/// so every read and write, positional or not, checks the access mode of the open file description
/// before it forwards a request, and fails with `EBADF`, as on the local file systems.
fn hostfs_access(fd: i32) -> (bool, bool) {
    match ::vfs::fd::vfs_get_status_flags(fd) & file_access_mode::O_ACCMODE {
        file_access_mode::O_RDONLY => (true, false),
        file_access_mode::O_WRONLY => (false, true),
        file_access_mode::O_RDWR => (true, true),
        // `O_EXEC` and `O_SEARCH` permit neither.
        _ => (false, false),
    }
}

/// Forwards a positional read or write of a hostfs descriptor with `send`, and defers its reply.
///
/// The pending entry is reserved before the request is sent, so that the reply always finds it.
/// Returns `None` once the request is pending, or the error reply to send immediately.
fn forward_positional_io(
    response_context: ResponseContext,
    pending: &mut PendingQueue,
    kind: PendingOpKind,
    send: impl FnOnce(::hostfs_api::OperationId) -> Result<(), ErrorCode>,
) -> Option<Message> {
    let source_tid: ThreadIdentifier = response_context.source_tid();
    if let Err(error) = pending.admit() {
        return Some(build_error(source_tid, error));
    }
    let op_id: ::hostfs_api::OperationId = pending.alloc_op_id();
    let op: PendingOp = PendingOp {
        response_context,
        source_tid,
        source_pid: response_context.source_pid(),
        kind,
    };
    if let Err(error) = pending.insert(op_id, op) {
        return Some(build_error(source_tid, error));
    }
    if let Err(error) = send(op_id) {
        pending.remove(op_id);
        return Some(build_error(source_tid, error));
    }
    None
}

//==================================================================================================
// HostFs-Aware Long Request Handlers (path-based operations)
//==================================================================================================

use ::syscall::{
    dirent::message::GetDirectoryEntriesRequest,
    fcntl::message::{
        OpenAtRequest,
        RenameAtRequest,
        UnlinkAtRequest,
    },
    sys::{
        stat::message::{
            FileChmodAtRequest,
            FileStatAtRequest,
            FileStatRequest,
            MakeDirectoryAtRequest,
            UpdateFileAccessTimeAtRequest,
            UpdateFileAccessTimeRequest,
        },
        statvfs::message::{
            FileSystemStatAtRequest,
            FileSystemStatRequest,
        },
    },
    unistd::message::{
        FileAccessAtRequest,
        FileChownAtRequest,
        LinkAtRequest,
        ReadLinkAtRequest,
        SymbolicLinkAtRequest,
    },
};
use ::vfs::{
    fd::vfs_apply_umask,
    path::vfs_resolve_path,
};
use alloc::{
    vec,
    vec::Vec,
};

use super::long;

/// Anchors once for sidechannel routing, leaving component interpretation to the selected backend.
///
/// A relative path on a hostfs directory descriptor goes to hostfsd with the remote descriptor of
/// the directory, so that hostfsd resolves it from the directory, wherever a rename took it, rather
/// than from the guest path that the descriptor was opened with, which only routes the request.
fn resolve_path(dirfd: i32, path: &str) -> Result<RoutedPath, ErrorCode> {
    let guest = vfs_resolve_path(dirfd, path).map_err(|error| fat32_to_error_code(&error))?;
    match hostfs::route_path(guest)? {
        RoutedPath::Host(host) if dirfd != AT_FDCWD && !path.starts_with('/') => {
            match ::vfs::fd::vfs_hostfs_remote_fd(dirfd) {
                Some(base) => host
                    .at(base, path)
                    .map(RoutedPath::Host)
                    .map_err(|_| ErrorCode::InvalidArgument),
                None => Ok(RoutedPath::Host(host)),
            }
        },
        routed => Ok(routed),
    }
}

/// Handles getdents with hostfs awareness.
///
/// If the FD is backed by hostfs, the directory listing is served by an async sweep:
/// hostfsd returns one entry per IKC round-trip, so a single `getdents` call issues
/// repeated readdir requests (under one op_id) until the requested entry count is
/// reached or the directory is exhausted. The per-FD iteration cursor is persisted in
/// the VFS handle so successive `getdents` calls resume where the previous one stopped.
///
/// # Concurrency
///
/// Like POSIX `readdir`, concurrent directory reads on a *shared* FD are unspecified:
/// the per-FD cursor advances only when a sweep completes, so two overlapping
/// `getdents` calls on the same FD may observe duplicated or skipped entries. Programs
/// must not share a directory FD across threads doing simultaneous reads.
///
/// Returns `None` when the request was forwarded to hostfsd (the response is sent later
/// from the event loop). Non-hostfs FDs fall through to the synchronous VFS handler.
pub(crate) fn handle_getdents_with_hostfs(
    response_context: ResponseContext,
    msg: SystemCallMessage,
    pending: &mut PendingQueue,
) -> Option<Vec<Message>> {
    let source_pid: ProcessIdentifier = response_context.source_pid();
    let source: ThreadIdentifier = response_context.source_tid();
    let req: GetDirectoryEntriesRequest = GetDirectoryEntriesRequest::from_bytes(msg.payload);
    let fd: i32 = req.fd;

    if let Some(remote_fd) = ::vfs::fd::vfs_hostfs_remote_fd(fd) {
        // Reject getdents on hostfs non-directory FDs (e.g. regular files). The cursor
        // accessor returns `Some(_)` only for hostfs directory handles, so a `None`
        // here means the FD is a hostfs file. Fail rather than forward to hostfsd (which
        // would look like an empty directory). `InvalidDirectory` (ENOTDIR) is the
        // POSIX-correct error for `getdents` on a non-directory; note this differs from
        // the non-hostfs FAT path, which surfaces `InvalidArgument` for the same case.
        let Some(start_offset) = ::vfs::fd::vfs_hostfs_readdir_offset(fd) else {
            return Some(vec![build_error(source, ErrorCode::InvalidDirectory)]);
        };
        let count: usize = req.count as usize;
        if count == 0 {
            return Some(vec![build_error(source, ErrorCode::InvalidArgument)]);
        }
        // Do not trust the guest-supplied count: cap it to the protocol maximum so a
        // malformed request cannot drive an unbounded sweep.
        if count > GetDirectoryEntriesRequest::MAX_ENTRIES {
            return Some(vec![build_error(source, ErrorCode::TooBig)]);
        }
        if let Err(error) = pending.admit() {
            return Some(vec![build_error(source, error)]);
        }
        let op_id: ::hostfs_api::OperationId = pending.alloc_op_id();
        if hostfs::send_readdir_request(remote_fd, start_offset, op_id).is_err() {
            return Some(vec![build_error(source, ErrorCode::IoErr)]);
        }
        if pending
            .insert(
                op_id,
                PendingOp {
                    response_context,
                    source_tid: source,
                    source_pid,
                    kind: PendingOpKind::Getdents {
                        remote_fd,
                        guest_fd: fd,
                        next_offset: start_offset,
                        target_count: count,
                        entries: alloc::vec::Vec::new(),
                    },
                },
            )
            .is_err()
        {
            return Some(vec![build_error(source, ErrorCode::ResourceBusy)]);
        }
        return None;
    }

    Some(super::long::handle_getdents(source, msg))
}

pub(crate) fn handle_fchownat_with_hostfs(
    response_context: ResponseContext,
    request: FileChownAtRequest,
    pending: &mut PendingQueue,
) -> Option<Vec<Message>> {
    let source_pid = response_context.source_pid();
    let source = response_context.source_tid();
    let resolved = match resolve_path(request.dirfd, &request.path) {
        Ok(resolved) => resolved,
        Err(e) => return Some(vec![build_error(source, e)]),
    };

    let resolved = match resolved {
        RoutedPath::Local(_) => return Some(long::handle_fchownat(source, request)),
        RoutedPath::Host(host) => host,
    };
    if let Err(error) = pending.admit() {
        return Some(vec![build_error(source, error)]);
    }
    let op_id = pending.alloc_op_id();
    if pending
        .insert(
            op_id,
            PendingOp {
                response_context,
                source_tid: source,
                source_pid,
                kind: PendingOpKind::ChownAt,
            },
        )
        .is_err()
    {
        return Some(vec![build_error(source, ErrorCode::ResourceBusy)]);
    }
    if let Err(e) = hostfs::send_chownat_request(
        resolved.host_path(),
        request.owner,
        request.group,
        request.flag,
        op_id,
    ) {
        pending.remove(op_id);
        return Some(vec![build_error(source, e)]);
    }
    None
}

pub(crate) fn handle_openat_with_hostfs(
    response_context: ResponseContext,
    mut request: OpenAtRequest,
    pending: &mut PendingQueue,
) -> Option<Vec<Message>> {
    let source_pid = response_context.source_pid();
    let source = response_context.source_tid();
    request.mode = vfs_apply_umask(request.mode);
    let resolved = match resolve_path(request.dirfd, &request.pathname) {
        Ok(r) => r,
        Err(e) => return Some(vec![build_error(source, e)]),
    };

    let resolved = match resolved {
        RoutedPath::Local(local) => return Some(long::handle_openat(source, local, request.flags)),
        RoutedPath::Host(host) => host,
    };
    if let Err(error) = pending.admit() {
        return Some(vec![build_error(source, error)]);
    }
    let op_id = pending.alloc_op_id();
    match hostfs::send_open_request(resolved.host_path(), request.flags, request.mode, op_id) {
        Ok(()) => {
            if pending
                .insert(
                    op_id,
                    PendingOp {
                        response_context,
                        source_tid: source,
                        source_pid,
                        kind: PendingOpKind::Open {
                            path: resolved,
                            flags: request.flags,
                        },
                    },
                )
                .is_err()
            {
                return Some(vec![build_error(source, ErrorCode::ResourceBusy)]);
            }
            None
        },
        Err(e) => Some(vec![build_error(source, e)]),
    }
}

pub(crate) fn handle_renameat_with_hostfs(
    response_context: ResponseContext,
    request: RenameAtRequest,
    pending: &mut PendingQueue,
) -> Option<Vec<Message>> {
    let source_pid = response_context.source_pid();
    let source = response_context.source_tid();
    let old_resolved = match resolve_path(request.olddirfd, &request.oldpath) {
        Ok(r) => r,
        Err(e) => return Some(vec![build_error(source, e)]),
    };
    let new_resolved = match resolve_path(request.newdirfd, &request.newpath) {
        Ok(r) => r,
        Err(e) => return Some(vec![build_error(source, e)]),
    };
    let (old_resolved, new_resolved) = match (old_resolved, new_resolved) {
        (RoutedPath::Local(old), RoutedPath::Local(new)) => {
            return Some(long::handle_renameat(source, old, new));
        },
        (RoutedPath::Host(old), RoutedPath::Host(new)) => (old, new),
        (RoutedPath::Local(_), RoutedPath::Host(_))
        | (RoutedPath::Host(_), RoutedPath::Local(_)) => {
            return Some(vec![build_error(source, ErrorCode::OperationNotSupported)]);
        },
    };
    if let Err(error) = pending.admit() {
        return Some(vec![build_error(source, error)]);
    }
    let op_id = pending.alloc_op_id();
    match hostfs::send_rename_request(old_resolved.host_path(), new_resolved.host_path(), op_id) {
        Ok(()) => {
            if pending
                .insert(
                    op_id,
                    PendingOp {
                        response_context,
                        source_tid: source,
                        source_pid,
                        kind: PendingOpKind::Rename,
                    },
                )
                .is_err()
            {
                return Some(vec![build_error(source, ErrorCode::ResourceBusy)]);
            }
            None
        },
        Err(e) => Some(vec![build_error(source, e)]),
    }
}

pub(crate) fn handle_unlinkat_with_hostfs(
    response_context: ResponseContext,
    request: UnlinkAtRequest,
    pending: &mut PendingQueue,
) -> Option<Vec<Message>> {
    let source_pid = response_context.source_pid();
    let source = response_context.source_tid();
    let resolved = match resolve_path(request.dirfd, &request.pathname) {
        Ok(r) => r,
        Err(e) => return Some(vec![build_error(source, e)]),
    };

    let resolved = match resolved {
        RoutedPath::Local(local) => {
            return Some(long::handle_unlinkat(source, local, request.flags));
        },
        RoutedPath::Host(host) => host,
    };
    if let Err(error) = pending.admit() {
        return Some(vec![build_error(source, error)]);
    }
    let op_id = pending.alloc_op_id();
    let is_rmdir = (request.flags & atflags::AT_REMOVEDIR) != 0;
    let result = if is_rmdir {
        hostfs::send_rmdir_request(resolved.host_path(), op_id)
    } else {
        hostfs::send_unlink_request(resolved.host_path(), op_id)
    };
    match result {
        Ok(()) => {
            let kind = if is_rmdir {
                PendingOpKind::Rmdir
            } else {
                PendingOpKind::Unlink
            };
            if pending
                .insert(
                    op_id,
                    PendingOp {
                        response_context,
                        source_tid: source,
                        source_pid,
                        kind,
                    },
                )
                .is_err()
            {
                return Some(vec![build_error(source, ErrorCode::ResourceBusy)]);
            }
            None
        },
        Err(e) => Some(vec![build_error(source, e)]),
    }
}

pub(crate) fn handle_mkdirat_with_hostfs(
    response_context: ResponseContext,
    mut request: MakeDirectoryAtRequest,
    pending: &mut PendingQueue,
) -> Option<Vec<Message>> {
    let source_pid = response_context.source_pid();
    let source = response_context.source_tid();
    request.mode = vfs_apply_umask(request.mode);
    let resolved = match resolve_path(request.dirfd, &request.pathname) {
        Ok(r) => r,
        Err(e) => return Some(vec![build_error(source, e)]),
    };

    let resolved = match resolved {
        RoutedPath::Local(local) => return Some(long::handle_mkdirat(source, local)),
        RoutedPath::Host(host) => host,
    };
    if let Err(error) = pending.admit() {
        return Some(vec![build_error(source, error)]);
    }
    let op_id = pending.alloc_op_id();
    match hostfs::send_mkdir_request(resolved.host_path(), request.mode, op_id) {
        Ok(()) => {
            if pending
                .insert(
                    op_id,
                    PendingOp {
                        response_context,
                        source_tid: source,
                        source_pid,
                        kind: PendingOpKind::Mkdir,
                    },
                )
                .is_err()
            {
                return Some(vec![build_error(source, ErrorCode::ResourceBusy)]);
            }
            None
        },
        Err(e) => Some(vec![build_error(source, e)]),
    }
}

pub(crate) fn handle_fchmodat_with_hostfs(
    response_context: ResponseContext,
    request: FileChmodAtRequest,
    pending: &mut PendingQueue,
) -> Option<Vec<Message>> {
    let source_pid = response_context.source_pid();
    let source = response_context.source_tid();
    let resolved = match resolve_path(request.dirfd, &request.path) {
        Ok(path) => path,
        Err(error) => return Some(vec![build_error(source, error)]),
    };

    let resolved = match resolved {
        RoutedPath::Local(_) => return Some(long::handle_fchmodat(source, request)),
        RoutedPath::Host(host) => host,
    };
    if request.flag != 0 && request.flag != atflags::AT_SYMLINK_NOFOLLOW {
        return Some(vec![build_error(source, ErrorCode::InvalidArgument)]);
    }
    if let Err(error) = pending.admit() {
        return Some(vec![build_error(source, error)]);
    }
    let op_id = pending.alloc_op_id();
    if let Err(error) =
        hostfs::send_chmod_request(resolved.host_path(), request.mode, request.flag, op_id)
    {
        return Some(vec![build_error(source, error)]);
    }
    if pending
        .insert(
            op_id,
            PendingOp {
                response_context,
                source_tid: source,
                source_pid,
                kind: PendingOpKind::Chmod,
            },
        )
        .is_err()
    {
        return Some(vec![build_error(source, ErrorCode::ResourceBusy)]);
    }
    None
}

pub(crate) fn handle_faccessat_with_hostfs(
    response_context: ResponseContext,
    request: FileAccessAtRequest,
    pending: &mut PendingQueue,
) -> Option<Vec<Message>> {
    let source_pid = response_context.source_pid();
    let source = response_context.source_tid();
    let resolved = match resolve_path(request.dirfd, &request.path) {
        Ok(path) => path,
        Err(error) => return Some(vec![build_error(source, error)]),
    };

    let resolved = match resolved {
        RoutedPath::Local(_) => return Some(long::handle_faccessat(source, request)),
        RoutedPath::Host(host) => host,
    };
    const VALID_MODES: i32 = access_mode::R_OK | access_mode::W_OK | access_mode::X_OK;
    const VALID_FLAGS: i32 = atflags::AT_EACCESS | atflags::AT_SYMLINK_NOFOLLOW;
    if request.mode & !VALID_MODES != 0 || request.flag & !VALID_FLAGS != 0 {
        return Some(vec![build_error(source, ErrorCode::InvalidArgument)]);
    }
    if let Err(error) = pending.admit() {
        return Some(vec![build_error(source, error)]);
    }
    let op_id = pending.alloc_op_id();
    if let Err(error) =
        hostfs::send_access_request(resolved.host_path(), request.mode, request.flag, op_id)
    {
        return Some(vec![build_error(source, error)]);
    }
    if pending
        .insert(
            op_id,
            PendingOp {
                response_context,
                source_tid: source,
                source_pid,
                kind: PendingOpKind::Access,
            },
        )
        .is_err()
    {
        return Some(vec![build_error(source, ErrorCode::ResourceBusy)]);
    }
    None
}

pub(crate) fn handle_symlinkat_with_hostfs(
    response_context: ResponseContext,
    request: SymbolicLinkAtRequest,
    pending: &mut PendingQueue,
) -> Option<Vec<Message>> {
    let source_pid = response_context.source_pid();
    let source = response_context.source_tid();
    // Routing key is `linkpath` (where the symlink will live). `target` is an opaque
    // string stored verbatim by the host and intentionally not consulted here.
    let resolved = match resolve_path(request.dirfd, &request.linkpath) {
        Ok(r) => r,
        Err(e) => return Some(vec![build_error(source, e)]),
    };

    let resolved = match resolved {
        RoutedPath::Local(_) => return Some(long::handle_symlinkat(source, request)),
        RoutedPath::Host(host) => host,
    };
    if let Err(error) = pending.admit() {
        return Some(vec![build_error(source, error)]);
    }
    let op_id = pending.alloc_op_id();
    match hostfs::send_symlink_request(&request.target, resolved.host_path(), op_id) {
        Ok(()) => {
            if pending
                .insert(
                    op_id,
                    PendingOp {
                        response_context,
                        source_tid: source,
                        source_pid,
                        kind: PendingOpKind::Symlink,
                    },
                )
                .is_err()
            {
                return Some(vec![build_error(source, ErrorCode::ResourceBusy)]);
            }
            None
        },
        Err(e) => Some(vec![build_error(source, e)]),
    }
}

pub(crate) fn handle_linkat_with_hostfs(
    response_context: ResponseContext,
    request: LinkAtRequest,
    pending: &mut PendingQueue,
) -> Option<Vec<Message>> {
    let source_pid = response_context.source_pid();
    let source = response_context.source_tid();
    let old_path = match resolve_path(request.olddirfd, &request.oldpath) {
        Ok(path) => path,
        Err(error) => return Some(vec![build_error(source, error)]),
    };
    let new_path = match resolve_path(request.newdirfd, &request.newpath) {
        Ok(path) => path,
        Err(error) => return Some(vec![build_error(source, error)]),
    };
    let (old_path, new_path) = match (old_path, new_path) {
        (RoutedPath::Local(_), RoutedPath::Local(_)) => {
            return Some(long::handle_linkat(source, request));
        },
        (RoutedPath::Host(old), RoutedPath::Host(new)) => (old, new),
        (RoutedPath::Local(_), RoutedPath::Host(_))
        | (RoutedPath::Host(_), RoutedPath::Local(_)) => {
            return Some(vec![build_error(source, ErrorCode::CrossDeviceLink)]);
        },
    };

    if let Err(error) = pending.admit() {
        return Some(vec![build_error(source, error)]);
    }
    let op_id = pending.alloc_op_id();
    match hostfs::send_link_request(
        old_path.host_path(),
        new_path.host_path(),
        request.flags,
        op_id,
    ) {
        Ok(()) => {
            if pending
                .insert(
                    op_id,
                    PendingOp {
                        response_context,
                        source_tid: source,
                        source_pid,
                        kind: PendingOpKind::Link,
                    },
                )
                .is_err()
            {
                return Some(vec![build_error(source, ErrorCode::ResourceBusy)]);
            }
            None
        },
        Err(error) => Some(vec![build_error(source, error)]),
    }
}

pub(crate) fn handle_readlinkat_with_hostfs(
    response_context: ResponseContext,
    request: ReadLinkAtRequest,
    pending: &mut PendingQueue,
) -> Option<Vec<Message>> {
    let source_pid = response_context.source_pid();
    let source = response_context.source_tid();
    let resolved = match resolve_path(request.dirfd, &request.path) {
        Ok(r) => r,
        Err(e) => return Some(vec![build_error(source, e)]),
    };

    let resolved = match resolved {
        RoutedPath::Local(_) => return Some(long::handle_readlinkat(source, request)),
        RoutedPath::Host(host) => host,
    };
    if let Err(error) = pending.admit() {
        return Some(vec![build_error(source, error)]);
    }
    let op_id = pending.alloc_op_id();
    let bufsiz = request.bufsiz;
    match hostfs::send_readlink_request(resolved.host_path(), op_id) {
        Ok(()) => {
            if pending
                .insert(
                    op_id,
                    PendingOp {
                        response_context,
                        source_tid: source,
                        source_pid,
                        kind: PendingOpKind::Readlink { bufsiz },
                    },
                )
                .is_err()
            {
                return Some(vec![build_error(source, ErrorCode::ResourceBusy)]);
            }
            None
        },
        Err(e) => Some(vec![build_error(source, e)]),
    }
}
