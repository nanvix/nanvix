// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Host filesystem forwarding module for vfsd.
//!
//! This module handles forwarding VFS operations to the host filesystem daemon (hostfsd)
//! via IKC messages. When a file path resolves to the hostfs mount point (`/mnt`), vfsd
//! sends a request to hostfsd and a pending operation record is created. The main event
//! loop completes the operation when the IKC response arrives.
//!
//! # Protocol
//!
//! vfsd sends IKC messages with `hostfs-api` encoding to hostfsd. The response arrives
//! asynchronously in the main event loop as an IKC message and is dispatched via the
//! pending operation queue.

use ::hostfs_api::{
    OperationId,
    long_msg::RequestPath,
    *,
};
use ::sys::{
    error::ErrorCode,
    ipc::{
        Message,
        MessageReceiver,
        MessageSender,
        MessageType,
        RequestIdentifier,
    },
    pm::{
        ProcessIdentifier,
        ThreadIdentifier,
    },
};
use ::sysapi::time::timespec;
use ::syscall::{
    SystemCallMessageKind,
    message::SystemCallMessagePart,
};
use ::vfs::path::ResolvedPath;

extern crate alloc;

use core::sync::atomic::{
    AtomicBool,
    Ordering,
};

//==================================================================================================
// Constants
//==================================================================================================

/// Mount path prefix that routes to the host filesystem.
pub use ::hostfs_api::HOSTFS_MOUNT_PATH;

//==================================================================================================
// State
//==================================================================================================

/// Whether hostfs is enabled (set during initialization when the host filesystem
/// daemon is available to serve file operations for paths under /mnt).
static HOSTFS_ENABLED: AtomicBool = AtomicBool::new(false);

/// Enables the hostfs forwarding subsystem.
pub fn enable() {
    HOSTFS_ENABLED.store(true, Ordering::Release);
}

/// Disables the hostfs forwarding subsystem.
pub fn disable() {
    HOSTFS_ENABLED.store(false, Ordering::Release);
}

/// Returns whether hostfs forwarding is enabled.
pub fn is_enabled() -> bool {
    HOSTFS_ENABLED.load(Ordering::Acquire)
}

//==================================================================================================
// Path Routing
//==================================================================================================

/// Backend selected for an anchored guest path, without inspecting object metadata.
#[derive(Debug)]
pub(crate) enum RoutedPath {
    /// A guest path for the local VFS to normalize and dispatch.
    Local(ResolvedPath),
    /// A hostfs path whose spelling must be preserved until host-side resolution.
    Host(RoutedHostPath),
}

/// A routed hostfs path and the guest spelling needed by deferred open/chdir completion.
///
/// The guest form must be retained separately: both `/mnt` and `/mnt/` have an empty
/// host-relative payload, but the original guest spelling belongs in descriptor/cwd state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RoutedHostPath {
    guest: ResolvedPath,
    relative: HostResolvedPath,
    /// Remote descriptor of the directory that `relative` is relative to, or [`HOSTFS_NO_BASE`]
    /// for a path relative to the hostfs mount point.
    base: i32,
}

impl RoutedHostPath {
    /// Checks the hostfs mount boundary without normalizing components or inspecting the host.
    pub(crate) fn new(guest: ResolvedPath) -> Result<Self, i32> {
        let relative = HostResolvedPath::from_guest_path(guest.as_str())?;
        Ok(Self {
            guest,
            relative,
            base: HOSTFS_NO_BASE,
        })
    }

    /// Makes hostfsd resolve `path`, a relative path, from the directory of the remote descriptor
    /// `base`, which follows that directory wherever a rename takes it, rather than from the guest
    /// path that the directory was opened with. The guest path stays for descriptor bookkeeping.
    pub(crate) fn at(self, base: i32, path: &str) -> Result<Self, i32> {
        Ok(Self {
            relative: HostResolvedPath::from_wire(path.into())?,
            base,
            ..self
        })
    }

    /// Returns the checked path to send to hostfsd, with the base that it is relative to.
    pub(crate) fn host_path(&self) -> RequestPath<'_> {
        RequestPath::at(self.base, self.relative.as_str().as_bytes())
    }

    /// Returns the guest spelling retained for descriptor/cwd bookkeeping.
    pub(crate) fn into_guest_path(self) -> ResolvedPath {
        self.guest
    }
}

/// Routes a joined guest path without FAT normalization or a mount-table lookup.
///
/// With hostfs enabled, `/mnt` and `/mnt/` select its root (empty host-relative path),
/// `/mnt/file` sends `file`, and `/mnt/a/../b` sends `a/../b` for the host to interpret.
/// `/mntfoo/file` stays local: the prefix must end at a separator, not inside a component.
/// With hostfs disabled, every path stays local.
pub(crate) fn route_path(path: ResolvedPath) -> Result<RoutedPath, ErrorCode> {
    let guest = path.as_str();
    let is_host = guest == HOSTFS_MOUNT_PATH
        || guest
            .strip_prefix(HOSTFS_MOUNT_PATH)
            .is_some_and(|suffix| suffix.starts_with('/'));
    if is_enabled() && is_host {
        RoutedHostPath::new(path)
            .map(RoutedPath::Host)
            .map_err(|_| ErrorCode::InvalidArgument)
    } else {
        Ok(RoutedPath::Local(path))
    }
}

//==================================================================================================
// IKC Request Sending
//==================================================================================================

/// Sends a hostfs IKC request to the host. Returns `true` on success.
///
/// This function does NOT wait for a response. The caller must register a pending
/// operation so that the main event loop can complete it when the IKC response arrives.
///
/// NOTE: `__kcall_send` may block if the kernel IKC send queue is full. In practice, the
/// queue depth is large enough that this behaves as non-blocking under normal load. Under
/// heavy write traffic, the caller (vfsd event loop) may stall briefly until a slot opens.
pub fn send_request(payload: &[u8; Message::PAYLOAD_SIZE]) -> bool {
    let message: Message = Message::new(
        MessageSender::VFSD,
        MessageReceiver::KERNEL,
        MessageType::Ikc,
        None,
        *payload,
    );

    if let Err(e) = ::sys::kcall::ipc::__kcall_send(&message) {
        ::syslog::error!("hostfs: failed to send IKC request (error={:?})", e);
        return false;
    }
    true
}

/// Sends a multi-part hostfs IKC request to the host.
///
/// The serialized request bytes are split into `SystemCallMessagePart::PAYLOAD_SIZE`
/// chunks and each chunk is sent as a separate IKC message with the given header.
/// The hostfsd assembler on the host side collects the parts and reconstructs the
/// full request.
fn send_long_request(
    data: &[u8],
    header: SystemCallMessageKind,
    op_id: OperationId,
) -> Result<(), ErrorCode> {
    if !long_msg::is_valid_long_message_size(data.len()) {
        return Err(ErrorCode::InvalidArgument);
    }

    let num_parts: u16 = data
        .len()
        .div_ceil(SystemCallMessagePart::PAYLOAD_SIZE)
        .try_into()
        .map_err(|_| ErrorCode::InvalidArgument)?;

    for (part_number, chunk) in data.chunks(SystemCallMessagePart::PAYLOAD_SIZE).enumerate() {
        let mut payload = [0u8; SystemCallMessagePart::PAYLOAD_SIZE];
        payload[..chunk.len()].copy_from_slice(chunk);

        let mut message: Message = SystemCallMessagePart::build_request(
            ThreadIdentifier::VFSD,
            header,
            num_parts,
            part_number as u16,
            chunk.len() as u8,
            payload,
            ProcessIdentifier::KERNEL,
            MessageType::Ikc,
        )
        .map_err(|_| ErrorCode::InvalidArgument)?;
        RequestIdentifier::from_raw(u32::from_le_bytes(op_id.to_le_bytes())).write_to(&mut message);

        if let Err(e) = ::sys::kcall::ipc::__kcall_send(&message) {
            ::syslog::error!(
                "hostfs: failed to send long IKC request part {}/{} (error={:?})",
                part_number + 1,
                num_parts,
                e
            );
            return Err(ErrorCode::IoErr);
        }
    }

    Ok(())
}

//==================================================================================================
// High-Level Operation Forwarding (non-blocking send)
//==================================================================================================

/// Sends an OPEN request to hostfsd as a multi-part IKC message.
pub fn send_open_request(
    path: RequestPath<'_>,
    flags: i32,
    mode: u32,
    op_id: OperationId,
) -> Result<(), ErrorCode> {
    let buf = long_msg::serialize_long_open_request(op_id, flags, mode, path)
        .ok_or(ErrorCode::InvalidArgument)?;

    send_long_request(&buf, SystemCallMessageKind::HostFsOpenRequestPart, op_id)
}

/// Sends a CLOSE request to hostfsd.
pub fn send_close_request(remote_fd: i32, op_id: OperationId) -> Result<(), ErrorCode> {
    let payload: [u8; Message::PAYLOAD_SIZE] = CloseRequest { fd: remote_fd }
        .serialize(SystemCallMessageKind::HostFsCloseRequest as u16, op_id);

    if send_request(&payload) {
        Ok(())
    } else {
        Err(ErrorCode::IoErr)
    }
}

/// Sends a READ request to hostfsd.
pub fn send_read_request(
    remote_fd: i32,
    count: usize,
    offset: i64,
    op_id: OperationId,
) -> Result<(), ErrorCode> {
    let count: u32 = count.min(MAX_INLINE_READ_DATA) as u32;
    let payload: [u8; Message::PAYLOAD_SIZE] = ReadRequest {
        fd: remote_fd,
        count,
        offset,
    }
    .serialize(SystemCallMessageKind::HostFsReadRequest as u16, op_id);

    if send_request(&payload) {
        Ok(())
    } else {
        Err(ErrorCode::IoErr)
    }
}

/// Sends a WRITE request to hostfsd.
pub fn send_write_request(
    remote_fd: i32,
    buf: &[u8],
    offset: i64,
    op_id: OperationId,
) -> Result<(), ErrorCode> {
    let payload: [u8; Message::PAYLOAD_SIZE] = WriteRequest::from_slice(remote_fd, offset, buf)
        .serialize(SystemCallMessageKind::HostFsWriteRequest as u16, op_id);

    if send_request(&payload) {
        Ok(())
    } else {
        Err(ErrorCode::IoErr)
    }
}

/// Sends a SEEK request to hostfsd.
pub fn send_lseek_request(
    remote_fd: i32,
    offset: i64,
    whence: i32,
    op_id: OperationId,
) -> Result<(), ErrorCode> {
    let payload: [u8; Message::PAYLOAD_SIZE] = LseekRequest {
        fd: remote_fd,
        offset,
        whence,
    }
    .serialize(SystemCallMessageKind::HostFsLseekRequest as u16, op_id);

    if send_request(&payload) {
        Ok(())
    } else {
        Err(ErrorCode::IoErr)
    }
}

/// Sends a TRUNCATE request to hostfsd.
pub fn send_truncate_request(
    remote_fd: i32,
    length: i64,
    op_id: OperationId,
) -> Result<(), ErrorCode> {
    let payload: [u8; Message::PAYLOAD_SIZE] = TruncateRequest {
        fd: remote_fd,
        length,
    }
    .serialize(SystemCallMessageKind::HostFsTruncateRequest as u16, op_id);

    if send_request(&payload) {
        Ok(())
    } else {
        Err(ErrorCode::IoErr)
    }
}

/// Sends a descriptor-based CHOWN request to hostfsd.
pub fn send_chown_request(
    remote_fd: i32,
    owner: u32,
    group: u32,
    op_id: OperationId,
) -> Result<(), ErrorCode> {
    let payload: [u8; Message::PAYLOAD_SIZE] = ChownRequest {
        fd: remote_fd,
        owner,
        group,
    }
    .serialize(SystemCallMessageKind::HostFsChownRequest as u16, op_id);

    if send_request(&payload) {
        Ok(())
    } else {
        Err(ErrorCode::IoErr)
    }
}

/// Sends a FLUSH (fsync) request to hostfsd.
pub fn send_flush_request(remote_fd: i32, op_id: OperationId) -> Result<(), ErrorCode> {
    let payload: [u8; Message::PAYLOAD_SIZE] = FlushRequest { fd: remote_fd }
        .serialize(SystemCallMessageKind::HostFsFlushRequest as u16, op_id);

    if send_request(&payload) {
        Ok(())
    } else {
        Err(ErrorCode::IoErr)
    }
}

/// Sends a descriptor-based timestamp update request to hostfsd.
pub fn send_update_times_request(
    remote_fd: i32,
    times: &[timespec; 2],
    op_id: OperationId,
) -> Result<(), ErrorCode> {
    let payload: [u8; Message::PAYLOAD_SIZE] = UpdateTimesRequest {
        fd: remote_fd,
        times: *times,
    }
    .serialize(SystemCallMessageKind::HostFsUpdateTimesRequest as u16, op_id);

    if send_request(&payload) {
        Ok(())
    } else {
        Err(ErrorCode::IoErr)
    }
}

/// Sends a MKDIR request to hostfsd as a multi-part IKC message.
pub fn send_mkdir_request(
    path: RequestPath<'_>,
    mode: u32,
    op_id: OperationId,
) -> Result<(), ErrorCode> {
    let buf = long_msg::serialize_long_mkdir_request(op_id, mode, path)
        .ok_or(ErrorCode::InvalidArgument)?;

    send_long_request(&buf, SystemCallMessageKind::HostFsMkdirRequestPart, op_id)
}

/// Sends an RMDIR request to hostfsd as a multi-part IKC message.
pub fn send_rmdir_request(path: RequestPath<'_>, op_id: OperationId) -> Result<(), ErrorCode> {
    let buf =
        long_msg::serialize_long_rmdir_request(op_id, path).ok_or(ErrorCode::InvalidArgument)?;

    send_long_request(&buf, SystemCallMessageKind::HostFsRmdirRequestPart, op_id)
}

/// Sends an UNLINK request to hostfsd as a multi-part IKC message.
pub fn send_unlink_request(path: RequestPath<'_>, op_id: OperationId) -> Result<(), ErrorCode> {
    let buf =
        long_msg::serialize_long_unlink_request(op_id, path).ok_or(ErrorCode::InvalidArgument)?;

    send_long_request(&buf, SystemCallMessageKind::HostFsUnlinkRequestPart, op_id)
}

/// Sends an FCHMOD request to hostfsd.
pub fn send_fchmod_request(remote_fd: i32, mode: u32, op_id: OperationId) -> Result<(), ErrorCode> {
    let payload: [u8; Message::PAYLOAD_SIZE] = ChmodRequest::new(remote_fd, mode)
        .serialize(SystemCallMessageKind::HostFsFchmodRequest as u16, op_id);

    if send_request(&payload) {
        Ok(())
    } else {
        Err(ErrorCode::IoErr)
    }
}

/// Sends a CHMOD request to hostfsd.
pub fn send_chmod_request(
    path: RequestPath<'_>,
    mode: u32,
    flags: i32,
    op_id: OperationId,
) -> Result<(), ErrorCode> {
    let buf = long_msg::serialize_long_mode_path_request(op_id, mode as i32, flags, path)
        .ok_or(ErrorCode::InvalidArgument)?;

    send_long_request(&buf, SystemCallMessageKind::HostFsChmodRequestPart, op_id)
}

/// Sends an ACCESS request to hostfsd.
pub fn send_access_request(
    path: RequestPath<'_>,
    mode: i32,
    flags: i32,
    op_id: OperationId,
) -> Result<(), ErrorCode> {
    let buf = long_msg::serialize_long_mode_path_request(op_id, mode, flags, path)
        .ok_or(ErrorCode::InvalidArgument)?;

    send_long_request(&buf, SystemCallMessageKind::HostFsAccessRequestPart, op_id)
}

/// Sends a STAT request to hostfsd (by remote FD).
pub fn send_stat_request(remote_fd: i32, op_id: OperationId) -> Result<(), ErrorCode> {
    let payload: [u8; Message::PAYLOAD_SIZE] = StatRequest { fd: remote_fd }
        .serialize(SystemCallMessageKind::HostFsStatRequest as u16, op_id);

    if send_request(&payload) {
        Ok(())
    } else {
        Err(ErrorCode::IoErr)
    }
}

/// Sends a request for the statistics of the file system of a remote descriptor to hostfsd.
pub fn send_statvfs_request(remote_fd: i32, op_id: OperationId) -> Result<(), ErrorCode> {
    let payload: [u8; Message::PAYLOAD_SIZE] = StatRequest { fd: remote_fd }
        .serialize(SystemCallMessageKind::HostFsStatVfsRequest as u16, op_id);

    if send_request(&payload) {
        Ok(())
    } else {
        Err(ErrorCode::IoErr)
    }
}

/// Sends a request for the statistics of the file system of a path to hostfsd, as a multi-part IKC
/// message in the lstat wire format.
pub fn send_path_statvfs_request(
    path: RequestPath<'_>,
    op_id: OperationId,
) -> Result<(), ErrorCode> {
    let buf =
        long_msg::serialize_long_lstat_request(op_id, path).ok_or(ErrorCode::InvalidArgument)?;

    send_long_request(&buf, SystemCallMessageKind::HostFsStatVfsRequestPart, op_id)
}

/// Sends a READDIR request to hostfsd for a single directory entry at `offset`.
///
/// hostfsd serves directory listings via offset-based iteration, returning one
/// [`ReadDirEntry`](::hostfs_api::ReadDirEntry) per request (`name_len == 0` signals
/// end-of-directory). vfsd drives this as an async sweep, issuing one request per
/// entry until the caller's requested count is satisfied or the directory is exhausted.
pub fn send_readdir_request(
    remote_fd: i32,
    offset: u32,
    op_id: OperationId,
) -> Result<(), ErrorCode> {
    let payload: [u8; Message::PAYLOAD_SIZE] = ::hostfs_api::ReadDirRequest {
        fd: remote_fd,
        _reserved: 0,
        offset,
    }
    .serialize(SystemCallMessageKind::HostFsReadDirRequest as u16, op_id);

    if send_request(&payload) {
        Ok(())
    } else {
        Err(ErrorCode::IoErr)
    }
}

/// Sends a RENAME request to hostfsd as a multi-part IKC message.
pub fn send_rename_request(
    old_path: RequestPath<'_>,
    new_path: RequestPath<'_>,
    op_id: OperationId,
) -> Result<(), ErrorCode> {
    let buf = long_msg::serialize_long_rename_request(op_id, old_path, new_path)
        .ok_or(ErrorCode::InvalidArgument)?;

    send_long_request(&buf, SystemCallMessageKind::HostFsRenameRequestPart, op_id)
}

/// Sends a LINK request to hostfsd as a multi-part IKC message.
pub fn send_link_request(
    old_path: RequestPath<'_>,
    new_path: RequestPath<'_>,
    flags: i32,
    op_id: OperationId,
) -> Result<(), ErrorCode> {
    let buf = long_msg::serialize_long_link_request(op_id, flags, old_path, new_path)
        .ok_or(ErrorCode::InvalidArgument)?;

    send_long_request(&buf, SystemCallMessageKind::HostFsLinkRequestPart, op_id)
}

/// Sends a SYMLINK request to hostfsd as a multi-part IKC message.
///
/// `target` is the symlink target string (stored verbatim by the host) and `linkpath`
/// is the host-relative path where the symlink is to be created.
///
/// Unlike [`send_readlink_request`] and [`send_lstat_request`], this always uses the
/// multi-part wire format even for short payloads. Symlink has no inline single-message
/// request variant: the wire format carries two variable-length strings, which does
/// not fit cleanly in the inline payload budget. The cost of an extra IKC roundtrip is
/// acceptable since symlink creation is rare relative to readlink/lstat.
pub fn send_symlink_request(
    target: &str,
    linkpath: RequestPath<'_>,
    op_id: OperationId,
) -> Result<(), ErrorCode> {
    // The target is opaque to vfsd and stored verbatim by the host; do not strip /mnt.
    let buf = long_msg::serialize_long_symlink_request(op_id, target.as_bytes(), linkpath)
        .ok_or(ErrorCode::InvalidArgument)?;

    send_long_request(&buf, SystemCallMessageKind::HostFsSymlinkRequestPart, op_id)
}

/// Sends a READLINK request to hostfsd.
///
/// Uses the single-message inline form when the path fits within
/// [`MAX_INLINE_PATH_LEN`], and falls back to a multi-part request otherwise, which a path with a
/// base always takes.
pub fn send_readlink_request(path: RequestPath<'_>, op_id: OperationId) -> Result<(), ErrorCode> {
    // Inline fast path: avoids the multi-part assembler when the path fits.
    if path.base() == HOSTFS_NO_BASE
        && let Some(req) = ReadlinkRequest::from_path(path.path())
    {
        let payload = req.serialize(SystemCallMessageKind::HostFsReadlinkRequest as u16, op_id);
        return if send_request(&payload) {
            Ok(())
        } else {
            Err(ErrorCode::IoErr)
        };
    }

    // Serialize the multi-part body via hostfs-api.
    let buf =
        long_msg::serialize_long_readlink_request(op_id, path).ok_or(ErrorCode::InvalidArgument)?;

    send_long_request(&buf, SystemCallMessageKind::HostFsReadlinkRequestPart, op_id)
}

/// Sends a path-based CHOWN request to hostfsd.
pub fn send_chownat_request(
    path: RequestPath<'_>,
    owner: u32,
    group: u32,
    flags: i32,
    op_id: OperationId,
) -> Result<(), ErrorCode> {
    let buf = long_msg::serialize_long_chownat_request(op_id, owner, group, flags, path)
        .ok_or(ErrorCode::InvalidArgument)?;

    send_long_request(&buf, SystemCallMessageKind::HostFsChownAtRequestPart, op_id)
}

/// Sends an LSTAT request to hostfsd.
///
/// Unlike [`send_stat_request`] (which takes a remote FD), this is a path-based
/// stat that does not follow the final symbolic link component. Uses the
/// single-message inline form when the path fits within [`MAX_INLINE_PATH_LEN`],
/// and falls back to a multi-part request otherwise, which a path with a base always takes.
pub fn send_lstat_request(path: RequestPath<'_>, op_id: OperationId) -> Result<(), ErrorCode> {
    // Inline fast path: avoids the multi-part assembler when the path fits.
    if path.base() == HOSTFS_NO_BASE
        && let Some(req) = LstatRequest::from_path(path.path())
    {
        let payload = req.serialize(SystemCallMessageKind::HostFsLstatRequest as u16, op_id);
        return if send_request(&payload) {
            Ok(())
        } else {
            Err(ErrorCode::IoErr)
        };
    }

    // Serialize the multi-part body via hostfs-api.
    let buf =
        long_msg::serialize_long_lstat_request(op_id, path).ok_or(ErrorCode::InvalidArgument)?;

    send_long_request(&buf, SystemCallMessageKind::HostFsLstatRequestPart, op_id)
}

/// Sends a path-based timestamp update request to hostfsd.
pub fn send_update_times_at_request(
    path: RequestPath<'_>,
    flags: i32,
    times: &[timespec; 2],
    op_id: OperationId,
) -> Result<(), ErrorCode> {
    let buf = long_msg::serialize_long_update_times_request(op_id, flags, times, path)
        .ok_or(ErrorCode::InvalidArgument)?;

    send_long_request(&buf, SystemCallMessageKind::HostFsUpdateTimesAtRequestPart, op_id)
}

/// Sends a path-based *following* STAT request to hostfsd.
///
/// This is the following counterpart to [`send_lstat_request`]: it stats the path after
/// following any final symbolic link (the default `stat(2)`/`fstatat` semantics). It
/// reuses the lstat request wire format (path in, [`LstatResponse`] out) and is
/// distinguished only by the `HostFsPathStat*` headers. Uses the single-message inline
/// form when the path fits within [`MAX_INLINE_PATH_LEN`], and falls back to a
/// multi-part request otherwise, which a path with a base always takes.
pub fn send_pathstat_request(path: RequestPath<'_>, op_id: OperationId) -> Result<(), ErrorCode> {
    // Inline fast path: avoids the multi-part assembler when the path fits.
    if path.base() == HOSTFS_NO_BASE
        && let Some(req) = LstatRequest::from_path(path.path())
    {
        let payload = req.serialize(SystemCallMessageKind::HostFsPathStatRequest as u16, op_id);
        return if send_request(&payload) {
            Ok(())
        } else {
            Err(ErrorCode::IoErr)
        };
    }

    // Serialize the multi-part body via hostfs-api (reuses the lstat wire format).
    let buf =
        long_msg::serialize_long_lstat_request(op_id, path).ok_or(ErrorCode::InvalidArgument)?;

    send_long_request(&buf, SystemCallMessageKind::HostFsPathStatRequestPart, op_id)
}

/// Sends a request for the path from the hostfs mount point of the directory of a remote
/// descriptor, which follows the directory wherever a rename takes it, to hostfsd. hostfsd answers
/// it as a READLINK request.
pub fn send_directory_path_request(remote_fd: i32, op_id: OperationId) -> Result<(), ErrorCode> {
    let payload: [u8; Message::PAYLOAD_SIZE] = StatRequest { fd: remote_fd }
        .serialize(SystemCallMessageKind::HostFsDirectoryPathRequest as u16, op_id);

    if send_request(&payload) {
        Ok(())
    } else {
        Err(ErrorCode::IoErr)
    }
}
