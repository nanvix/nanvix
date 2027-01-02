// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Pending hostfs operation tracking.
//!
//! When vfsd forwards a request to hostfsd via IKC, it cannot block waiting for
//! the response without stalling the entire daemon. Instead, the request is sent
//! non-blocking and a [`PendingOp`] record is stored. When the IKC response arrives
//! in the main event loop, the pending operation is completed and the result is
//! sent back to the original guest caller.
//!
//! # Recovery
//!
//! The records live in an [`OperationTable`], which bounds them and recovers them when replies do
//! not arrive. An operation whose caller exits, execs, or cancels a read leaves a tombstone for
//! [`TOMBSTONE_WINDOW`], so that its late reply is dropped (or, for a successful open, closed
//! remotely) instead of completing another operation. If callers wait on hostfsd for
//! [`BACKEND_STALL_TIMEOUT`] without any reply, the backend is declared lost: the waiting callers
//! fail with `IoErr`, their identifiers are quarantined as tombstones, and hostfs operations fail
//! with `IoErr` until hostfs is mounted again. vfsd never reconnects by itself.

extern crate alloc;

// Kernel calls fault on the host, so the unit tests replace the functions that make them.
#[cfg(test)]
use self::tests::{
    monotonic_now,
    schedule_read_retry,
};
use crate::{
    error::{
        ResponseContext,
        build_error,
    },
    hostfs::{
        self,
        RoutedHostPath,
    },
};
use ::alloc::{
    collections::{
        BTreeMap,
        BTreeSet,
    },
    vec::Vec,
};
use ::core::{
    sync::atomic::{
        AtomicBool,
        Ordering,
    },
    time::Duration,
};
use ::hostfs_api::{
    LateReply,
    LstatResponse,
    OpenResponse,
    OperationId,
    OperationTable,
    Refusal,
    STATVFS_READ_ONLY,
    StatTimesResponse,
    StatVfsFilesResponse,
    StatVfsResponse,
    TrackedOperation,
    Watchdog,
    file_kind,
};
use ::sys::{
    error::ErrorCode,
    ipc::{
        Message,
        MessageType,
    },
    pm::{
        GroupIdentifier,
        ProcessIdentifier,
        ThreadIdentifier,
        UserIdentifier,
    },
    time::SystemTime,
};
use ::sysapi::{
    pthread::{
        PTHREAD_COND_INITIALIZER,
        PTHREAD_MUTEX_INITIALIZER,
    },
    sys_types::{
        pthread_cond_t,
        pthread_mutex_t,
    },
};
use ::syscall::unistd::message::ChangeDirectoryResponse;
use ::syslog::error;
use ::vfs::{
    fd::{
        vfs_alloc_hostfs_with_id,
        vfs_current_generation,
        vfs_set_cwd,
    },
    identifiers::{
        FilesystemDeviceId,
        HostFsInodeId,
    },
};

//==================================================================================================
// Pending Operation Descriptor
//==================================================================================================

/// Describes a hostfs operation that is waiting for an IKC response from hostfsd.
pub(crate) struct PendingOp {
    /// Exact response routing and correlation metadata for the original request.
    pub response_context: ResponseContext,
    /// Thread that initiated the request, used by payload builders and push rendezvous.
    pub source_tid: ThreadIdentifier,
    /// Process that initiated the request, used for VFS state and push rendezvous.
    pub source_pid: ProcessIdentifier,
    /// The kind of operation, which determines how to interpret the IKC response.
    pub kind: PendingOpKind,
}

/// The specific hostfs operation being awaited.
pub(crate) enum PendingOpKind {
    /// open() — response contains a remote FD; we allocate a local hostfs FD.
    Open {
        /// Routed hostfs path retained so a directory handle can keep its guest path spelling.
        path: RoutedHostPath,
        /// Flags the caller passed to `open`, recorded on the new open file description.
        flags: i32,
    },
    /// close() — response is a status code; local FD has already been released.
    Close,
    /// read() — response contains inline data; push it to the caller.
    Read {
        /// Number of bytes the caller requested.
        count: usize,
        /// Guest descriptor whose shared offset advances after delivery.
        fd: i32,
        /// Remote descriptor used to reject guest descriptor reuse.
        remote_fd: i32,
        /// Virtual offset used for the positional host read.
        offset: i64,
        /// Completed host response retained until the caller's pull is ready.
        response: Option<::hostfs_api::ReadResponse>,
        /// Error metadata waiting for its empty transfer to be registered.
        delivery_error: Option<ErrorCode>,
        /// Number of timed delivery retries already attempted.
        delivery_retries: u8,
    },
    /// write() — response contains bytes_written count.
    Write {
        /// Guest descriptor whose shared offset advances after completion.
        fd: i32,
        /// Remote descriptor used to reject guest descriptor reuse.
        remote_fd: i32,
        /// Virtual offset used for the positional host write.
        offset: i64,
    },
    /// pread() — response contains inline data, which the reply carries inline. The shared offset
    /// is not used.
    PartialRead {
        /// Number of bytes the caller requested.
        count: usize,
    },
    /// pwrite() — response contains bytes_written count. The shared offset is not used.
    PartialWrite,
    /// lseek() — response contains the new offset.
    Seek {
        /// Guest descriptor whose virtual offset is updated.
        fd: i32,
        /// Remote descriptor used to reject guest descriptor reuse.
        remote_fd: i32,
        /// Virtual offset observed when the request was issued.
        previous_offset: i64,
    },
    /// fsync/flush — response is a status code.
    Flush,
    /// ftruncate — response is a status code.
    Truncate,
    /// futimens — response is a status code.
    UpdateTimes,
    /// utimensat — response is a status code.
    UpdateTimesAt,
    /// chmod — response is a status code.
    Chmod,
    /// fchmod — response is a status code.
    Fchmod,
    /// access — response is a status code.
    Access,
    /// mkdir — response is a status code.
    Mkdir,
    /// rmdir — response is a status code.
    Rmdir,
    /// unlink — response is a status code.
    Unlink,
    /// rename — response is a status code.
    Rename,
    /// fchown — response is a status code.
    Chown,
    /// fchownat — response is a status code.
    ChownAt,
    /// link — response is a status code.
    Link,
    /// stat/fstat — waiting for size, mode, and kind.
    Stat,
    /// stat/fstat — metadata arrived; waiting for timestamps.
    StatTimes {
        /// First response payload.
        metadata: [u8; Message::PAYLOAD_SIZE],
    },
    /// statvfs/fstatvfs — waiting for the block counts.
    StatVfs,
    /// statvfs/fstatvfs — block counts arrived; waiting for the file-node counts.
    StatVfsFiles {
        /// First response payload.
        metadata: [u8; Message::PAYLOAD_SIZE],
    },
    /// symlink — response is a status code.
    Symlink,
    /// readlink — response contains the link target bytes.
    Readlink {
        /// Caller-supplied buffer size; response will be truncated to this length.
        bufsiz: usize,
    },
    /// lstat — path-based stat that does not follow the final symbolic link.
    Lstat,
    /// lstat metadata arrived; waiting for timestamps.
    LstatTimes {
        /// First response payload.
        metadata: [u8; Message::PAYLOAD_SIZE],
    },
    /// Path-based stat that follows the final symbolic link (default `stat(2)` semantics).
    /// Shares the `lstat` response wire format and completion path.
    PathStat,
    /// Following stat metadata arrived; waiting for timestamps.
    PathStatTimes {
        /// First response payload.
        metadata: [u8; Message::PAYLOAD_SIZE],
    },
    /// chdir onto a hostfs path — a path-based stat whose completion commits the cwd
    /// when the target is a directory (else `ENOTDIR`). Reuses the `PathStat` wire form.
    Chdir {
        /// Routed hostfs path to become the cwd once confirmed to be a directory.
        path: RoutedHostPath,
    },
    /// chdir metadata arrived; waiting for the timestamp continuation.
    ChdirTimes {
        /// Routed hostfs path to become the cwd once confirmed to be a directory.
        path: RoutedHostPath,
        /// First response payload.
        metadata: [u8; Message::PAYLOAD_SIZE],
    },
    /// fchdir onto a hostfs directory — waiting for the current path of the directory, which
    /// becomes the cwd. The response has the `readlink` wire format.
    Fchdir,
    /// getdents — directory listing over hostfs.
    ///
    /// hostfsd returns one entry per IKC round-trip, so a single guest `getdents`
    /// call is served by an async sweep that issues repeated readdir requests under
    /// the same op_id until `target_count` entries are collected or the directory is
    /// exhausted. The accumulated entries are buffered here across round-trips.
    Getdents {
        /// Remote (hostfsd) directory file descriptor.
        remote_fd: i32,
        /// Guest-visible FD, used to persist the iteration cursor after completion.
        guest_fd: i32,
        /// Offset of the next directory entry to request.
        next_offset: u32,
        /// Number of entries the guest asked for in this `getdents` call.
        target_count: usize,
        /// Entries collected so far in this sweep.
        entries: ::alloc::vec::Vec<::sysapi::dirent::posix_dent>,
    },
}

fn pending_io_remote_fd(kind: &PendingOpKind) -> Option<i32> {
    match kind {
        PendingOpKind::Read { remote_fd, .. }
        | PendingOpKind::Write { remote_fd, .. }
        | PendingOpKind::Seek { remote_fd, .. } => Some(*remote_fd),
        _ => None,
    }
}

impl TrackedOperation for PendingOp {
    fn late_reply(&self) -> Option<LateReply> {
        match &self.kind {
            PendingOpKind::Open { .. } => Some(LateReply::CloseOpened),
            // A read that holds a response or a delivery error already got its reply.
            PendingOpKind::Read {
                response: Some(_), ..
            }
            | PendingOpKind::Read {
                delivery_error: Some(_),
                ..
            } => None,
            kind => Some(pending_io_remote_fd(kind).map_or(LateReply::Discard, LateReply::Io)),
        }
    }
}

//==================================================================================================
// Pending Operation Queue
//==================================================================================================

/// Maximum number of pending operations and tombstones before new requests are rejected.
///
/// This prevents unbounded growth if hostfsd is unavailable or unresponsive.
const MAX_PENDING_OPS: usize = 64;

/// Time without any hostfsd reply after which waiting callers fail and the mount is dead.
const BACKEND_STALL_TIMEOUT: Duration = Duration::from_secs(30);

/// Time during which an abandoned or failed operation keeps its identifier reserved.
const TOMBSTONE_WINDOW: Duration = Duration::from_secs(30);

/// Timer key of the backend watchdog, an identifier that the allocator never issues.
const WATCHDOG_TIMER: OperationId = OperationId::INVALID;

/// Maximum number of timed attempts to deliver a completed HostFS read.
const MAX_READ_DELIVERY_RETRIES: u8 = 6;

/// Timeout for the first completed-read delivery retry.
const READ_DELIVERY_RETRY_BASE_DELAY: Duration = Duration::from_millis(5);

/// Deadlines of the HostFS timers: completed reads waiting for their next delivery attempt, and the
/// end of the current backend watchdog period under [`WATCHDOG_TIMER`].
static READ_RETRY_SCHEDULE: ::spin::Mutex<BTreeMap<OperationId, SystemTime>> =
    ::spin::Mutex::new(BTreeMap::new());

/// Wakes the retry scheduler when a new deadline is inserted.
static READ_RETRY_CONDITION: pthread_cond_t = PTHREAD_COND_INITIALIZER;

/// Coordinates deadline insertion with the scheduler's condition wait.
static mut READ_RETRY_MUTEX: pthread_mutex_t = PTHREAD_MUTEX_INITIALIZER;

/// Requests termination of the HostFS read-retry scheduler.
static READ_RETRY_SHUTDOWN: AtomicBool = AtomicBool::new(false);

//==================================================================================================
// Synthetic stat(2) Constants
//==================================================================================================
//
// Hostfsd does not forward several `stat`/`lstat` fields from the host (timestamps,
// Hostfsd does not forward several `stat`/`lstat` fields from the host (device id,
// inode, link count). The constants below are the synthetic values used to populate
// those fields so both completion paths report identical, deterministic metadata.
// Timestamps now carry real host `atim`/`mtim` (ctim is derived from mtim).

/// Conventional Unix block size reported as `st_blksize`.
///
/// Matches what guest userland and libc helpers (e.g., `st_blksize`-based I/O sizing)
/// expect from a regular filesystem.
const STAT_BLOCK_SIZE: i64 = 4096;

/// POSIX-defined unit (in bytes) used to convert `st_size` into `st_blocks`.
const STAT_SECTOR_SIZE: u64 = 512;

/// `st_nlink` value for directories (self + `.`).
const STAT_NLINK_DIR: u64 = 2;

/// `st_nlink` value for non-directory entries (hostfsd does not track hardlinks).
const STAT_NLINK_FILE: u64 = 1;

/// Map of pending hostfs operations keyed by operation identifier.
///
/// Each outgoing IKC request carries a unique `op_id` (assigned by [`alloc_op_id`])
/// that hostfsd echoes back in its response. The main event loop extracts the `op_id`
/// from the response and looks up the corresponding [`PendingOp`] to complete it.
///
/// The module documentation describes tombstones and the backend watchdog.
pub(crate) struct PendingQueue {
    /// Pending operations, tombstones, and backend liveness.
    table: OperationTable<PendingOp>,
    /// Completed reads with a scheduled delivery retry.
    read_retries: BTreeSet<OperationId>,
}

impl PendingQueue {
    /// Creates an empty pending queue.
    pub fn new() -> Self {
        Self {
            table: OperationTable::new(MAX_PENDING_OPS, TOMBSTONE_WINDOW),
            read_retries: BTreeSet::new(),
        }
    }

    /// Returns whether an offset-sensitive operation is active for `remote_fd`.
    pub fn has_active_io(&self, remote_fd: i32) -> bool {
        self.table
            .operations()
            .any(|(_, op)| pending_io_remote_fd(&op.kind) == Some(remote_fd))
            || self.table.has_io_tombstone(remote_fd, monotonic_now)
    }

    /// Allocates the next unique operation identifier.
    ///
    /// The returned ID is guaranteed not to collide with any pending or abandoned operation.
    /// Callers should use this ID when sending the IKC request so that the response can
    /// be matched back via [`remove`](Self::remove).
    pub fn alloc_op_id(&mut self) -> OperationId {
        self.table.allocate()
    }

    /// Inserts a pending operation under the given operation identifier.
    ///
    /// Returns `Err(ErrorCode::ResourceBusy)` if the queue is full, so the caller
    /// can propagate the error without crashing vfsd. The first caller that waits on hostfsd
    /// starts a watchdog period; if it cannot be scheduled, the operation is refused with the same
    /// error, and its identifier stays reserved in case its request was already sent.
    pub fn insert(&mut self, op_id: OperationId, op: PendingOp) -> Result<(), ErrorCode> {
        self.table
            .insert(op_id, op)
            .map_err(|_| ErrorCode::ResourceBusy)?;
        if self.table.arm_watchdog() && !self.schedule_watchdog(Some(op_id)) {
            return Err(ErrorCode::ResourceBusy);
        }
        Ok(())
    }

    /// Checks whether a new hostfs operation may be forwarded.
    ///
    /// Callers should check this BEFORE sending an IKC request to avoid orphaned
    /// responses when the queue is full.
    ///
    /// # Errors
    ///
    /// Returns `IoErr` while the hostfs backend is lost, and `ResourceBusy` if the queue is full.
    pub fn admit(&mut self) -> Result<(), ErrorCode> {
        self.table
            .admit(monotonic_now)
            .map_err(|refusal| match refusal {
                Refusal::Lost => ErrorCode::IoErr,
                Refusal::Full => ErrorCode::ResourceBusy,
            })
    }

    /// Removes and returns the pending operation associated with the given `op_id`.
    pub fn remove(&mut self, op_id: OperationId) -> Option<PendingOp> {
        // Responses carry unchecked identifiers, so cancel only a retry that this queue scheduled:
        // `OperationId::INVALID` also keys the watchdog timer.
        if self.read_retries.remove(&op_id) {
            cancel_scheduled_read_retry(op_id);
        }
        self.table.remove(op_id)
    }

    /// Returns a mutable reference to the pending operation for the given `op_id`.
    ///
    /// Used by multi-round-trip operations (e.g. getdents) that mutate buffered state
    /// in place across IKC responses without removing the op until the sweep completes.
    pub fn get_mut(&mut self, op_id: OperationId) -> Option<&mut PendingOp> {
        self.table.get_mut(op_id)
    }

    /// Retains a completed read and schedules another nonblocking delivery attempt.
    pub fn defer_read_delivery(&mut self, op_id: OperationId, op: PendingOp) {
        let delay: Duration = match &op.kind {
            PendingOpKind::Read {
                delivery_retries, ..
            } => {
                READ_DELIVERY_RETRY_BASE_DELAY.saturating_mul(1u32 << u32::from(*delivery_retries))
            },
            _ => {
                ::syslog::error!(
                    "cannot defer delivery for a non-read HostFS operation (op_id={})",
                    op_id
                );
                cancel_pending_op(op, ErrorCode::IoErr);
                return;
            },
        };
        self.table.restore(op_id, op);
        if !self.read_retries.insert(op_id) {
            return;
        }
        if let Err(error) = schedule_read_retry(op_id, delay) {
            self.read_retries.remove(&op_id);
            if let Some(op) = self.table.remove(op_id) {
                ::syslog::error!(
                    "failed to schedule HostFS read retry (op_id={}, error={:?})",
                    op_id,
                    error
                );
                cancel_pending_op(op, ErrorCode::IoErr);
            }
        }
    }

    /// Handles an expired HostFS timer: a read delivery retry or the end of a watchdog period.
    pub fn handle_timer(&mut self, op_id: OperationId) {
        if op_id != WATCHDOG_TIMER {
            self.retry_read_delivery(op_id);
            return;
        }
        match self.table.check_watchdog() {
            Watchdog::Idle => {},
            Watchdog::Rearm => {
                self.schedule_watchdog(None);
            },
            Watchdog::Stalled => self.fail_backend(),
        }
    }

    /// Retries one retained HostFS read delivery.
    fn retry_read_delivery(&mut self, op_id: OperationId) {
        self.read_retries.remove(&op_id);
        let Some(mut op): Option<PendingOp> = self.table.remove(op_id) else {
            return;
        };
        ::vfs::fd::set_current_process(op.source_pid);
        let retries_exhausted: bool = match &mut op.kind {
            PendingOpKind::Read {
                delivery_retries, ..
            } if *delivery_retries < MAX_READ_DELIVERY_RETRIES => {
                *delivery_retries += 1;
                *delivery_retries == MAX_READ_DELIVERY_RETRIES
            },
            PendingOpKind::Read { .. } => true,
            _ => {
                ::syslog::error!(
                    "HostFS read retry references a non-read operation (op_id={})",
                    op_id
                );
                cancel_pending_op(op, ErrorCode::IoErr);
                return;
            },
        };
        if complete_read(&op) {
            return;
        }
        if retries_exhausted {
            ::syslog::warn!(
                "HostFS read delivery retries exhausted (op_id={}, pid={:?}, tid={:?})",
                op_id,
                op.source_pid,
                op.source_tid
            );
            if let PendingOpKind::Read { delivery_error, .. } = &mut op.kind {
                *delivery_error = Some(ErrorCode::OperationTimedOut);
            }
            if complete_read(&op) {
                return;
            }
        }
        self.defer_read_delivery(op_id, op);
    }

    /// Cancels one exact pending hostfs read and retains its ID until the late response drains.
    pub fn cancel_read_request(
        &mut self,
        pid: ProcessIdentifier,
        tid: ThreadIdentifier,
        request_id: ::sys::ipc::RequestIdentifier,
    ) -> bool {
        let op_id: Option<OperationId> = self.table.operations().find_map(|(op_id, op)| {
            (op.source_pid == pid
                && op.source_tid == tid
                && op.response_context.request_id() == request_id
                && matches!(op.kind, PendingOpKind::Read { .. }))
            .then_some(*op_id)
        });
        if let Some(op_id) = op_id {
            self.read_retries.remove(&op_id);
            cancel_scheduled_read_retry(op_id);
            self.table.abandon(op_id, monotonic_now());
            true
        } else {
            match ::sys::kcall::ipc::__kcall_cancel_tagged_deferred_push(pid, tid, request_id) {
                Ok(()) => true,
                Err(error) if error.code == ErrorCode::NoSuchEntry => false,
                Err(error) => {
                    ::syslog::warn!(
                        "failed to cancel deferred HostFS read error (pid={:?}, tid={:?}, \
                         error={:?})",
                        pid,
                        tid,
                        error
                    );
                    false
                },
            }
        }
    }

    /// Removes pending operations owned by `pid`, retaining IDs until late responses drain.
    pub fn purge_pid(&mut self, pid: ProcessIdentifier) {
        self.abandon_matching(|op| op.source_pid == pid);
    }

    /// Removes pending operations issued by thread `tid` of process `pid`, retaining IDs until late
    /// responses drain.
    ///
    /// A late response therefore completes no operation of another thread, and the descriptor that
    /// a late successful open returns is closed remotely.
    pub fn purge_tid(&mut self, pid: ProcessIdentifier, tid: ThreadIdentifier) {
        self.abandon_matching(|op| op.source_pid == pid && op.source_tid == tid);
    }

    /// Abandons the pending operations selected by `matches`, cancelling their scheduled read
    /// delivery retries.
    fn abandon_matching(&mut self, matches: impl Fn(&PendingOp) -> bool) {
        let op_ids: ::alloc::vec::Vec<OperationId> = self
            .table
            .operations()
            .filter_map(|(op_id, op)| matches(op).then_some(*op_id))
            .collect();
        if op_ids.is_empty() {
            return;
        }
        let now: SystemTime = monotonic_now();
        for op_id in op_ids {
            self.read_retries.remove(&op_id);
            cancel_scheduled_read_retry(op_id);
            self.table.abandon(op_id, now);
        }
    }

    /// Handles a late response for an operation abandoned by cancellation, exit, exec, or the loss
    /// of the backend.
    ///
    /// A successful abandoned open is closed remotely; other responses are discarded.
    pub fn complete_abandoned_operation(
        &mut self,
        op_id: OperationId,
        response_payload: &[u8; Message::PAYLOAD_SIZE],
    ) -> bool {
        match self.table.take_tombstone(op_id) {
            None => return false,
            Some(LateReply::CloseOpened) => {},
            Some(LateReply::Discard | LateReply::Io(_)) => return true,
        }

        let header_raw: u16 = u16::from_ne_bytes([response_payload[0], response_payload[1]]);
        if ::syscall::SystemCallMessageKind::try_from(header_raw)
            != Ok(::syscall::SystemCallMessageKind::HostFsOpenResponse)
        {
            ::syslog::warn!(
                "late abandoned hostfs open has invalid response header (op_id={})",
                op_id
            );
            return true;
        }

        let response: ::hostfs_api::OpenResponse =
            ::hostfs_api::OpenResponse::decode(response_payload);
        let remote_fd: i32 = response.fd;
        if remote_fd >= 0
            && let Err(error) =
                crate::hostfs::send_close_request(remote_fd, OperationId::FIRE_AND_FORGET)
        {
            ::syslog::warn!(
                "failed to close late abandoned hostfs open (op_id={}, remote_fd={}, error={:?})",
                op_id,
                remote_fd,
                error
            );
        }
        true
    }

    /// Discards a completed multipart response for an abandoned operation.
    pub fn discard_abandoned_operation(&mut self, op_id: OperationId) -> bool {
        self.table.take_tombstone(op_id).is_some()
    }

    /// Records a reply from hostfsd, which shows that the backend makes progress.
    pub fn note_reply(&mut self) {
        self.table.note_reply();
    }

    /// Returns whether the hostfs backend was declared lost and hostfs was not mounted since.
    pub fn is_lost(&self) -> bool {
        self.table.is_lost()
    }

    /// Accepts hostfs operations again because hostfs is mounted.
    pub fn revive(&mut self) {
        if self.table.revive() {
            ::syslog::info!("hostfs backend revived by remount");
        }
    }

    /// Schedules the end of the current watchdog period, and returns whether it succeeded.
    ///
    /// No caller may wait on hostfsd without a scheduled period. On failure, the waiting operations
    /// are abandoned, and their callers fail with `IoErr`, except the caller of `refused`, which
    /// [`insert`](Self::insert) refuses instead.
    fn schedule_watchdog(&mut self, refused: Option<OperationId>) -> bool {
        let Err(error) = schedule_read_retry(WATCHDOG_TIMER, BACKEND_STALL_TIMEOUT) else {
            return true;
        };
        let abandoned: Vec<(OperationId, PendingOp)> = self.table.abandon_waiting(monotonic_now());
        ::syslog::error!(
            "failed to schedule HostFS watchdog (abandoned={}, error={:?})",
            abandoned.len(),
            error
        );
        for (op_id, op) in abandoned {
            if Some(op_id) != refused {
                cancel_pending_op(op, ErrorCode::IoErr);
            }
        }
        false
    }

    /// Fails the callers that wait on a stalled backend and marks the mount dead.
    fn fail_backend(&mut self) {
        let failed: Vec<(OperationId, PendingOp)> = self.table.fail_all(monotonic_now());
        ::syslog::error!(
            "hostfs backend lost: no reply for {:?} (failed={}); {} is dead until remounted",
            BACKEND_STALL_TIMEOUT,
            failed.len(),
            hostfs::HOSTFS_MOUNT_PATH
        );
        for (_, op) in failed {
            cancel_pending_op(op, ErrorCode::IoErr);
        }
    }
}

/// Returns the current monotonic time, or the epoch if the clock cannot be read.
#[cfg(not(test))]
fn monotonic_now() -> SystemTime {
    let mut now: SystemTime = SystemTime::default();
    if let Err(error) = ::sys::kcall::pm::__kcall_getmonotonic(&mut now) {
        ::syslog::error!("failed to read the monotonic clock (error={:?})", error);
    }
    now
}

/// Sends an error response to a pending op's caller without consulting any IKC
/// payload. Intended for recovery paths (e.g., a long-response stream is discarded
/// due to assembler desync) where the op must be cancelled rather than completed.
pub(crate) fn cancel_pending_op(op: PendingOp, code: ErrorCode) {
    if matches!(op.kind, PendingOpKind::Read { .. }) {
        if let Err(error) = fail_pending_read(&op, code)
            && !matches!(error.code, ErrorCode::NoSuchEntry | ErrorCode::NoSuchProcess)
        {
            ::syslog::warn!(
                "failed to deliver HostFS read cancellation (pid={:?}, tid={:?}, error={:?})",
                op.source_pid,
                op.source_tid,
                error
            );
        }
        return;
    }
    op.response_context.send(&build_error(op.source_tid, code));
}

/// Builds immediate read-error metadata only after guaranteeing its empty bulk transfer.
pub(crate) fn prepare_read_error(
    response_context: ResponseContext,
    code: ErrorCode,
) -> Option<Message> {
    match register_deferred_empty(response_context) {
        Ok(()) => Some(build_error(response_context.source_tid(), code)),
        // The caller is gone, or holds as many unpulled deferred pushes as the kernel allows, as a
        // client that sends requests without pulling their transfers does, which must not be able
        // to flood the log.
        Err(error)
            if matches!(
                error.code,
                ErrorCode::NoSuchEntry | ErrorCode::NoSuchProcess | ErrorCode::ResourceBusy
            ) =>
        {
            None
        },
        Err(error) => {
            ::syslog::error!(
                "failed to prepare deferred read error (pid={:?}, tid={:?}, error={:?})",
                response_context.source_pid(),
                response_context.source_tid(),
                error
            );
            None
        },
    }
}

/// Registers an empty transfer that releases the tagged pull of a request, now or once it pulls.
pub(crate) fn register_deferred_empty(
    response_context: ResponseContext,
) -> Result<(), ::sys::error::Error> {
    match crate::kcall::ipc::__kcall_push_tagged_deferred(
        response_context.source_pid(),
        response_context.source_tid(),
        response_context.request_id(),
    ) {
        Ok(()) => Ok(()),
        Err(error) if error.code == ErrorCode::OperationAlreadyInProgress => Ok(()),
        Err(error) => Err(error),
    }
}

/// Registers an empty transfer for a current or future pull, then sends its error metadata.
fn fail_pending_read(op: &PendingOp, code: ErrorCode) -> Result<(), ::sys::error::Error> {
    register_deferred_empty(op.response_context)?;
    op.response_context.send(&build_error(op.source_tid, code));
    Ok(())
}

//==================================================================================================
// Response Completion
//==================================================================================================

/// Result of receiving the first half of a stat response.
pub(crate) enum StatMetadataStep {
    /// Metadata failed; complete the operation immediately.
    Complete,
    /// Metadata succeeded; wait for timestamps.
    Wait,
    /// The response did not match the pending operation.
    Invalid,
}

/// Stores successful stat metadata until its timestamp continuation arrives.
pub(crate) fn stage_stat_metadata(
    pending: &mut PendingOp,
    response_payload: &[u8; Message::PAYLOAD_SIZE],
) -> StatMetadataStep {
    if !validate_response_header(&pending.kind, response_payload) {
        return StatMetadataStep::Invalid;
    }
    let offset: usize = ::hostfs_api::HOSTFS_DATA_START;
    let status_bytes: [u8; 4] = match response_payload
        .get(offset..offset + 4)
        .and_then(|bytes| bytes.try_into().ok())
    {
        Some(bytes) => bytes,
        None => return StatMetadataStep::Invalid,
    };
    let status: i32 = i32::from_le_bytes(status_bytes);
    if status < 0 {
        return StatMetadataStep::Complete;
    }

    let metadata: [u8; Message::PAYLOAD_SIZE] = *response_payload;
    pending.kind = match &pending.kind {
        PendingOpKind::Stat => PendingOpKind::StatTimes { metadata },
        PendingOpKind::StatVfs => PendingOpKind::StatVfsFiles { metadata },
        PendingOpKind::Lstat => PendingOpKind::LstatTimes { metadata },
        PendingOpKind::PathStat => PendingOpKind::PathStatTimes { metadata },
        PendingOpKind::Chdir { path } => PendingOpKind::ChdirTimes {
            path: path.clone(),
            metadata,
        },
        _ => return StatMetadataStep::Invalid,
    };
    StatMetadataStep::Wait
}

/// Tells whether a staged stat operation waits for a continuation of kind `header`.
pub(crate) fn awaits_continuation(
    kind: &PendingOpKind,
    header: ::syscall::SystemCallMessageKind,
) -> bool {
    use ::syscall::SystemCallMessageKind;

    match header {
        SystemCallMessageKind::HostFsStatTimesResponse => matches!(
            kind,
            PendingOpKind::StatTimes { .. }
                | PendingOpKind::LstatTimes { .. }
                | PendingOpKind::PathStatTimes { .. }
                | PendingOpKind::ChdirTimes { .. }
        ),
        SystemCallMessageKind::HostFsStatVfsFilesResponse => {
            matches!(kind, PendingOpKind::StatVfsFiles { .. })
        },
        _ => false,
    }
}

/// Completes a staged stat operation with its continuation: the timestamps of a stat, or the
/// file-node counts of a statvfs.
pub(crate) fn complete_stat_continuation(
    pending: PendingOp,
    response_payload: &[u8; Message::PAYLOAD_SIZE],
) {
    ::vfs::fd::set_current_process(pending.source_pid);
    if let PendingOpKind::StatVfsFiles { metadata } = &pending.kind {
        let files: StatVfsFilesResponse = StatVfsFilesResponse::decode(response_payload);
        complete_statvfs(pending.response_context, metadata, Some(files));
        return;
    }
    let Some(times) = StatTimesResponse::decode(response_payload) else {
        ::syslog::error!("invalid stat timestamp continuation");
        pending
            .response_context
            .send(&build_error(pending.source_tid, ErrorCode::IoErr));
        return;
    };
    match pending.kind {
        PendingOpKind::StatTimes { metadata } => {
            complete_stat(pending.response_context, &metadata, Some(times));
        },
        PendingOpKind::LstatTimes { metadata } | PendingOpKind::PathStatTimes { metadata } => {
            complete_lstat(pending.response_context, &metadata, Some(times));
        },
        PendingOpKind::ChdirTimes { path, metadata } => {
            complete_chdir(pending.response_context, &metadata, path);
        },
        _ => {
            ::syslog::error!("timestamp continuation for non-stat operation");
            pending
                .response_context
                .send(&build_error(pending.source_tid, ErrorCode::IoErr));
        },
    }
}

/// Completes a pending hostfs operation given the IKC response payload.
///
/// Builds and sends the appropriate response message to the guest caller.
/// Validates that the response header matches the expected operation to detect
/// protocol violations. On mismatch, fails only the affected operation.
pub(crate) fn complete_pending_op(
    mut pending: PendingOp,
    response_payload: &[u8; Message::PAYLOAD_SIZE],
) -> Option<PendingOp> {
    let response_context: ResponseContext = pending.response_context;
    // Bind the VFS to the requesting process so that descriptor allocation (e.g. for a completed
    // open) and directory-cursor updates land in its per-process state. `source_pid` was copied
    // from the kernel-attested `message.source.pid` when the request was dispatched, so it remains
    // correct even when the caller's thread identifier differs from its process identifier. vfsd
    // being single-threaded is what makes mutating this global current-process selector race-free.
    //
    // The caller is guaranteed to still be registered here: guest syscalls are synchronous, so it
    // stays blocked awaiting this very response and cannot exit, and the only involuntary
    // termination path (memd killing a faulting process) cannot target a process parked in a
    // syscall. Completion therefore never resurrects an exited process — which would re-create an
    // empty placeholder and leak any host handle this op allocates (e.g. a completed open).
    let current_pid: ProcessIdentifier = pending.source_pid;
    ::vfs::fd::set_current_process(current_pid);

    // Validate that the response header matches the expected operation kind.
    if !validate_response_header(&pending.kind, response_payload) {
        ::syslog::error!("hostfs pending op: response header does not match expected operation");
        if let PendingOpKind::Read { delivery_error, .. } = &mut pending.kind {
            *delivery_error = Some(ErrorCode::IoErr);
            return if complete_read(&pending) {
                None
            } else {
                Some(pending)
            };
        }
        response_context.send(&build_error(pending.source_tid, ErrorCode::IoErr));
        return None;
    }

    if let PendingOpKind::Read { response, .. } = &mut pending.kind {
        *response = Some(::hostfs_api::ReadResponse::decode(response_payload));
        return if complete_read(&pending) {
            None
        } else {
            Some(pending)
        };
    }

    match pending.kind {
        PendingOpKind::Open { path, flags } => {
            complete_open(response_context, response_payload, path, flags)
        },
        PendingOpKind::Close => complete_close(response_context, response_payload),
        PendingOpKind::Read { .. } => {
            ::syslog::error!("HostFS read reached non-read completion path");
            response_context.send(&build_error(pending.source_tid, ErrorCode::IoErr));
        },
        PendingOpKind::Write {
            fd,
            remote_fd,
            offset,
        } => complete_write(response_context, fd, remote_fd, offset, response_payload),
        PendingOpKind::PartialRead { count } => {
            let response: ::hostfs_api::ReadResponse =
                ::hostfs_api::ReadResponse::decode(response_payload);
            response_context.send(&partial_read_reply(pending.source_tid, count, &response));
        },
        PendingOpKind::PartialWrite => {
            let response: ::hostfs_api::WriteResponse =
                ::hostfs_api::WriteResponse::decode(response_payload);
            response_context.send(&partial_write_reply(pending.source_tid, &response));
        },
        PendingOpKind::Seek {
            fd,
            remote_fd,
            previous_offset,
        } => complete_seek(response_context, fd, remote_fd, previous_offset, response_payload),
        PendingOpKind::Flush => complete_status(response_context, response_payload, OpGroup::Flush),
        PendingOpKind::Truncate => {
            complete_status(response_context, response_payload, OpGroup::Truncate)
        },
        PendingOpKind::UpdateTimes => {
            complete_status(response_context, response_payload, OpGroup::UpdateTimes)
        },
        PendingOpKind::UpdateTimesAt => {
            complete_status(response_context, response_payload, OpGroup::UpdateTimesAt)
        },
        PendingOpKind::Chmod => complete_status(response_context, response_payload, OpGroup::Chmod),
        PendingOpKind::Fchmod => {
            complete_status(response_context, response_payload, OpGroup::Fchmod)
        },
        PendingOpKind::Access => {
            complete_status(response_context, response_payload, OpGroup::Access)
        },
        PendingOpKind::Mkdir => complete_status(response_context, response_payload, OpGroup::Mkdir),
        PendingOpKind::Rmdir => complete_status(response_context, response_payload, OpGroup::Rmdir),
        PendingOpKind::Unlink => {
            complete_status(response_context, response_payload, OpGroup::Unlink)
        },
        PendingOpKind::Rename => {
            complete_status(response_context, response_payload, OpGroup::Rename)
        },
        PendingOpKind::Chown => complete_status(response_context, response_payload, OpGroup::Chown),
        PendingOpKind::ChownAt => {
            complete_status(response_context, response_payload, OpGroup::ChownAt)
        },
        PendingOpKind::Link => complete_status(response_context, response_payload, OpGroup::Link),
        PendingOpKind::Stat => complete_stat(response_context, response_payload, None),
        PendingOpKind::StatVfs => complete_statvfs(response_context, response_payload, None),
        PendingOpKind::Symlink => {
            complete_status(response_context, response_payload, OpGroup::Symlink)
        },
        PendingOpKind::Readlink { bufsiz } => {
            complete_readlink(response_context, response_payload, bufsiz)
        },
        PendingOpKind::Lstat => complete_lstat(response_context, response_payload, None),
        PendingOpKind::PathStat => complete_lstat(response_context, response_payload, None),
        PendingOpKind::Chdir { path } => complete_chdir(response_context, response_payload, path),
        PendingOpKind::Fchdir => match ::hostfs_api::ReadlinkResponse::decode(response_payload) {
            Some(resp) => {
                let len: usize = (resp.target_len as usize).min(resp.target.len());
                complete_fchdir(response_context, resp.status, &resp.target[..len]);
            },
            None => {
                ::syslog::error!("complete_fchdir: failed to decode response");
                response_context.send(&build_error(pending.source_tid, ErrorCode::IoErr));
            },
        },
        PendingOpKind::StatTimes { .. }
        | PendingOpKind::StatVfsFiles { .. }
        | PendingOpKind::LstatTimes { .. }
        | PendingOpKind::PathStatTimes { .. }
        | PendingOpKind::ChdirTimes { .. } => {
            ::syslog::error!("staged stat operation routed to metadata completion");
            response_context.send(&build_error(pending.source_tid, ErrorCode::IoErr));
        },
        PendingOpKind::Getdents { .. } => {
            // Getdents sweeps are driven entirely by the main event loop, which keeps
            // the op buffered across round-trips and finalizes it via `finish_getdents`.
            // Reaching here means a single-shot completion was attempted for a getdents
            // op, which is a logic error.
            ::syslog::error!("getdents pending op routed to single-shot completion");
            response_context.send(&build_error(pending.source_tid, ErrorCode::IoErr));
        },
    }
    None
}

/// Outcome of advancing a getdents sweep with one hostfs readdir response.
pub(crate) enum GetdentsStep {
    /// More entries are required; issue another readdir request for `remote_fd` at `offset`.
    Continue {
        /// Remote (hostfsd) directory file descriptor to query.
        remote_fd: i32,
        /// Offset of the next directory entry to request.
        offset: u32,
    },
    /// The sweep is complete; call [`finish_getdents`] to send the response.
    Done,
    /// The host operation failed; cancel the sweep with this error.
    Failed(ErrorCode),
}

/// Appends one directory entry to a getdents sweep and reports whether the sweep is done.
///
/// Shared by the inline ([`step_getdents`]) and multi-part long-name readdir paths.
/// `name` is the raw entry name (already extracted from whichever wire form delivered
/// it). Names longer than the guest `NAME_MAX` cannot be represented in a `posix_dent`,
/// so they are clamped (and a warning is logged) rather than corrupting the buffer.
///
/// # Panics
///
/// Panics if `op` is not a [`PendingOpKind::Getdents`].
pub(crate) fn push_getdents_entry(op: &mut PendingOp, name: &[u8], is_dir: bool) -> GetdentsStep {
    use ::sysapi::{
        dirent::{
            dirent_file_type,
            posix_dent,
        },
        limits::NAME_MAX,
    };

    let PendingOpKind::Getdents {
        remote_fd,
        next_offset,
        target_count,
        entries,
        ..
    } = &mut op.kind
    else {
        unreachable!("push_getdents_entry invoked with non-Getdents pending op");
    };

    let copy_len: usize = name.len().min(NAME_MAX);
    if name.len() > NAME_MAX {
        ::syslog::warn!(
            "getdents: directory entry name exceeds NAME_MAX ({} > {}), clamping",
            name.len(),
            NAME_MAX
        );
    }

    let mut dent: posix_dent = posix_dent {
        // hostfs has no stable inode numbers; use a synthetic 1-based index.
        d_ino: (*next_offset as u64) + 1,
        d_reclen: core::mem::size_of::<posix_dent>() as u16,
        d_type: if is_dir {
            dirent_file_type::DT_DIR
        } else {
            dirent_file_type::DT_REG
        },
        ..posix_dent::default()
    };
    dent.d_name[..copy_len].copy_from_slice(&name[..copy_len]);
    dent.d_name[copy_len] = 0;
    entries.push(dent);

    *next_offset += 1;

    if entries.len() >= *target_count {
        GetdentsStep::Done
    } else {
        GetdentsStep::Continue {
            remote_fd: *remote_fd,
            offset: *next_offset,
        }
    }
}

/// Advances a getdents sweep with a single inline hostfs readdir response.
///
/// Decodes one directory entry from `response_payload` and appends it to the op's
/// buffer. A zero-length entry name marks end-of-directory. Returns whether another
/// round-trip is required or the sweep is finished. Long entry names are delivered via
/// a multi-part stream and handled separately (see [`push_getdents_entry`]).
///
/// # Panics
///
/// Panics if `op` is not a [`PendingOpKind::Getdents`]; callers must route only getdents
/// ops here.
pub(crate) fn step_getdents(
    op: &mut PendingOp,
    response_payload: &[u8; Message::PAYLOAD_SIZE],
) -> GetdentsStep {
    let entry: ::hostfs_api::ReadDirEntry = ::hostfs_api::ReadDirEntry::decode(response_payload);

    if entry.status < 0 {
        return GetdentsStep::Failed(hostfs_error_to_code(entry.status));
    }

    // A zero-length name marks the end of the directory.
    if entry.name_len == 0 {
        return GetdentsStep::Done;
    }

    let name_len: usize = (entry.name_len as usize).min(::hostfs_api::MAX_DIR_ENTRY_NAME_LEN);
    push_getdents_entry(op, &entry.name[..name_len], entry.is_dir != 0)
}

/// Finalizes a getdents sweep: persists the directory cursor and sends the response.
///
/// # Panics
///
/// Panics if `op` is not a [`PendingOpKind::Getdents`].
pub(crate) fn finish_getdents(op: PendingOp) {
    use ::syscall::{
        dirent::message::GetDirectoryEntriesResponse,
        message::MessagePartitioner,
    };

    let response_context: ResponseContext = op.response_context;
    let source_tid: ThreadIdentifier = op.source_tid;
    let PendingOpKind::Getdents {
        remote_fd,
        guest_fd,
        next_offset,
        entries,
        ..
    } = op.kind
    else {
        unreachable!("finish_getdents invoked with non-Getdents pending op");
    };

    ::vfs::fd::set_current_process(op.source_pid);

    // Persist the iteration cursor so the next getdents call resumes where this left off.
    // Guard against FD reuse: if the guest FD was closed and re-bound to a different host
    // file while this sweep was in flight, do not clobber the unrelated handle's cursor.
    if ::vfs::fd::vfs_hostfs_remote_fd(guest_fd) == Some(remote_fd) {
        ::vfs::fd::vfs_hostfs_set_readdir_offset(guest_fd, next_offset);
    }

    let response: GetDirectoryEntriesResponse = GetDirectoryEntriesResponse::new(entries);
    match response.into_parts(source_tid, ProcessIdentifier::VFSD, MessageType::Ipc) {
        Ok(parts) => {
            for part in parts {
                response_context.send(&part);
            }
        },
        Err(e) => {
            ::syslog::error!("finish_getdents: into_parts failed (error={:?})", e);
            response_context.send(&build_error(source_tid, ErrorCode::IoErr));
        },
    }
}

/// Drives a getdents sweep forward after an entry (or end-of-directory) was processed.
///
/// On [`GetdentsStep::Continue`], issues the next readdir request reusing `op_id` and
/// leaves the pending op buffered for the next response. On [`GetdentsStep::Done`],
/// removes the op and sends the assembled directory listing. If issuing the next
/// request fails, the pending op is cancelled so the caller is not left blocked.
pub(crate) fn drive_getdents(queue: &mut PendingQueue, op_id: OperationId, step: GetdentsStep) {
    match step {
        GetdentsStep::Continue { remote_fd, offset } => {
            if let Err(e) = crate::hostfs::send_readdir_request(remote_fd, offset, op_id) {
                ::syslog::error!(
                    "drive_getdents: send_readdir_request failed (op_id={}, remote_fd={}, \
                     offset={}, error={:?})",
                    op_id,
                    remote_fd,
                    offset,
                    e
                );
                if let Some(op) = queue.remove(op_id) {
                    cancel_pending_op(op, ErrorCode::IoErr);
                }
            }
        },
        GetdentsStep::Done => {
            if let Some(op) = queue.remove(op_id) {
                finish_getdents(op);
            }
        },
        GetdentsStep::Failed(code) => {
            if let Some(op) = queue.remove(op_id) {
                cancel_pending_op(op, code);
            }
        },
    }
}

/// Multi-part hostfs response stream handled by [`accumulate_response_part`].
#[derive(Clone, Copy)]
pub(crate) enum LongResponseStream {
    /// Long symbolic-link target returned by `readlink`.
    Readlink,
    /// Long directory entry name returned by `readdir`.
    ReadDir,
}

impl LongResponseStream {
    /// Returns the stream name used in log messages.
    fn label(self) -> &'static str {
        match self {
            Self::Readlink => "readlink",
            Self::ReadDir => "readdir",
        }
    }

    /// Returns the largest number of parts a well-formed stream may advertise.
    fn max_parts(self) -> usize {
        let body_size: usize = match self {
            Self::Readlink => {
                ::sysapi::limits::PATH_MAX + ::hostfs_api::long_msg::READLINK_RESPONSE_HEADER_SIZE
            },
            Self::ReadDir => {
                ::sysapi::limits::NAME_MAX + ::hostfs_api::long_msg::READDIR_RESPONSE_HEADER_SIZE
            },
        };
        body_size.div_ceil(::syscall::message::SystemCallMessagePart::PAYLOAD_SIZE)
    }
}

fn fail_response(queue: &mut PendingQueue, op_id: OperationId) {
    if let Some(op) = queue.remove(op_id) {
        cancel_pending_op(op, ErrorCode::IoErr);
    } else {
        queue.discard_abandoned_operation(op_id);
    }
}

/// Accumulates one part of a multi-part hostfs *response* stream into `slot`.
///
/// Shared by the long-target `readlink` and long-name `readdir` response paths, which
/// use identical framing: part 0 carries the op_id in its first 4 bytes, and the
/// assembled body is the concatenation of every part's payload. `stream` selects the
/// advertised part-count bound and names the stream in log messages.
///
/// `slot` holds the single in-flight assembler (hostfsd's single-threaded worker
/// guarantees at most one stream is in flight at a time). On a fresh
/// `part_number == 0`, any incomplete stream already in `slot` is discarded and its
/// pending op cancelled. Allocation or `add_part` failures also cancel the pending op
/// and clear `slot`.
///
/// Returns `Some((body, op_id))` once the stream is complete and ready for dispatch,
/// or `None` when more parts are required or the part was dropped (all error handling,
/// including pending-op cancellation, is performed internally).
pub(crate) fn accumulate_response_part(
    slot: &mut Option<(::syscall::message::SystemCallLongMessage, OperationId)>,
    queue: &mut PendingQueue,
    part: ::syscall::message::SystemCallMessagePart,
    outer_op_id: OperationId,
    stream: LongResponseStream,
) -> Option<(::alloc::vec::Vec<u8>, OperationId)> {
    let label: &str = stream.label();
    let total_parts: usize = part.total_parts as usize;
    let max_parts: usize = stream.max_parts();
    if total_parts == 0 || total_parts > max_parts {
        ::syslog::error!(
            "{} response advertises invalid part count (total_parts={}, max_parts={})",
            label,
            total_parts,
            max_parts
        );
        fail_response(queue, outer_op_id);
        return None;
    }

    // A fresh stream starts at part 0: validate, extract the op_id, drop any stale
    // stream, and allocate the assembler.
    if part.part_number == 0 {
        if (part.payload_size as usize) < OperationId::SERIALIZED_SIZE {
            ::syslog::error!(
                "{} response part 0 too short to carry op_id (payload_size={})",
                label,
                part.payload_size
            );
            fail_response(queue, outer_op_id);
            return None;
        }
        let op_id: OperationId = OperationId::from_le_bytes([
            part.payload[0],
            part.payload[1],
            part.payload[2],
            part.payload[3],
        ]);
        if op_id != outer_op_id {
            ::syslog::error!(
                "{} response identifier mismatch (outer_op_id={}, body_op_id={})",
                label,
                outer_op_id,
                op_id
            );
            fail_response(queue, outer_op_id);
            return None;
        }
        if let Some((_, stale_op_id)) = slot.take() {
            ::syslog::warn!(
                "discarding incomplete {} response stream on new part-0 arrival (cancelling stale \
                 op_id={})",
                label,
                stale_op_id
            );
            fail_response(queue, stale_op_id);
        }
        let capacity: usize = total_parts;
        match ::syscall::message::SystemCallLongMessage::new(capacity) {
            Ok(asm) => {
                *slot = Some((asm, op_id));
            },
            Err(e) => {
                // Allocation failure: cancel the caller now rather than letting the
                // pending op linger until eviction.
                ::syslog::error!(
                    "failed to allocate {} response assembler (op_id={}, capacity={}, error={:?})",
                    label,
                    op_id,
                    capacity,
                    e
                );
                *slot = None;
                fail_response(queue, op_id);
                return None;
            },
        }
    }

    if slot
        .as_ref()
        .is_some_and(|(_, op_id)| *op_id != outer_op_id)
    {
        let (_, active_op_id) = slot.take().unwrap();
        ::syslog::error!(
            "{} response stream identifier changed (active_op_id={}, outer_op_id={})",
            label,
            active_op_id,
            outer_op_id
        );
        fail_response(queue, active_op_id);
        fail_response(queue, outer_op_id);
        return None;
    }

    if let Some((asm, op_id)) = slot.as_mut() {
        let op_id_copy: OperationId = *op_id;
        if let Err(e) = asm.add_part(part) {
            ::syslog::error!(
                "failed to add {} response part (op_id={}, error={:?})",
                label,
                op_id_copy,
                e
            );
            *slot = None;
            fail_response(queue, op_id_copy);
            return None;
        }
        if asm.is_complete() {
            let (asm_done, _) = slot.take().unwrap();
            let mut body: ::alloc::vec::Vec<u8> = ::alloc::vec::Vec::new();
            for p in asm_done.take_parts() {
                let n: usize = p.payload_size as usize;
                body.extend_from_slice(&p.payload[..n]);
            }
            return Some((body, op_id_copy));
        }
        None
    } else {
        // Copy the field out of the packed `SystemCallMessagePart` before logging:
        // taking a reference to a misaligned packed field is undefined behavior.
        let pn: u16 = part.part_number;
        ::syslog::warn!(
            "{} response part received without active assembler (part_number={})",
            label,
            pn
        );
        fail_response(queue, outer_op_id);
        None
    }
}

/// Checks that the response payload header matches the expected operation kind.
///
/// Returns `true` if the header is valid for this operation, `false` if desync is detected.
fn validate_response_header(kind: &PendingOpKind, payload: &[u8; Message::PAYLOAD_SIZE]) -> bool {
    use ::syscall::SystemCallMessageKind;

    let header_raw: u16 = u16::from_ne_bytes([payload[0], payload[1]]);
    let header: SystemCallMessageKind = match SystemCallMessageKind::try_from(header_raw) {
        Ok(h) => h,
        Err(_) => return false,
    };

    matches!(
        (kind, header),
        (PendingOpKind::Open { .. }, SystemCallMessageKind::HostFsOpenResponse)
            | (PendingOpKind::Close, SystemCallMessageKind::HostFsCloseResponse)
            | (PendingOpKind::Read { .. }, SystemCallMessageKind::HostFsReadResponse)
            | (PendingOpKind::Write { .. }, SystemCallMessageKind::HostFsWriteResponse)
            | (PendingOpKind::PartialRead { .. }, SystemCallMessageKind::HostFsReadResponse)
            | (PendingOpKind::PartialWrite, SystemCallMessageKind::HostFsWriteResponse)
            | (PendingOpKind::Seek { .. }, SystemCallMessageKind::HostFsLseekResponse)
            | (PendingOpKind::Flush, SystemCallMessageKind::HostFsFlushResponse)
            | (PendingOpKind::Truncate, SystemCallMessageKind::HostFsTruncateResponse)
            | (PendingOpKind::UpdateTimes, SystemCallMessageKind::HostFsUpdateTimesResponse)
            | (PendingOpKind::UpdateTimesAt, SystemCallMessageKind::HostFsUpdateTimesAtResponse,)
            | (PendingOpKind::Chmod, SystemCallMessageKind::HostFsChmodResponse)
            | (PendingOpKind::Fchmod, SystemCallMessageKind::HostFsFchmodResponse)
            | (PendingOpKind::Access, SystemCallMessageKind::HostFsAccessResponse)
            | (PendingOpKind::Mkdir, SystemCallMessageKind::HostFsMkdirResponse)
            | (PendingOpKind::Rmdir, SystemCallMessageKind::HostFsRmdirResponse)
            | (PendingOpKind::Unlink, SystemCallMessageKind::HostFsUnlinkResponse)
            | (PendingOpKind::Rename, SystemCallMessageKind::HostFsRenameResponse)
            | (PendingOpKind::Chown, SystemCallMessageKind::HostFsChownResponse)
            | (PendingOpKind::ChownAt, SystemCallMessageKind::HostFsChownResponse)
            | (PendingOpKind::Link, SystemCallMessageKind::HostFsLinkResponse)
            | (PendingOpKind::Stat, SystemCallMessageKind::HostFsStatResponse)
            | (PendingOpKind::StatVfs, SystemCallMessageKind::HostFsStatVfsResponse)
            | (PendingOpKind::Symlink, SystemCallMessageKind::HostFsSymlinkResponse)
            | (PendingOpKind::Readlink { .. }, SystemCallMessageKind::HostFsReadlinkResponse)
            | (PendingOpKind::Lstat, SystemCallMessageKind::HostFsLstatResponse)
            | (PendingOpKind::PathStat, SystemCallMessageKind::HostFsPathStatResponse)
            | (PendingOpKind::Chdir { .. }, SystemCallMessageKind::HostFsPathStatResponse)
            | (PendingOpKind::Fchdir, SystemCallMessageKind::HostFsReadlinkResponse)
            | (PendingOpKind::Getdents { .. }, SystemCallMessageKind::HostFsReadDirResponse)
    )
}

//==================================================================================================
// Completion Helpers
//==================================================================================================

fn complete_open(
    response_context: ResponseContext,
    response_payload: &[u8; Message::PAYLOAD_SIZE],
    path: RoutedHostPath,
    flags: i32,
) {
    use ::syscall::fcntl::message::OpenAtResponse;

    let source_tid = response_context.source_tid();
    let resp = OpenResponse::decode(response_payload);
    if resp.fd < 0 {
        let code = hostfs_error_to_code(resp.fd);
        response_context.send(&build_error(source_tid, code));
        return;
    }
    let is_dir = resp.is_dir != 0;
    match vfs_alloc_hostfs_with_id(
        resp.fd,
        is_dir,
        if is_dir {
            Some(path.into_guest_path().into_string())
        } else {
            None
        },
        resp.id,
        flags,
    ) {
        Ok(local_fd) => {
            let epoch = vfs_current_generation();
            let msg = OpenAtResponse::build(
                source_tid,
                local_fd,
                OpenAtResponse::ROUTE_VFS,
                epoch,
                local_fd,
                ProcessIdentifier::VFSD,
                MessageType::Ipc,
            );
            response_context.send(&msg);
        },
        Err(_) => {
            // Issue a best-effort close to hostfsd so the remote FD does not leak.
            // We tag the request with the `FIRE_AND_FORGET` sentinel op_id and do not register
            // a pending op; the main loop recognizes that sentinel on hostfsd's response and
            // discards it without logging, since no pending entry exists.
            let _ = hostfs::send_close_request(resp.fd, OperationId::FIRE_AND_FORGET);
            response_context.send(&build_error(source_tid, ErrorCode::TooManyOpenFiles));
        },
    }
}

fn complete_close(
    response_context: ResponseContext,
    response_payload: &[u8; Message::PAYLOAD_SIZE],
) {
    use ::syscall::unistd::message::CloseResponse;

    let source_tid: ThreadIdentifier = response_context.source_tid();
    // Check if hostfsd reported an error (status in the data portion).
    let ds: usize = ::hostfs_api::HOSTFS_DATA_START;
    let status: i32 = i32::from_le_bytes(response_payload[ds..ds + 4].try_into().unwrap_or([0; 4]));
    if status < 0 {
        response_context.send(&build_error(source_tid, hostfs_error_to_code(status)));
        return;
    }
    let msg: Message =
        CloseResponse::build(source_tid, 0, ProcessIdentifier::VFSD, MessageType::Ipc);
    response_context.send(&msg);
}

fn complete_read(pending: &PendingOp) -> bool {
    use ::syscall::unistd::message::ReadResponse as SyscallReadResponse;

    let PendingOpKind::Read {
        count,
        fd,
        remote_fd,
        offset,
        response,
        delivery_error,
        ..
    } = &pending.kind
    else {
        ::syslog::error!("HostFS read delivery is missing its response");
        return true;
    };
    let response_context: ResponseContext = pending.response_context;
    let source_pid: ProcessIdentifier = response_context.source_pid();
    let source_tid: ThreadIdentifier = response_context.source_tid();
    if let Some(code) = *delivery_error {
        return match fail_pending_read(pending, code) {
            Ok(()) => true,
            Err(error)
                if matches!(error.code, ErrorCode::NoSuchEntry | ErrorCode::NoSuchProcess) =>
            {
                true
            },
            Err(error) => {
                ::syslog::warn!(
                    "HostFS read error delivery is not ready (pid={:?}, tid={:?}, error={:?})",
                    source_pid,
                    source_tid,
                    error
                );
                false
            },
        };
    }
    let Some(resp) = response else {
        ::syslog::error!("HostFS read delivery is missing its response");
        return true;
    };
    if resp.bytes_read < 0 {
        match ::sys::kcall::ipc::__kcall_push_tagged_timed(
            source_pid,
            source_tid,
            &[],
            response_context.request_id(),
            Some(Duration::ZERO),
        ) {
            Ok(()) => {},
            Err(error) if error.code == ErrorCode::OperationTimedOut => return false,
            Err(error) => {
                ::syslog::warn!("HostFS read error delivery failed (error={:?})", error);
            },
        }
        response_context.send(&build_error(source_tid, hostfs_error_to_code(resp.bytes_read)));
        return true;
    }
    let n: usize = (resp.bytes_read as usize).min(*count);
    if let Err(e) = ::sys::kcall::ipc::__kcall_push_tagged_timed(
        source_pid,
        source_tid,
        &resp.data[..n],
        response_context.request_id(),
        Some(Duration::ZERO),
    ) {
        if e.code == ErrorCode::OperationTimedOut {
            return false;
        }
        ::syslog::error!("hostfs read complete: push failed (error={:?})", e);
        response_context.send(&build_error(source_tid, ErrorCode::IoErr));
        return true;
    }
    update_hostfs_offset(*fd, *remote_fd, *offset, offset.saturating_add(n as i64));
    // hostfsd reads a host file at an offset, which streams such as pipes and terminals do not
    // support, and fills the inline reply up to the end of the file. A full reply may thus be
    // followed by more data, which the caller may request at once.
    let more: bool = n > 0 && n == *count;
    let msg: Message = SyscallReadResponse::build(
        source_tid,
        n as i32,
        more,
        ProcessIdentifier::VFSD,
        MessageType::Ipc,
    );
    response_context.send(&msg);
    true
}

#[cfg(not(test))]
fn schedule_read_retry(op_id: OperationId, delay: Duration) -> Result<(), ::sys::error::Error> {
    let mut now: SystemTime = SystemTime::default();
    ::sys::kcall::pm::__kcall_gettime(&mut now)?;
    let deadline: SystemTime = now.checked_add_duration(&delay).ok_or_else(|| {
        ::sys::error::Error::new(ErrorCode::ValueOutOfRange, "HostFS retry deadline overflow")
    })?;

    lock_read_retry_schedule()?;
    READ_RETRY_SCHEDULE.lock().insert(op_id, deadline);
    let signal_result: Result<(), ::sys::error::Error> =
        crate::pthread::pthread_cond_signal(&READ_RETRY_CONDITION);
    if signal_result.is_err() {
        READ_RETRY_SCHEDULE.lock().remove(&op_id);
    }
    let unlock_result: Result<(), ::sys::error::Error> = unlock_read_retry_schedule();
    signal_result?;
    unlock_result
}

fn cancel_scheduled_read_retry(op_id: OperationId) {
    READ_RETRY_SCHEDULE.lock().remove(&op_id);
}

fn lock_read_retry_schedule() -> Result<(), ::sys::error::Error> {
    // SAFETY: every reference to this static mutex is confined to the pthread synchronization
    // API; no caller accesses its storage directly.
    unsafe { crate::pthread::pthread_mutex_lock(&mut *core::ptr::addr_of_mut!(READ_RETRY_MUTEX)) }
}

fn unlock_read_retry_schedule() -> Result<(), ::sys::error::Error> {
    // SAFETY: this is paired with `lock_read_retry_schedule()` on the calling thread.
    unsafe { crate::pthread::pthread_mutex_unlock(&mut *core::ptr::addr_of_mut!(READ_RETRY_MUTEX)) }
}

/// Runs the timer thread that converts due HostFS read deadlines into main-loop messages.
pub(crate) extern "C" fn read_retry_scheduler(main_tid_raw: usize) -> usize {
    let main_tid: ThreadIdentifier = match ThreadIdentifier::try_from(main_tid_raw) {
        Ok(tid) => tid,
        Err(error) => {
            ::syslog::error!(
                "HostFS read retry scheduler has invalid main TID (error={:?})",
                error
            );
            return 1;
        },
    };

    loop {
        if let Err(error) = lock_read_retry_schedule() {
            ::syslog::error!("HostFS read retry scheduler lock failed (error={:?})", error);
            return 1;
        }

        if READ_RETRY_SHUTDOWN.load(Ordering::Acquire) {
            if let Err(error) = unlock_read_retry_schedule() {
                ::syslog::error!("HostFS read retry scheduler unlock failed (error={:?})", error);
                return 1;
            }
            return 0;
        }

        let deadline: Option<SystemTime> = READ_RETRY_SCHEDULE.lock().values().min().copied();
        // SAFETY: the scheduler holds `READ_RETRY_MUTEX`; the condition wait atomically releases
        // it while blocked and reacquires it before returning.
        let wait_result: Result<(), ::sys::error::Error> = unsafe {
            crate::pthread::pthread_cond_timedwait(
                &READ_RETRY_CONDITION,
                &*core::ptr::addr_of!(READ_RETRY_MUTEX),
                deadline,
            )
        };
        if let Err(error) = wait_result
            && error.code != ErrorCode::OperationTimedOut
        {
            ::syslog::warn!("HostFS read retry scheduler wait failed (error={:?})", error);
        }

        if READ_RETRY_SHUTDOWN.load(Ordering::Acquire) {
            if let Err(error) = unlock_read_retry_schedule() {
                ::syslog::error!("HostFS read retry scheduler unlock failed (error={:?})", error);
                return 1;
            }
            return 0;
        }

        if READ_RETRY_SCHEDULE.lock().is_empty() {
            if let Err(error) = unlock_read_retry_schedule() {
                ::syslog::error!("HostFS read retry scheduler unlock failed (error={:?})", error);
                return 1;
            }
            continue;
        }

        let mut now: SystemTime = SystemTime::default();
        if let Err(error) = ::sys::kcall::pm::__kcall_gettime(&mut now) {
            ::syslog::error!("HostFS read retry scheduler clock failed (error={:?})", error);
            if let Err(unlock_error) = unlock_read_retry_schedule() {
                ::syslog::error!(
                    "HostFS read retry scheduler unlock failed (error={:?})",
                    unlock_error
                );
                return 1;
            }
            continue;
        }

        let due: Vec<OperationId> = {
            let mut schedule = READ_RETRY_SCHEDULE.lock();
            let due: Vec<OperationId> = schedule
                .iter()
                .filter_map(|(op_id, deadline)| (now >= *deadline).then_some(*op_id))
                .collect();
            for op_id in &due {
                schedule.remove(op_id);
            }
            due
        };

        if let Err(error) = unlock_read_retry_schedule() {
            ::syslog::error!("HostFS read retry scheduler unlock failed (error={:?})", error);
            return 1;
        }

        for op_id in due {
            if let Err(error) = send_read_retry(op_id, main_tid) {
                ::syslog::error!(
                    "HostFS read retry scheduler send failed (op_id={}, error={:?})",
                    op_id,
                    error
                );
                if let Err(schedule_error) =
                    schedule_read_retry(op_id, READ_DELIVERY_RETRY_BASE_DELAY)
                {
                    ::syslog::error!(
                        "HostFS read retry scheduler requeue failed (op_id={}, error={:?})",
                        op_id,
                        schedule_error
                    );
                }
            }
        }
    }
}

/// Stops the HostFS read-retry scheduler and wakes it from its condition wait.
pub(crate) fn shutdown_read_retry_scheduler() -> Result<(), ::sys::error::Error> {
    lock_read_retry_schedule()?;
    READ_RETRY_SHUTDOWN.store(true, Ordering::Release);
    READ_RETRY_SCHEDULE.lock().clear();
    let signal_result: Result<(), ::sys::error::Error> =
        crate::pthread::pthread_cond_signal(&READ_RETRY_CONDITION);
    let unlock_result: Result<(), ::sys::error::Error> = unlock_read_retry_schedule();
    signal_result?;
    unlock_result
}

fn send_read_retry(
    op_id: OperationId,
    main_tid: ThreadIdentifier,
) -> Result<(), ::sys::error::Error> {
    let mut payload: [u8; ::syscall::SystemCallMessage::PAYLOAD_SIZE] =
        [0u8; ::syscall::SystemCallMessage::PAYLOAD_SIZE];
    payload[..OperationId::SERIALIZED_SIZE].copy_from_slice(&op_id.to_le_bytes());
    let request: ::syscall::SystemCallMessage = ::syscall::SystemCallMessage::new(
        ::syscall::SystemCallMessageKind::HostFsReadRetry,
        payload,
    );
    let message: Message = Message::new(
        ::sys::ipc::MessageSender::VFSD,
        ::sys::ipc::MessageReceiver::new(ProcessIdentifier::VFSD, main_tid),
        MessageType::Ipc,
        None,
        request.into_bytes(),
    );
    ::sys::kcall::ipc::__kcall_send(&message)
}

fn complete_write(
    response_context: ResponseContext,
    fd: i32,
    remote_fd: i32,
    offset: i64,
    response_payload: &[u8; Message::PAYLOAD_SIZE],
) {
    use ::syscall::unistd::message::WriteResponse as SyscallWriteResponse;

    let source_tid: ThreadIdentifier = response_context.source_tid();
    let resp: ::hostfs_api::WriteResponse = ::hostfs_api::WriteResponse::decode(response_payload);
    if resp.bytes_written < 0 {
        response_context.send(&build_error(source_tid, hostfs_error_to_code(resp.bytes_written)));
        return;
    }
    let next_offset: i64 = if resp.offset >= 0 {
        resp.offset
    } else {
        offset.saturating_add(resp.bytes_written as i64)
    };
    update_hostfs_offset(fd, remote_fd, offset, next_offset);
    let msg: Message = SyscallWriteResponse::build(
        source_tid,
        resp.bytes_written,
        ProcessIdentifier::VFSD,
        MessageType::Ipc,
    );
    response_context.send(&msg);
}

/// Builds the reply of a positional read from the response of hostfsd, with at most `count` bytes.
fn partial_read_reply(
    source_tid: ThreadIdentifier,
    count: usize,
    response: &::hostfs_api::ReadResponse,
) -> Message {
    use ::syscall::unistd::message::PartialReadResponse;

    if response.bytes_read < 0 {
        return build_error(source_tid, hostfs_error_to_code(response.bytes_read));
    }
    let n: usize = (response.bytes_read as usize)
        .min(count)
        .min(PartialReadResponse::BUFFER_SIZE);
    let mut buffer: [u8; PartialReadResponse::BUFFER_SIZE] =
        [0u8; PartialReadResponse::BUFFER_SIZE];
    buffer[..n].copy_from_slice(&response.data[..n]);
    PartialReadResponse::build(
        source_tid,
        n as i32,
        buffer,
        ProcessIdentifier::VFSD,
        MessageType::Ipc,
    )
}

/// Builds the reply of a positional write from the response of hostfsd.
fn partial_write_reply(
    source_tid: ThreadIdentifier,
    response: &::hostfs_api::WriteResponse,
) -> Message {
    use ::syscall::unistd::message::PartialWriteResponse;

    if response.bytes_written < 0 {
        return build_error(source_tid, hostfs_error_to_code(response.bytes_written));
    }
    PartialWriteResponse::build(
        source_tid,
        response.bytes_written,
        ProcessIdentifier::VFSD,
        MessageType::Ipc,
    )
}

fn complete_seek(
    response_context: ResponseContext,
    fd: i32,
    remote_fd: i32,
    previous_offset: i64,
    response_payload: &[u8; Message::PAYLOAD_SIZE],
) {
    use ::syscall::unistd::message::SeekResponse;

    let source_tid: ThreadIdentifier = response_context.source_tid();
    let resp: ::hostfs_api::LseekResponse = ::hostfs_api::LseekResponse::decode(response_payload);
    if resp.offset < 0 {
        response_context.send(&build_error(source_tid, hostfs_error_to_code(resp.offset as i32)));
        return;
    }
    update_hostfs_offset(fd, remote_fd, previous_offset, resp.offset);
    let msg: Message =
        SeekResponse::build(source_tid, resp.offset, ProcessIdentifier::VFSD, MessageType::Ipc);
    response_context.send(&msg);
}

fn update_hostfs_offset(fd: i32, remote_fd: i32, expected: i64, next: i64) {
    use ::sysapi::unistd::file_seek::{
        SEEK_CUR,
        SEEK_SET,
    };

    if ::vfs::fd::vfs_hostfs_remote_fd(fd) != Some(remote_fd)
        || ::vfs::fd::vfs_lseek(fd, 0, SEEK_CUR) != Ok(expected)
    {
        return;
    }
    if let Err(error) = ::vfs::fd::vfs_lseek(fd, next, SEEK_SET) {
        ::syslog::warn!("failed to update hostfs virtual offset (fd={}, error={:?})", fd, error);
    }
}

/// Groups of operations that share the same "decode status code, send success/error" pattern.
enum OpGroup {
    Flush,
    Truncate,
    UpdateTimes,
    UpdateTimesAt,
    Chmod,
    Fchmod,
    Access,
    Mkdir,
    Rmdir,
    Unlink,
    Rename,
    Chown,
    ChownAt,
    Link,
    Symlink,
}

fn complete_status(
    response_context: ResponseContext,
    response_payload: &[u8; Message::PAYLOAD_SIZE],
    group: OpGroup,
) {
    let source_tid: ThreadIdentifier = response_context.source_tid();
    let ds: usize = ::hostfs_api::HOSTFS_DATA_START;
    let status: i32 = i32::from_le_bytes(response_payload[ds..ds + 4].try_into().unwrap_or([0; 4]));
    if status < 0 {
        response_context.send(&build_error(source_tid, hostfs_error_to_code(status)));
        return;
    }
    let msg: Message = match group {
        OpGroup::Flush => {
            use ::syscall::unistd::message::FileSyncResponse;
            FileSyncResponse::build(source_tid, 0, ProcessIdentifier::VFSD, MessageType::Ipc)
        },
        OpGroup::Truncate => {
            use ::syscall::unistd::message::FileTruncateResponse;
            FileTruncateResponse::build(source_tid, 0, ProcessIdentifier::VFSD, MessageType::Ipc)
        },
        OpGroup::UpdateTimes => {
            use ::syscall::sys::stat::message::UpdateFileAccessTimeResponse;
            UpdateFileAccessTimeResponse::build(
                source_tid,
                0,
                ProcessIdentifier::VFSD,
                MessageType::Ipc,
            )
        },
        OpGroup::UpdateTimesAt => {
            use ::syscall::sys::stat::message::UpdateFileAccessTimeAtResponse;
            UpdateFileAccessTimeAtResponse::build(
                source_tid,
                0,
                ProcessIdentifier::VFSD,
                MessageType::Ipc,
            )
        },
        OpGroup::Chmod => {
            use ::syscall::sys::stat::message::FileChmodAtResponse;
            FileChmodAtResponse::build(source_tid, ProcessIdentifier::VFSD, MessageType::Ipc)
        },
        OpGroup::Fchmod => {
            use ::syscall::sys::stat::message::FileChmodResponse;
            FileChmodResponse::build(source_tid, ProcessIdentifier::VFSD, MessageType::Ipc)
        },
        OpGroup::Access => {
            use ::syscall::unistd::message::FileAccessAtResponse;
            FileAccessAtResponse::build(source_tid, ProcessIdentifier::VFSD, MessageType::Ipc)
        },
        OpGroup::Mkdir => {
            use ::syscall::sys::stat::message::MakeDirectoryAtResponse;
            MakeDirectoryAtResponse::build(source_tid, 0, ProcessIdentifier::VFSD, MessageType::Ipc)
        },
        OpGroup::Rmdir | OpGroup::Unlink => {
            use ::syscall::fcntl::message::UnlinkAtResponse;
            UnlinkAtResponse::build(source_tid, 0, ProcessIdentifier::VFSD, MessageType::Ipc)
        },
        OpGroup::Rename => {
            use ::syscall::fcntl::message::RenameAtResponse;
            RenameAtResponse::build(source_tid, 0, ProcessIdentifier::VFSD, MessageType::Ipc)
        },
        OpGroup::Chown => {
            use ::syscall::unistd::message::FileChownResponse;
            FileChownResponse::build(source_tid, ProcessIdentifier::VFSD, MessageType::Ipc)
        },
        OpGroup::ChownAt => {
            use ::syscall::unistd::message::FileChownAtResponse;
            FileChownAtResponse::build(source_tid, ProcessIdentifier::VFSD, MessageType::Ipc)
        },
        OpGroup::Link => {
            use ::syscall::unistd::message::LinkAtResponse;
            LinkAtResponse::build(source_tid, 0, ProcessIdentifier::VFSD, MessageType::Ipc)
        },
        OpGroup::Symlink => {
            use ::syscall::unistd::message::SymbolicLinkAtResponse;
            SymbolicLinkAtResponse::build(source_tid, 0, ProcessIdentifier::VFSD, MessageType::Ipc)
        },
    };
    response_context.send(&msg);
}

/// Maps a negative hostfsd error code back to an [`ErrorCode`].
///
/// These codes are defined in the `hostfs-api` crate as `HOSTFS_ERR_*` constants.
fn hostfs_error_to_code(code: i32) -> ErrorCode {
    match code {
        ::hostfs_api::HOSTFS_ERR_NOT_PERMITTED => ErrorCode::OperationNotPermitted,
        ::hostfs_api::HOSTFS_ERR_NOT_FOUND => ErrorCode::NoSuchEntry,
        ::hostfs_api::HOSTFS_ERR_BAD_FD => ErrorCode::BadFile,
        ::hostfs_api::HOSTFS_ERR_PERMISSION => ErrorCode::PermissionDenied,
        ::hostfs_api::HOSTFS_ERR_BUSY => ErrorCode::ResourceBusy,
        ::hostfs_api::HOSTFS_ERR_EXISTS => ErrorCode::EntryExists,
        ::hostfs_api::HOSTFS_ERR_CROSS_DEVICE => ErrorCode::CrossDeviceLink,
        ::hostfs_api::HOSTFS_ERR_NOT_DIR => ErrorCode::InvalidDirectory,
        ::hostfs_api::HOSTFS_ERR_IS_DIR => ErrorCode::IsDirectory,
        ::hostfs_api::HOSTFS_ERR_INVALID => ErrorCode::InvalidArgument,
        ::hostfs_api::HOSTFS_ERR_READ_ONLY => ErrorCode::ReadOnlyFileSystem,
        ::hostfs_api::HOSTFS_ERR_NOT_EMPTY => ErrorCode::DirectoryNotEmpty,
        ::hostfs_api::HOSTFS_ERR_LOOP => ErrorCode::SymbolicLinkLoop,
        ::hostfs_api::HOSTFS_ERR_OVERFLOW => ErrorCode::ValueOverflow,
        ::hostfs_api::HOSTFS_ERR_NOT_SUPPORTED => ErrorCode::OperationNotSupported,
        _ => ErrorCode::IoErr,
    }
}

fn complete_stat(
    response_context: ResponseContext,
    response_payload: &[u8; Message::PAYLOAD_SIZE],
    times: Option<StatTimesResponse>,
) {
    use ::sysapi::{
        sys_stat::{
            file_mode,
            file_type,
            stat,
        },
        sys_types::off_t,
        time::timespec,
    };
    use ::syscall::{
        message::MessagePartitioner,
        sys::stat::message::FileStatAtResponse,
    };

    let source_tid: ThreadIdentifier = response_context.source_tid();
    let resp: ::hostfs_api::StatResponse = ::hostfs_api::StatResponse::decode(response_payload);

    // Check the explicit status field for errors.
    if resp.status < 0 {
        let code: ErrorCode = hostfs_error_to_code(resp.status);
        response_context.send(&build_error(source_tid, code));
        return;
    }

    let Some(times): Option<StatTimesResponse> = times else {
        ::syslog::error!("successful stat response missing timestamps");
        response_context.send(&build_error(source_tid, ErrorCode::IoErr));
        return;
    };
    let is_dir: bool = resp.is_dir != 0;
    let mode: u32 = if resp.mode != 0 {
        // Use host-provided mode, adding file type bits.
        let type_bits: u32 = if is_dir {
            file_type::S_IFDIR
        } else {
            file_type::S_IFREG
        };
        type_bits | (resp.mode & 0o7777)
    } else {
        // Fallback: synthesize mode like local VFS does.
        if is_dir {
            file_type::S_IFDIR | file_mode::S_IRWXU
        } else {
            file_type::S_IFREG | file_mode::S_IRUSR | file_mode::S_IWUSR
        }
    };

    let st = stat {
        st_dev: FilesystemDeviceId::HostFs.into(),
        st_ino: HostFsInodeId::Fallback.into(),
        st_mode: mode,
        st_nlink: if is_dir {
            STAT_NLINK_DIR
        } else {
            STAT_NLINK_FILE
        },
        st_uid: usize::from(UserIdentifier::ROOT) as _,
        st_gid: usize::from(GroupIdentifier::ROOT) as _,
        st_rdev: 0,
        st_size: resp.size as off_t,
        st_atim: timespec {
            tv_sec: times.atim.tv_sec,
            tv_nsec: times.atim.tv_nsec as _,
        },
        st_mtim: timespec {
            tv_sec: times.mtim.tv_sec,
            tv_nsec: times.mtim.tv_nsec as _,
        },
        st_ctim: timespec {
            tv_sec: times.ctim.tv_sec,
            tv_nsec: times.ctim.tv_nsec as _,
        },
        st_blksize: STAT_BLOCK_SIZE,
        st_blocks: resp.size.div_ceil(STAT_SECTOR_SIZE) as off_t,
    };

    let response: FileStatAtResponse = FileStatAtResponse::new(st);
    match response.into_parts(source_tid, ProcessIdentifier::VFSD, MessageType::Ipc) {
        Ok(parts) => {
            for part in parts {
                response_context.send(&part);
            }
        },
        Err(e) => {
            ::syslog::error!("complete_stat: into_parts failed (error={:?})", e);
            response_context.send(&build_error(source_tid, ErrorCode::IoErr));
        },
    }
}

/// Completes a statvfs with the block counts of its first response and, after a success, the
/// file-node counts of its continuation.
fn complete_statvfs(
    response_context: ResponseContext,
    response_payload: &[u8; Message::PAYLOAD_SIZE],
    files: Option<StatVfsFilesResponse>,
) {
    use ::sysapi::sys_statvfs::{
        FileSystemStatistics,
        ST_NOSUID,
        ST_RDONLY,
    };

    let source_tid: ThreadIdentifier = response_context.source_tid();
    let blocks: StatVfsResponse = StatVfsResponse::decode(response_payload);
    if blocks.status < 0 {
        response_context.send(&build_error(source_tid, hostfs_error_to_code(blocks.status)));
        return;
    }
    let Some(files): Option<StatVfsFilesResponse> = files else {
        ::syslog::error!("successful statvfs response missing file-node counts");
        response_context.send(&build_error(source_tid, ErrorCode::IoErr));
        return;
    };
    // Nanvix has no set-user-ID or set-group-ID semantics, so every file system ignores the bits.
    // The casts widen `c_ulong` (u32) on x86 but are identity casts on x86_64 (c_ulong = u64).
    #[cfg_attr(target_arch = "x86_64", allow(clippy::unnecessary_cast))]
    let f_flag: u64 = if files.flags & STATVFS_READ_ONLY != 0 {
        (ST_NOSUID | ST_RDONLY) as u64
    } else {
        ST_NOSUID as u64
    };
    let stats: FileSystemStatistics = FileSystemStatistics {
        f_bsize: u64::from(files.bsize),
        f_frsize: blocks.frsize,
        f_blocks: blocks.blocks,
        f_bfree: blocks.bfree,
        f_bavail: blocks.bavail,
        f_files: files.files,
        f_ffree: files.ffree,
        f_favail: files.favail,
        f_fsid: FilesystemDeviceId::HostFs.into(),
        f_flag,
        f_namemax: u64::from(files.namemax),
    };
    for response in crate::handler::build_statvfs_response(source_tid, stats) {
        response_context.send(&response);
    }
}

/// Completes a long-form (multi-part) readlink response, which also carries a long path of a
/// directory for `fchdir`.
///
/// `body` is the assembled response body in the wire format
/// `[op_id:4][status:4][target_len:2][target:N]`. The op_id has already been
/// consumed by the caller to look up the pending op, but it remains in `body` and
/// is skipped here.
pub(crate) fn complete_readlink_long(pending: PendingOp, body: &[u8]) {
    use ::syscall::{
        message::MessagePartitioner,
        unistd::message::ReadLinkAtResponse,
    };

    let response_context: ResponseContext = pending.response_context;
    let source_tid: ThreadIdentifier = pending.source_tid;

    let bufsiz: Option<usize> = match pending.kind {
        PendingOpKind::Readlink { bufsiz } => Some(bufsiz),
        PendingOpKind::Fchdir => None,
        _ => {
            ::syslog::error!("complete_readlink_long: pending operation is not readlink or fchdir");
            response_context.send(&build_error(source_tid, ErrorCode::IoErr));
            return;
        },
    };

    let resp: ::hostfs_api::long_msg::LongReadlinkResponse<'_> =
        match ::hostfs_api::long_msg::deserialize_long_readlink_response(body) {
            Some(r) => r,
            None => {
                ::syslog::error!(
                    "complete_readlink_long: failed to deserialize response body (len={})",
                    body.len()
                );
                response_context.send(&build_error(source_tid, ErrorCode::IoErr));
                return;
            },
        };

    if resp.status < 0 {
        response_context.send(&build_error(source_tid, hostfs_error_to_code(resp.status)));
        return;
    }
    let Some(bufsiz) = bufsiz else {
        ::vfs::fd::set_current_process(pending.source_pid);
        complete_fchdir(response_context, resp.status, resp.target);
        return;
    };

    // Truncate to the caller's buffer size, matching POSIX readlink semantics.
    let copy_len: usize = resp.target.len().min(bufsiz);
    let buffer: alloc::vec::Vec<u8> = resp.target[..copy_len].to_vec();

    let response: ReadLinkAtResponse = match ReadLinkAtResponse::new(buffer) {
        Ok(r) => r,
        Err(e) => {
            ::syslog::error!("complete_readlink_long: build response failed (error={:?})", e);
            response_context.send(&build_error(source_tid, ErrorCode::IoErr));
            return;
        },
    };
    match response.into_parts(source_tid, ProcessIdentifier::VFSD, MessageType::Ipc) {
        Ok(parts) => {
            for part in parts {
                response_context.send(&part);
            }
        },
        Err(e) => {
            ::syslog::error!("complete_readlink_long: into_parts failed (error={:?})", e);
            response_context.send(&build_error(source_tid, ErrorCode::IoErr));
        },
    }
}

fn complete_readlink(
    response_context: ResponseContext,
    response_payload: &[u8; Message::PAYLOAD_SIZE],
    bufsiz: usize,
) {
    use ::syscall::{
        message::MessagePartitioner,
        unistd::message::ReadLinkAtResponse,
    };

    let source_tid: ThreadIdentifier = response_context.source_tid();
    let resp: ::hostfs_api::ReadlinkResponse =
        match ::hostfs_api::ReadlinkResponse::decode(response_payload) {
            Some(r) => r,
            None => {
                ::syslog::error!("complete_readlink: failed to decode response");
                response_context.send(&build_error(source_tid, ErrorCode::IoErr));
                return;
            },
        };

    if resp.status < 0 {
        response_context.send(&build_error(source_tid, hostfs_error_to_code(resp.status)));
        return;
    }

    let target_len: usize = resp.target_len as usize;
    let max: usize = target_len.min(resp.target.len()).min(bufsiz);
    let buffer: alloc::vec::Vec<u8> = resp.target[..max].to_vec();

    let response: ReadLinkAtResponse = match ReadLinkAtResponse::new(buffer) {
        Ok(r) => r,
        Err(e) => {
            ::syslog::error!("complete_readlink: build response failed (error={:?})", e);
            response_context.send(&build_error(source_tid, ErrorCode::IoErr));
            return;
        },
    };
    match response.into_parts(source_tid, ProcessIdentifier::VFSD, MessageType::Ipc) {
        Ok(parts) => {
            for part in parts {
                response_context.send(&part);
            }
        },
        Err(e) => {
            ::syslog::error!("complete_readlink: into_parts failed (error={:?})", e);
            response_context.send(&build_error(source_tid, ErrorCode::IoErr));
        },
    }
}

fn complete_lstat(
    response_context: ResponseContext,
    response_payload: &[u8; Message::PAYLOAD_SIZE],
    times: Option<StatTimesResponse>,
) {
    use ::sysapi::{
        sys_stat::{
            file_mode,
            file_type,
            stat,
        },
        sys_types::off_t,
        time::timespec,
    };
    use ::syscall::{
        message::MessagePartitioner,
        sys::stat::message::FileStatAtResponse,
    };

    let source_tid: ThreadIdentifier = response_context.source_tid();
    let resp: ::hostfs_api::LstatResponse =
        match ::hostfs_api::LstatResponse::decode(response_payload) {
            Some(r) => r,
            None => {
                ::syslog::error!("complete_lstat: failed to decode response");
                response_context.send(&build_error(source_tid, ErrorCode::IoErr));
                return;
            },
        };

    if resp.status < 0 {
        response_context.send(&build_error(source_tid, hostfs_error_to_code(resp.status)));
        return;
    }

    let Some(times): Option<StatTimesResponse> = times else {
        ::syslog::error!("successful lstat response missing timestamps");
        response_context.send(&build_error(source_tid, ErrorCode::IoErr));
        return;
    };
    let type_bits: u32 = match resp.kind {
        ::hostfs_api::file_kind::DIRECTORY => file_type::S_IFDIR,
        ::hostfs_api::file_kind::SYMLINK => file_type::S_IFLNK,
        ::hostfs_api::file_kind::REGULAR => file_type::S_IFREG,
        _ => file_type::S_IFREG,
    };
    // Mask `resp.mode` down to permission bits before OR-ing with our canonical
    // `type_bits`. On Unix hosts `resp.mode` is the raw `st_mode` (already includes
    // type bits); on Windows it is a synthetic value built by hostfsd that also
    // includes synthetic type bits. The mask strips those in both cases so the
    // file-type bits are unambiguously driven by `resp.kind` (the authoritative
    // discriminant on the wire).
    let mode: u32 = if resp.mode != 0 {
        type_bits | (resp.mode & 0o7777)
    } else {
        match resp.kind {
            ::hostfs_api::file_kind::DIRECTORY => file_type::S_IFDIR | file_mode::S_IRWXU,
            ::hostfs_api::file_kind::SYMLINK => {
                file_type::S_IFLNK | file_mode::S_IRUSR | file_mode::S_IWUSR
            },
            _ => file_type::S_IFREG | file_mode::S_IRUSR | file_mode::S_IWUSR,
        }
    };
    let is_dir: bool = resp.kind == ::hostfs_api::file_kind::DIRECTORY;

    let st = stat {
        st_dev: FilesystemDeviceId::HostFs.into(),
        st_ino: HostFsInodeId::Fallback.into(),
        st_mode: mode,
        st_nlink: if is_dir {
            STAT_NLINK_DIR
        } else {
            STAT_NLINK_FILE
        },
        st_uid: usize::from(UserIdentifier::ROOT) as _,
        st_gid: usize::from(GroupIdentifier::ROOT) as _,
        st_rdev: 0,
        st_size: resp.size as off_t,
        st_atim: timespec {
            tv_sec: times.atim.tv_sec,
            tv_nsec: times.atim.tv_nsec as _,
        },
        st_mtim: timespec {
            tv_sec: times.mtim.tv_sec,
            tv_nsec: times.mtim.tv_nsec as _,
        },
        st_ctim: timespec {
            tv_sec: times.ctim.tv_sec,
            tv_nsec: times.ctim.tv_nsec as _,
        },
        st_blksize: STAT_BLOCK_SIZE,
        st_blocks: resp.size.div_ceil(STAT_SECTOR_SIZE) as off_t,
    };

    let response: FileStatAtResponse = FileStatAtResponse::new(st);
    match response.into_parts(source_tid, ProcessIdentifier::VFSD, MessageType::Ipc) {
        Ok(parts) => {
            for part in parts {
                response_context.send(&part);
            }
        },
        Err(e) => {
            ::syslog::error!("complete_lstat: into_parts failed (error={:?})", e);
            response_context.send(&build_error(source_tid, ErrorCode::IoErr));
        },
    }
}

/// Completes a deferred hostfs `chdir`: the pending path-stat has returned, so
/// commit the cwd when the target is a directory, else surface `ENOTDIR`.
fn complete_chdir(
    response_context: ResponseContext,
    response_payload: &[u8; Message::PAYLOAD_SIZE],
    path: RoutedHostPath,
) {
    let source_tid = response_context.source_tid();
    let resp = match LstatResponse::decode(response_payload) {
        Some(r) => r,
        None => {
            error!("complete_chdir: failed to decode response");
            response_context.send(&build_error(source_tid, ErrorCode::IoErr));
            return;
        },
    };

    if resp.status < 0 {
        response_context.send(&build_error(source_tid, hostfs_error_to_code(resp.status)));
        return;
    }

    if resp.kind != file_kind::DIRECTORY {
        response_context.send(&build_error(source_tid, ErrorCode::InvalidDirectory));
        return;
    }

    vfs_set_cwd(path.into_guest_path());
    response_context.send(&ChangeDirectoryResponse::build(
        source_tid,
        ProcessIdentifier::VFSD,
        MessageType::Ipc,
    ));
}

/// Completes a deferred hostfs `fchdir`: hostfsd has returned `status` and the current path of the
/// directory from the hostfs mount point, which becomes the cwd.
fn complete_fchdir(response_context: ResponseContext, status: i32, path: &[u8]) {
    use crate::error::fat32_to_error_code;
    use ::alloc::{
        format,
        string::String,
    };
    use ::hostfs_api::HOSTFS_MOUNT_PATH;
    use ::sysapi::fcntl::atflags::AT_FDCWD;
    use ::syscall::unistd::message::FileChdirResponse;
    use ::vfs::path::vfs_resolve_path;

    let source_tid: ThreadIdentifier = response_context.source_tid();
    if status < 0 {
        response_context.send(&build_error(source_tid, hostfs_error_to_code(status)));
        return;
    }
    // hostfsd spells the path with the names of guest paths, which are UTF-8.
    let Ok(path) = ::core::str::from_utf8(path) else {
        error!("complete_fchdir: path is not UTF-8");
        response_context.send(&build_error(source_tid, ErrorCode::IoErr));
        return;
    };
    let cwd: String = if path.is_empty() {
        String::from(HOSTFS_MOUNT_PATH)
    } else {
        format!("{HOSTFS_MOUNT_PATH}/{path}")
    };
    match vfs_resolve_path(AT_FDCWD, &cwd) {
        Ok(cwd) => {
            vfs_set_cwd(cwd);
            response_context.send(&FileChdirResponse::build(
                source_tid,
                ProcessIdentifier::VFSD,
                MessageType::Ipc,
            ));
        },
        Err(error) => response_context.send(&build_error(source_tid, fat32_to_error_code(&error))),
    }
}

#[cfg(test)]
mod tests;
