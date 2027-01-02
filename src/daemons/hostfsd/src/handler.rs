// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Host filesystem operation handlers.
//!
//! Each handler receives a decoded request, performs the corresponding operation on the host
//! filesystem (constrained by the sandbox), and returns an encoded response payload.

use crate::{
    fd_table::{
        FdEntry,
        FdTable,
    },
    mount::{
        DeniedPath,
        HostMount,
        MountAccess,
    },
    namespace::{
        AnchoredPath,
        LookupPath,
        MountId,
        Namespace,
        NodeId,
        RuleId,
    },
    sandbox::{
        self,
        Final,
        Lookup,
        OpenOptions,
    },
    statvfs::{
        self,
        HostStatVfs,
    },
};
use ::fs_core::path::EntryKind;
use ::hostfs_api::{
    long_msg,
    *,
};
use ::sys::ipc::Message;
use ::sysapi::{
    fcntl::{
        file_access_mode::{
            O_ACCMODE,
            O_EXEC,
            O_RDONLY,
            O_RDWR,
            O_WRONLY,
        },
        file_creation_flags::{
            O_CREAT,
            O_DIRECTORY,
            O_EXCL,
            O_NOFOLLOW,
            O_TRUNC,
        },
    },
    unistd::file_seek::{
        SEEK_CUR,
        SEEK_END,
        SEEK_SET,
    },
};
use ::syscall::{
    SystemCallMessage,
    SystemCallMessageKind,
    message::SystemCallMessagePart,
};
use std::{
    ffi::{
        OsStr,
        OsString,
    },
    fs::{
        self,
        File,
        FileTimes,
    },
    io::{
        self,
        Read,
        Seek,
        SeekFrom,
        Write,
    },
    path::{
        Component,
        Path,
        PathBuf,
    },
    time::{
        Duration,
        SystemTime,
        UNIX_EPOCH,
    },
};

#[cfg(windows)]
const ERROR_CANT_RESOLVE_FILENAME: i32 = 1921;

/// Mode of a synthetic directory of the namespace: a directory that its owner may read, write, and
/// search, as the guest reports for its own synthetic directories, such as `/dev`, although the
/// guest cannot create entries in it.
const SYNTHETIC_DIR_MODE: u32 = 0o040_700;

/// Timestamp of a synthetic directory: the FAT epoch (1980-01-01T00:00:00Z), which the guest reports
/// for its own synthetic directories.
const SYNTHETIC_DIR_TIME: StatTime = StatTime {
    tv_sec: 315_532_800,
    tv_nsec: 0,
};

/// Timestamps of a synthetic directory.
const SYNTHETIC_DIR_TIMES: StatTimesResponse = StatTimesResponse {
    atim: SYNTHETIC_DIR_TIME,
    mtim: SYNTHETIC_DIR_TIME,
    ctim: SYNTHETIC_DIR_TIME,
};

#[cfg(unix)]
use std::os::unix::fs::{
    MetadataExt,
    PermissionsExt,
};

/// Reconstructs the host-relative path type after multipart decoding, without changing its spelling.
/// The type does not prove sender provenance or sandbox containment; the sandbox still checks that.
fn check_path(
    path: String,
    response_kind: SystemCallMessageKind,
    response: &mut [u8; Message::PAYLOAD_SIZE],
) -> Option<HostResolvedPath> {
    match HostResolvedPath::from_wire(path) {
        Ok(path) => Some(path),
        Err(error) => {
            log::warn!("hostfsd: invalid path in {:?} request", response_kind);
            set_kind(response, response_kind as u16);
            set_payload_data(response, &error.to_le_bytes());
            None
        },
    }
}

fn timestamp_to_system_time(seconds: i64, nanoseconds: i64) -> io::Result<SystemTime> {
    if !(0..1_000_000_000).contains(&nanoseconds) {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }

    let time: Option<SystemTime> = if seconds >= 0 {
        UNIX_EPOCH.checked_add(Duration::new(seconds as u64, nanoseconds as u32))
    } else if nanoseconds == 0 {
        UNIX_EPOCH.checked_sub(Duration::from_secs(seconds.unsigned_abs()))
    } else {
        UNIX_EPOCH.checked_sub(Duration::new(
            seconds.unsigned_abs() - 1,
            (1_000_000_000 - nanoseconds) as u32,
        ))
    };
    time.ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))
}

fn file_times(times: &[::sysapi::time::timespec; 2]) -> io::Result<FileTimes> {
    let now: SystemTime = SystemTime::now();
    let resolve = |time: &::sysapi::time::timespec| -> io::Result<Option<SystemTime>> {
        match time.tv_nsec {
            n if n == ::sysapi::sys_stat::UTIME_NOW => Ok(Some(now)),
            n if n == ::sysapi::sys_stat::UTIME_OMIT => Ok(None),
            n => timestamp_to_system_time(time.tv_sec, n).map(Some),
        }
    };

    let mut result: FileTimes = FileTimes::new();
    if let Some(accessed) = resolve(&times[0])? {
        result = result.set_accessed(accessed);
    }
    if let Some(modified) = resolve(&times[1])? {
        result = result.set_modified(modified);
    }
    Ok(result)
}

/// Uses the pinned inode for metadata updates, including Linux O_PATH descriptors.
///
/// The update fails with a read-only file system error on a descriptor of a read-only mount or of
/// a synthetic directory, whatever the permissions of the host.
fn update_metadata(
    entry: &FdEntry,
    by_fd: impl FnOnce(&File) -> io::Result<()>,
    by_path: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<()> {
    if entry.access.is_read_only() {
        log::debug!("hostfsd: metadata update through a read-only descriptor ({:?})", entry.mount);
        return Err(io::ErrorKind::ReadOnlyFilesystem.into());
    }
    let file: &File = entry.host()?;
    #[cfg(target_os = "linux")]
    if entry.execute_only {
        use std::os::fd::AsRawFd;
        return by_path(Path::new(&format!("/proc/self/fd/{}", file.as_raw_fd())));
    }
    #[cfg(not(target_os = "linux"))]
    let _ = by_path;
    by_fd(file)
}

/// Opens an executable without requiring read permission or granting guest data access.
fn open_execute_file(lookup: &mut Lookup<'_>, mode: u32, flags: i32) -> io::Result<(File, bool)> {
    let create: bool = flags & O_CREAT != 0;
    let exclusive: bool = flags & O_EXCL != 0;
    let create_flags: i32 = (flags & !O_ACCMODE) | O_RDONLY | O_EXCL;
    if create && exclusive {
        return open_regular_file(lookup, mode, create_flags);
    }
    let mut options: OpenOptions = OpenOptions::new();
    options.read(true);
    configure_open_flags(&mut options, flags, false);
    loop {
        match open_checked(lookup, &options, flags) {
            Ok(file) => return Ok((file, false)),
            Err(error) if create && error.kind() == io::ErrorKind::NotFound => {
                match open_regular_file(lookup, mode, create_flags) {
                    Ok(result) => return Ok(result),
                    // The entry appeared in the meantime, so open it.
                    Err(create_error) if create_error.kind() == io::ErrorKind::AlreadyExists => {},
                    Err(error) => return Err(error),
                }
            },
            Err(error) => return Err(error),
        }
    }
}

fn open_regular_file(lookup: &mut Lookup<'_>, mode: u32, flags: i32) -> io::Result<(File, bool)> {
    if flags & O_CREAT != 0 && lookup.read_only() {
        // A read-only mount creates nothing, even if a host process removes the entry after the
        // lookup found it: the open then fails as a creation there would.
        return open_regular_file(lookup, mode, flags & !O_CREAT).map_err(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                io::ErrorKind::ReadOnlyFilesystem.into()
            } else {
                error
            }
        });
    }
    if flags & O_EXEC != 0 {
        return open_execute_file(lookup, mode, flags);
    }
    let read_only: bool = (flags & O_ACCMODE) == O_RDONLY;
    let write_only: bool = (flags & O_ACCMODE) == O_WRONLY;
    let read_write: bool = (flags & O_ACCMODE) == O_RDWR;
    let create: bool = (flags & O_CREAT) != 0;
    let exclusive: bool = (flags & O_EXCL) != 0;
    let truncate: bool = (flags & O_TRUNC) != 0;

    // The host file is never in append mode, so that positional writes honor their offset: vfsd
    // sends the writes of an `O_APPEND` descriptor without an offset, and they append one by one
    // instead (see `append()`).
    let mut options: OpenOptions = OpenOptions::new();
    configure_open_flags(&mut options, flags, false);
    options.read(read_only || read_write);
    #[cfg(windows)]
    if read_only {
        const GENERIC_READ: u32 = 0x8000_0000;
        const FILE_WRITE_ATTRIBUTES: u32 = 0x0000_0100;
        options.access_mode(GENERIC_READ | FILE_WRITE_ATTRIBUTES);
    }
    options.write(write_only || read_write);
    options.truncate(truncate);

    if !create {
        return open_checked(lookup, &options, flags).map(|file| (file, false));
    }

    // A read-only creation keeps a read-only handle; the host never follows a link to create.
    let mut create_options: OpenOptions = options.clone();
    create_options.create_new(true);
    #[cfg(unix)]
    create_options.mode(mode);
    #[cfg(not(unix))]
    let _ = mode;
    loop {
        match open_checked(lookup, &create_options, flags) {
            Ok(file) => return Ok((file, true)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists && !exclusive => {
                match open_checked(lookup, &options, flags) {
                    Ok(file) => return Ok((file, false)),
                    // The entry was removed in the meantime, so create it again.
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {},
                    Err(error) => return Err(error),
                }
            },
            Err(error) => return Err(error),
        }
    }
}

/// Writes `data` at the end of `file`, as a write through a descriptor opened with `O_APPEND` does,
/// atomically, also against host processes that write the file at the same time, and leaves the
/// position of `file` past it. On kernels older than Linux 4.16, which lack `RWF_APPEND`, it sets
/// `O_APPEND` on the descriptor for the write instead, see [`append_with_status_flag()`].
#[cfg(target_os = "linux")]
fn append(file: &mut File, data: &[u8]) -> io::Result<usize> {
    use std::os::fd::AsRawFd;

    let iov: libc::iovec = libc::iovec {
        iov_base: data.as_ptr().cast_mut().cast(),
        iov_len: data.len(),
    };
    // SAFETY: `iov` describes `data`, which outlives the call and is only read, and `file` is an
    // open descriptor. The offset -1 writes at, and advances, the position of `file`, which
    // `RWF_APPEND` first moves to the end of the file.
    let count: isize = unsafe { libc::pwritev2(file.as_raw_fd(), &iov, 1, -1, libc::RWF_APPEND) };
    if let Ok(count) = usize::try_from(count) {
        return Ok(count);
    }
    let error: io::Error = io::Error::last_os_error();
    if error.raw_os_error() != Some(libc::EOPNOTSUPP) {
        return Err(error);
    }
    append_with_status_flag(file, data)
}

/// Writes `data` at the end of `file` with `O_APPEND` set on its open file description, which makes
/// the host append it atomically, and clears the flag right away, as positional writes through the
/// descriptor must not append. Nothing else uses the description meanwhile: hostfsd owns it, and
/// serves its requests one at a time.
///
/// # Errors
///
/// Returns the error of the write, or the one of `fcntl()`, which fails only for a descriptor that
/// is not open.
#[cfg(target_os = "linux")]
fn append_with_status_flag(file: &mut File, data: &[u8]) -> io::Result<usize> {
    use std::os::fd::AsRawFd;

    let fd: i32 = file.as_raw_fd();
    // SAFETY: `fd` is an open descriptor, and `F_GETFL` takes no argument.
    let flags: i32 = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    // SAFETY: `fd` is an open descriptor, and `F_SETFL` takes the status flags to set.
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_APPEND) } < 0 {
        return Err(io::Error::last_os_error());
    }
    let result: io::Result<usize> = file.write(data);
    // SAFETY: As above, with the status flags that the description had.
    if unsafe { libc::fcntl(fd, libc::F_SETFL, flags) } < 0 {
        return Err(io::Error::last_os_error());
    }
    result
}

/// Writes `data` at the end of `file`, as a write through a descriptor opened with `O_APPEND` does,
/// atomically, also against host processes that write the file at the same time, and leaves the
/// position of `file` past it: Windows writes at the end of the file at the offset of all ones.
#[cfg(windows)]
fn append(file: &mut File, data: &[u8]) -> io::Result<usize> {
    use std::os::windows::fs::FileExt;

    file.seek_write(data, u64::MAX)
}

/// The host filesystem request handler.
///
/// Holds the namespace of the host mounts and the remote FD table.
pub struct HostFsHandler {
    /// Namespace of the host mounts, each of which confines its paths to its root.
    namespace: Namespace,
    /// Remote file descriptor table.
    fd_table: FdTable,
    /// Assembler for multi-part request messages.
    assembler: HostFsAssembler,
    /// Queue of additional response payloads that a single request may produce.
    ///
    /// Most hostfs operations reply with a single message. Long readlink/readdir responses and
    /// stat timestamp continuations queue follow-up messages. The first response is returned
    /// directly from [`Self::handle_request`]; the remaining messages are
    /// queued here and must be drained by the caller via
    /// [`Self::take_next_response_part`] before submitting the next request.
    extra_responses: std::collections::VecDeque<[u8; Message::PAYLOAD_SIZE]>,
}

impl HostFsHandler {
    /// Looks up an open's path without losing the final link before checking its flags.
    fn resolve_open_path(&self, path: &impl LookupPath, flags: i32) -> Result<Lookup<'_>, i32> {
        if !matches!(flags & O_ACCMODE, O_RDONLY | O_WRONLY | O_RDWR | O_EXEC)
            || (flags & O_EXEC != 0 && flags & O_TRUNC != 0)
        {
            return Err(HOSTFS_ERR_INVALID);
        }
        let exclusive: bool = flags & O_CREAT != 0 && flags & O_EXCL != 0;
        let final_name: &str = path.as_str().rsplit('/').next().unwrap_or("");
        // A trailing separator, "." or ".." requires traversal, even with O_NOFOLLOW.
        if (flags & O_NOFOLLOW == 0 && !exclusive) || matches!(final_name, "" | "." | "..") {
            let mut lookup: Lookup<'_> = self
                .namespace
                .lookup(path, Final::Follow)
                .map_err(|error| io_error_to_code(&error))?;
            if matches!(final_name, "" | "." | "..")
                && lookup.inspect().map_err(|error| io_error_to_code(&error))?
                    != Some(EntryKind::Directory)
            {
                return Err(match lookup.kind() {
                    None => HOSTFS_ERR_NOT_FOUND,
                    Some(_) => HOSTFS_ERR_NOT_DIR,
                });
            }
            return Ok(lookup);
        }
        let mut lookup: Lookup<'_> = self
            .namespace
            .lookup(path, Final::NoFollow)
            .map_err(|error| io_error_to_code(&error))?;
        match lookup.inspect() {
            Ok(Some(_)) if exclusive => return Err(HOSTFS_ERR_EXISTS),
            Ok(Some(EntryKind::Symlink)) => return Err(HOSTFS_ERR_LOOP),
            Ok(_) => {},
            Err(error) => return Err(io_error_to_code(&error)),
        }
        Ok(lookup)
    }

    /// Creates a new handler that serves `root` at the hostfs mount point, read-write.
    ///
    /// Returns an error if the root directory does not exist or is not a directory.
    pub fn new(root: PathBuf) -> std::io::Result<Self> {
        Self::with_mounts(vec![HostMount::at_mount_point(MountAccess::ReadWrite, root)], Vec::new())
    }

    /// Creates a new handler that serves `mounts`, whose positions in the list identify them, and
    /// that denies the `denied` paths.
    ///
    /// # Errors
    ///
    /// Fails if two mounts have the same guest directory, if the host directory of a mount does
    /// not exist or is not a directory, or if a denied path is neither in nor above a mount.
    pub fn with_mounts(mounts: Vec<HostMount>, denied: Vec<DeniedPath>) -> std::io::Result<Self> {
        Ok(Self {
            namespace: Namespace::new(mounts, denied)?,
            fd_table: FdTable::new(),
            assembler: HostFsAssembler::new(),
            extra_responses: std::collections::VecDeque::new(),
        })
    }

    /// Pops and returns the next queued response part, if any.
    ///
    /// After a call to [`Self::handle_request`] returns `Some(payload)`, callers must
    /// repeatedly invoke this method (sending each returned payload as its own IKC
    /// message) until it returns `None`. Only then is the next request safe to feed
    /// in. This contract preserves the strict in-order arrival of response parts on
    /// the vfsd side, which is required for the multi-part response assembler to
    /// keep a single in-flight stream.
    pub fn take_next_response_part(&mut self) -> Option<[u8; Message::PAYLOAD_SIZE]> {
        self.extra_responses.pop_front()
    }

    /// Returns the number of files and directories that the handler holds open for the guest.
    pub fn descriptor_count(&self) -> usize {
        self.fd_table.count()
    }

    /// Returns whether the handler holds the first parts of a multi-part request, and waits for
    /// its other parts.
    pub fn is_assembling(&self) -> bool {
        self.assembler.is_assembling()
    }

    /// Dispatches a hostfs request message and returns the response payload.
    ///
    /// Returns `Some(response)` for complete single-message requests and for multi-part
    /// requests whose final part has arrived. Returns `None` for intermediate parts that
    /// are still being accumulated.
    ///
    /// The caller is responsible for wrapping the response in an IKC `Message`.
    /// The operation identifier (`op_id`) from the request is echoed into the
    /// response so that the caller can match responses to pending operations.
    pub fn handle_request(
        &mut self,
        payload: &[u8; Message::PAYLOAD_SIZE],
    ) -> Option<[u8; Message::PAYLOAD_SIZE]> {
        let syscall_msg: SystemCallMessage = match SystemCallMessage::try_from_bytes(*payload) {
            Ok(msg) => msg,
            Err(_) => {
                log::error!("hostfsd: invalid message header in payload");
                let mut response = [0u8; Message::PAYLOAD_SIZE];
                set_op_id(&mut response, get_op_id(payload));
                // The raw u16 header didn't parse into a known variant, so we cannot
                // derive the matching response header. Set a generic hostfs response
                // header (HostFsOpenResponse) so vfsd recognizes the frame as a
                // hostfs response and safely drops/logs it, instead of ignoring a
                // frame whose zeroed header decodes as `OpenAtRequestPart` and
                // potentially leaving a pending op stuck.
                set_kind(&mut response, SystemCallMessageKind::HostFsOpenResponse as u16);
                set_payload_data(&mut response, &HOSTFS_ERR_INVALID.to_le_bytes());
                return Some(response);
            },
        };

        // Helper: run a single-message handler, echo op_id, and wrap the result.
        //
        // Multi-part response builders stamp the op_id on every outer frame and also retain it in
        // the assembled response body. Single-message handlers are stamped here.
        let run =
            |this: &mut Self,
             f: fn(&mut Self, &[u8; Message::PAYLOAD_SIZE], &mut [u8; Message::PAYLOAD_SIZE])|
             -> Option<[u8; Message::PAYLOAD_SIZE]> {
                let mut response = [0u8; Message::PAYLOAD_SIZE];
                f(this, payload, &mut response);
                let resp_header_raw: u16 = u16::from_ne_bytes([response[0], response[1]]);
                let is_multipart: bool = SystemCallMessageKind::try_from(resp_header_raw)
                    .map(|h| h.is_hostfs_multipart_response())
                    .unwrap_or(false);
                if !is_multipart {
                    set_op_id(&mut response, get_op_id(payload));
                }
                Some(response)
            };

        match syscall_msg.kind() {
            // Multi-part request messages: accumulate parts.
            SystemCallMessageKind::HostFsOpenRequestPart
            | SystemCallMessageKind::HostFsRenameRequestPart
            | SystemCallMessageKind::HostFsLinkRequestPart
            | SystemCallMessageKind::HostFsUnlinkRequestPart
            | SystemCallMessageKind::HostFsMkdirRequestPart
            | SystemCallMessageKind::HostFsRmdirRequestPart
            | SystemCallMessageKind::HostFsSymlinkRequestPart
            | SystemCallMessageKind::HostFsReadlinkRequestPart
            | SystemCallMessageKind::HostFsLstatRequestPart
            | SystemCallMessageKind::HostFsPathStatRequestPart
            | SystemCallMessageKind::HostFsChownAtRequestPart
            | SystemCallMessageKind::HostFsUpdateTimesAtRequestPart
            | SystemCallMessageKind::HostFsChmodRequestPart
            | SystemCallMessageKind::HostFsAccessRequestPart
            | SystemCallMessageKind::HostFsStatVfsRequestPart => self.handle_long_part(
                syscall_msg.kind(),
                OperationId::from_le_bytes(syscall_msg.request_id().raw().to_le_bytes()),
                &syscall_msg.payload,
            ),
            // Single-message requests: dispatch inline.
            //
            // NOTE: `HostFsOpenRequest`, `HostFsMkdirRequest`, `HostFsRmdirRequest`,
            // `HostFsUnlinkRequest`, and `HostFsRenameRequest` are legacy single-message
            // request variants for path-bearing operations. In production `vfsd` always
            // sends these as multi-part `*RequestPart` messages (above) to lift the
            // 36-byte inline path limit. The single-message arms are retained because
            // `handler_test` still exercises them directly via in-process payloads.
            SystemCallMessageKind::HostFsOpenRequest => run(self, Self::handle_open),
            SystemCallMessageKind::HostFsCloseRequest => run(self, Self::handle_close),
            SystemCallMessageKind::HostFsReadRequest => run(self, Self::handle_read),
            SystemCallMessageKind::HostFsWriteRequest => run(self, Self::handle_write),
            SystemCallMessageKind::HostFsStatRequest => run(self, Self::handle_stat),
            SystemCallMessageKind::HostFsReadDirRequest => run(self, Self::handle_readdir),
            SystemCallMessageKind::HostFsMkdirRequest => run(self, Self::handle_mkdir),
            SystemCallMessageKind::HostFsRmdirRequest => run(self, Self::handle_rmdir),
            SystemCallMessageKind::HostFsUnlinkRequest => run(self, Self::handle_unlink),
            SystemCallMessageKind::HostFsRenameRequest => run(self, Self::handle_rename),
            SystemCallMessageKind::HostFsLseekRequest => run(self, Self::handle_lseek),
            SystemCallMessageKind::HostFsTruncateRequest => run(self, Self::handle_truncate),
            SystemCallMessageKind::HostFsFlushRequest => run(self, Self::handle_flush),
            SystemCallMessageKind::HostFsUpdateTimesRequest => run(self, Self::handle_update_times),
            SystemCallMessageKind::HostFsReadlinkRequest => run(self, Self::handle_readlink),
            SystemCallMessageKind::HostFsLstatRequest => run(self, Self::handle_lstat),
            SystemCallMessageKind::HostFsPathStatRequest => run(self, Self::handle_pathstat),
            SystemCallMessageKind::HostFsChownRequest => run(self, Self::handle_chown),
            SystemCallMessageKind::HostFsFchmodRequest => run(self, Self::handle_fchmod),
            SystemCallMessageKind::HostFsStatVfsRequest => run(self, Self::handle_statvfs),
            SystemCallMessageKind::HostFsDirectoryPathRequest => {
                run(self, Self::handle_directory_path)
            },
            other => {
                log::error!("hostfsd: unexpected message header: {:?}", other);
                let mut response = [0u8; Message::PAYLOAD_SIZE];
                set_op_id(&mut response, get_op_id(payload));
                if let Some(resp_header) = other.hostfs_response_kind() {
                    set_kind(&mut response, resp_header as u16);
                }
                set_payload_data(&mut response, &HOSTFS_ERR_INVALID.to_le_bytes());
                Some(response)
            },
        }
    }

    /// Handles a multi-part request message part.
    ///
    /// Accumulates the part in the assembler. When all parts have arrived,
    /// deserializes the complete request and dispatches to the appropriate handler.
    /// Returns `None` for intermediate parts and `Some(response)` for the final part
    /// or when a fatal assembly error is detected.
    fn handle_long_part(
        &mut self,
        header: SystemCallMessageKind,
        request_id: OperationId,
        syscall_payload: &[u8; SystemCallMessage::PAYLOAD_SIZE],
    ) -> Option<[u8; Message::PAYLOAD_SIZE]> {
        let part: SystemCallMessagePart = SystemCallMessagePart::from_bytes(*syscall_payload);

        let assembly_status: AssemblyStatus = self.assembler.add_part(header, request_id, part);
        match assembly_status {
            AssemblyStatus::NeedMore => return None,
            AssemblyStatus::Interrupted | AssemblyStatus::Error => {
                // Fatal assembly error — return an error response so vfsd can drain
                // its pending queue. The assembler preserves any buffered bytes and
                // the recorded header from the in-flight stream so that we can echo
                // the original op_id (read from the first 4 bytes of part 0, when
                // available) and the matching response header. This keeps vfsd's
                // pending-op tracking consistent in the face of malformed streams.
                let recorded_header: SystemCallMessageKind = self.assembler.recorded_header();
                let recorded_request_id: OperationId = self.assembler.recorded_request_id();
                let op_id: OperationId = if recorded_request_id == OperationId::INVALID {
                    request_id
                } else {
                    recorded_request_id
                };
                let _buffered: Vec<u8> = self.assembler.take_assembled();
                let mut response = [0u8; Message::PAYLOAD_SIZE];
                set_op_id(&mut response, op_id);
                // Prefer the response header for the recorded (first-part) request
                // type; fall back to the current part's header if no part has been
                // accepted yet (e.g., total_parts==0 on the very first part).
                let resp_header = recorded_header
                    .hostfs_response_kind()
                    .or_else(|| header.hostfs_response_kind());
                if let Some(resp_header) = resp_header {
                    set_kind(&mut response, resp_header as u16);
                }
                set_payload_data(&mut response, &HOSTFS_ERR_INVALID.to_le_bytes());
                if assembly_status == AssemblyStatus::Interrupted {
                    // The current part starts a new request. Replay it against the reset
                    // assembler and queue any immediate response after this in-flight error.
                    // `push_front()` keeps a multipart response head ahead of any tail parts that
                    // the recursive dispatch queued in `extra_responses`.
                    if let Some(next_response) =
                        self.handle_long_part(header, request_id, syscall_payload)
                    {
                        self.extra_responses.push_front(next_response);
                    }
                }
                return Some(response);
            },
            AssemblyStatus::Complete => { /* fall through to dispatch */ },
        }

        // All parts received — assemble and dispatch.
        // Use the header recorded on the first part for dispatch (not the current part's header)
        // to prevent a malformed stream from causing a wrong-format deserialization.
        let dispatch_header: SystemCallMessageKind = self.assembler.recorded_header();
        let request_id: OperationId = self.assembler.recorded_request_id();
        let assembled: Vec<u8> = self.assembler.take_assembled();
        let mut response = [0u8; Message::PAYLOAD_SIZE];

        // All wire formats start with op_id (4 bytes LE). Extract it unconditionally
        // so that error responses can echo it back to vfsd and avoid orphaning pending ops.
        let op_id: OperationId = if assembled.len() >= 4 {
            OperationId::from_le_bytes([assembled[0], assembled[1], assembled[2], assembled[3]])
        } else {
            OperationId::INVALID
        };
        if op_id != request_id {
            log::error!(
                "hostfsd: assembled request identifier mismatch (outer={}, body={})",
                request_id,
                op_id
            );
            set_op_id(&mut response, request_id);
            if let Some(resp_header) = dispatch_header.hostfs_response_kind() {
                set_kind(&mut response, resp_header as u16);
            }
            set_payload_data(&mut response, &HOSTFS_ERR_INVALID.to_le_bytes());
            return Some(response);
        }
        set_op_id(&mut response, op_id);

        match dispatch_header {
            SystemCallMessageKind::HostFsOpenRequestPart => {
                if let Some(req) = long_msg::deserialize_long_open(&assembled) {
                    self.handle_long_open(req, &mut response);
                } else {
                    log::error!("hostfsd: failed to deserialize long open request");
                    set_kind(&mut response, SystemCallMessageKind::HostFsOpenResponse as u16);
                    set_payload_data(&mut response, &HOSTFS_ERR_INVALID.to_le_bytes());
                }
            },
            SystemCallMessageKind::HostFsRenameRequestPart => {
                if let Some(req) = long_msg::deserialize_long_rename(&assembled) {
                    self.handle_long_rename(req, &mut response);
                } else {
                    log::error!("hostfsd: failed to deserialize long rename request");
                    set_kind(&mut response, SystemCallMessageKind::HostFsRenameResponse as u16);
                    set_payload_data(&mut response, &HOSTFS_ERR_INVALID.to_le_bytes());
                }
            },
            SystemCallMessageKind::HostFsLinkRequestPart => {
                if let Some(req) = long_msg::deserialize_long_link(&assembled) {
                    self.handle_long_link(req, &mut response);
                } else {
                    log::error!("hostfsd: failed to deserialize long link request");
                    set_kind(&mut response, SystemCallMessageKind::HostFsLinkResponse as u16);
                    set_payload_data(&mut response, &HOSTFS_ERR_INVALID.to_le_bytes());
                }
            },
            SystemCallMessageKind::HostFsUnlinkRequestPart => {
                if let Some(req) = long_msg::deserialize_long_unlink(&assembled) {
                    self.handle_long_unlink(req, &mut response);
                } else {
                    log::error!("hostfsd: failed to deserialize long unlink request");
                    set_kind(&mut response, SystemCallMessageKind::HostFsUnlinkResponse as u16);
                    set_payload_data(&mut response, &HOSTFS_ERR_INVALID.to_le_bytes());
                }
            },
            SystemCallMessageKind::HostFsMkdirRequestPart => {
                if let Some(req) = long_msg::deserialize_long_mkdir(&assembled) {
                    self.handle_long_mkdir(req, &mut response);
                } else {
                    log::error!("hostfsd: failed to deserialize long mkdir request");
                    set_kind(&mut response, SystemCallMessageKind::HostFsMkdirResponse as u16);
                    set_payload_data(&mut response, &HOSTFS_ERR_INVALID.to_le_bytes());
                }
            },
            SystemCallMessageKind::HostFsRmdirRequestPart => {
                if let Some(req) = long_msg::deserialize_long_rmdir(&assembled) {
                    self.handle_long_rmdir(req, &mut response);
                } else {
                    log::error!("hostfsd: failed to deserialize long rmdir request");
                    set_kind(&mut response, SystemCallMessageKind::HostFsRmdirResponse as u16);
                    set_payload_data(&mut response, &HOSTFS_ERR_INVALID.to_le_bytes());
                }
            },
            SystemCallMessageKind::HostFsSymlinkRequestPart => {
                if let Some(req) = long_msg::deserialize_long_symlink(&assembled) {
                    self.handle_long_symlink(req, &mut response);
                } else {
                    log::error!("hostfsd: failed to deserialize long symlink request");
                    set_kind(&mut response, SystemCallMessageKind::HostFsSymlinkResponse as u16);
                    set_payload_data(&mut response, &HOSTFS_ERR_INVALID.to_le_bytes());
                }
            },
            SystemCallMessageKind::HostFsReadlinkRequestPart => {
                if let Some(req) = long_msg::deserialize_long_readlink(&assembled) {
                    self.handle_long_readlink(req, &mut response);
                } else {
                    log::error!("hostfsd: failed to deserialize long readlink request");
                    set_kind(&mut response, SystemCallMessageKind::HostFsReadlinkResponse as u16);
                    set_payload_data(&mut response, &HOSTFS_ERR_INVALID.to_le_bytes());
                }
            },
            SystemCallMessageKind::HostFsLstatRequestPart => {
                if let Some(req) = long_msg::deserialize_long_lstat(&assembled) {
                    self.handle_long_lstat(req, &mut response);
                } else {
                    log::error!("hostfsd: failed to deserialize long lstat request");
                    set_kind(&mut response, SystemCallMessageKind::HostFsLstatResponse as u16);
                    set_payload_data(&mut response, &HOSTFS_ERR_INVALID.to_le_bytes());
                }
            },
            SystemCallMessageKind::HostFsPathStatRequestPart => {
                if let Some(req) = long_msg::deserialize_long_lstat(&assembled) {
                    self.handle_long_pathstat(req, &mut response);
                } else {
                    log::error!("hostfsd: failed to deserialize long pathstat request");
                    set_kind(&mut response, SystemCallMessageKind::HostFsPathStatResponse as u16);
                    set_payload_data(&mut response, &HOSTFS_ERR_INVALID.to_le_bytes());
                }
            },
            SystemCallMessageKind::HostFsChownAtRequestPart => {
                if let Some(req) = long_msg::deserialize_long_chownat(&assembled) {
                    self.handle_long_chownat(req, &mut response);
                } else {
                    log::error!("hostfsd: failed to deserialize long chownat request");
                    set_kind(&mut response, SystemCallMessageKind::HostFsChownResponse as u16);
                    set_payload_data(&mut response, &HOSTFS_ERR_INVALID.to_le_bytes());
                }
            },
            SystemCallMessageKind::HostFsUpdateTimesAtRequestPart => {
                if let Some(req) = long_msg::deserialize_long_update_times(&assembled) {
                    self.handle_long_update_times(req, &mut response);
                } else {
                    log::error!("hostfsd: failed to deserialize long timestamp request");
                    set_kind(
                        &mut response,
                        SystemCallMessageKind::HostFsUpdateTimesAtResponse as u16,
                    );
                    set_payload_data(&mut response, &HOSTFS_ERR_INVALID.to_le_bytes());
                }
            },
            SystemCallMessageKind::HostFsChmodRequestPart => {
                if let Some(req) = long_msg::deserialize_long_mode_path(&assembled) {
                    self.handle_long_chmod(req, &mut response);
                } else {
                    set_kind(&mut response, SystemCallMessageKind::HostFsChmodResponse as u16);
                    set_payload_data(&mut response, &HOSTFS_ERR_INVALID.to_le_bytes());
                }
            },
            SystemCallMessageKind::HostFsAccessRequestPart => {
                if let Some(req) = long_msg::deserialize_long_mode_path(&assembled) {
                    self.handle_long_access(req, &mut response);
                } else {
                    set_kind(&mut response, SystemCallMessageKind::HostFsAccessResponse as u16);
                    set_payload_data(&mut response, &HOSTFS_ERR_INVALID.to_le_bytes());
                }
            },
            SystemCallMessageKind::HostFsStatVfsRequestPart => {
                if let Some(req) = long_msg::deserialize_long_lstat(&assembled) {
                    self.handle_long_statvfs(req, &mut response);
                } else {
                    log::error!("hostfsd: failed to deserialize long statvfs request");
                    set_kind(&mut response, SystemCallMessageKind::HostFsStatVfsResponse as u16);
                    set_payload_data(&mut response, &HOSTFS_ERR_INVALID.to_le_bytes());
                }
            },
            _ => {
                log::error!("hostfsd: unexpected assembled header: {:?}", dispatch_header);
                if let Some(resp_header) = dispatch_header.hostfs_response_kind() {
                    set_kind(&mut response, resp_header as u16);
                }
                set_payload_data(&mut response, &HOSTFS_ERR_INVALID.to_le_bytes());
            },
        }

        Some(response)
    }

    /// Handles a fully assembled long OPEN request.
    fn handle_long_open(
        &mut self,
        req: long_msg::LongOpenRequest,
        response: &mut [u8; Message::PAYLOAD_SIZE],
    ) {
        let Some(path) = self.check_anchored_path(
            req.base,
            req.path,
            SystemCallMessageKind::HostFsOpenResponse,
            response,
        ) else {
            return;
        };

        let mut lookup = match self.resolve_open_path(&path, req.flags) {
            Ok(p) => p,
            Err(error) => {
                log::warn!("hostfsd: path resolution failed: {:?}", path.as_str());
                set_kind(response, SystemCallMessageKind::HostFsOpenResponse as u16);
                set_payload_data(response, &error.to_le_bytes());
                return;
            },
        };

        let flags: i32 = req.flags;
        let wronly: bool = (flags & O_ACCMODE) == O_WRONLY;
        let rdwr: bool = (flags & O_ACCMODE) == O_RDWR;

        let o_directory: bool = (flags & O_DIRECTORY) != 0;

        let kind: Option<EntryKind> = lookup.kind();
        if o_directory && kind != Some(EntryKind::Directory) {
            let code: i32 = if kind.is_some() {
                HOSTFS_ERR_NOT_DIR
            } else {
                HOSTFS_ERR_NOT_FOUND
            };
            set_kind(response, SystemCallMessageKind::HostFsOpenResponse as u16);
            set_payload_data(response, &code.to_le_bytes());
            return;
        }

        let is_dir: bool = o_directory || kind == Some(EntryKind::Directory);

        if is_dir && !o_directory && (wronly || rdwr) {
            set_kind(response, SystemCallMessageKind::HostFsOpenResponse as u16);
            set_payload_data(response, &HOSTFS_ERR_IS_DIR.to_le_bytes());
            return;
        }

        // A read-only mount, or a synthetic directory, can neither be written, truncated, nor
        // created in, whatever the permissions of the host.
        if let Some(change) = open_change(flags, kind.is_some(), wronly || rdwr)
            && let Err(error) = check_writable(&mut lookup, change)
        {
            set_kind(response, SystemCallMessageKind::HostFsOpenResponse as u16);
            set_payload_data(response, &io_error_to_code(&error).to_le_bytes());
            return;
        }
        let execute_only: bool = flags & O_EXEC != 0;
        let mount: Option<MountId> = lookup.mount();
        let nodes: Vec<OsString> = self.nodes(lookup.node());
        let denied: Vec<OsString> = self.denied(lookup.rules());
        if let Some(node) = lookup.synthetic() {
            let entry: FdEntry = FdEntry::new(None, true, execute_only, None, self.access(None));
            let id: HostFileId = HostFileId::Synthetic(node.into());
            self.answer_identified_open(entry.at_node(node).with_nodes(nodes), Some(id), response);
            return;
        }

        let (file, created): (File, bool) = if is_dir {
            match open_dir_handle(&mut lookup, flags) {
                Ok(file) => (file, false),
                Err(e) => {
                    set_kind(response, SystemCallMessageKind::HostFsOpenResponse as u16);
                    set_payload_data(response, &io_error_to_code(&e).to_le_bytes());
                    return;
                },
            }
        } else {
            match open_regular_file(&mut lookup, req.mode, flags) {
                Ok(result) => result,
                Err(e) => {
                    set_kind(response, SystemCallMessageKind::HostFsOpenResponse as u16);
                    set_payload_data(response, &io_error_to_code(&e).to_le_bytes());
                    return;
                },
            }
        };

        if created {
            #[cfg(unix)]
            {
                let permissions: std::fs::Permissions = std::fs::Permissions::from_mode(req.mode);
                if let Err(error) = file.set_permissions(permissions) {
                    drop(file);
                    let _ = lookup.unlink();
                    set_kind(response, SystemCallMessageKind::HostFsOpenResponse as u16);
                    set_payload_data(response, &io_error_to_code(&error).to_le_bytes());
                    return;
                }
            }
        }

        let entry: FdEntry =
            FdEntry::new(Some(file), is_dir, execute_only, mount, self.access(mount));
        self.answer_open(entry.with_nodes(nodes).with_denied(denied), response);
    }

    /// Allocates a remote descriptor for `entry`, and answers an open with it and with the
    /// identifier of the host file that it refers to.
    ///
    /// The open succeeds even if the host cannot identify the file, which then cannot be locked.
    fn answer_open(&mut self, entry: FdEntry, response: &mut [u8; Message::PAYLOAD_SIZE]) {
        let id: Option<HostFileId> = entry.file.as_ref().and_then(|file| {
            sandbox::file_id(file)
                .inspect_err(|error| log::debug!("hostfsd: cannot identify an open file: {error}"))
                .ok()
        });
        self.answer_identified_open(entry, id, response);
    }

    /// Allocates a remote descriptor for `entry`, and answers an open with it and with `id`, the
    /// identifier of the file that it refers to, if known.
    fn answer_identified_open(
        &mut self,
        entry: FdEntry,
        id: Option<HostFileId>,
        response: &mut [u8; Message::PAYLOAD_SIZE],
    ) {
        let is_dir: u8 = u8::from(entry.is_dir);
        set_kind(response, SystemCallMessageKind::HostFsOpenResponse as u16);
        match self.fd_table.alloc(entry) {
            Ok(fd) => OpenResponse { fd, is_dir, id }.encode(response),
            Err(_) => set_payload_data(response, &HOSTFS_ERR_IO.to_le_bytes()),
        }
    }

    /// Returns the access of `mount`; synthetic directories, which no mount serves, are read-only.
    fn access(&self, mount: Option<MountId>) -> MountAccess {
        mount.map_or(MountAccess::ReadOnly, |mount| self.namespace.mount(mount).access())
    }

    /// Returns the names of the nodes of the mount tree below `node`, if any.
    fn nodes(&self, node: Option<NodeId>) -> Vec<OsString> {
        node.map(|node| {
            self.namespace
                .children(node)
                .map(OsStr::to_os_string)
                .collect()
        })
        .unwrap_or_default()
    }

    /// Returns the names of the denied paths in the directory at `rules` of the tree of denied paths.
    fn denied(&self, rules: &[RuleId]) -> Vec<OsString> {
        let namespace: &Namespace = &self.namespace;
        rules
            .iter()
            .flat_map(|&rule| namespace.rule_children(rule))
            .filter(|&child| namespace.denies(child))
            .map(|child| namespace.rule_name(child).to_os_string())
            .collect()
    }

    /// Returns the path from the hostfs mount point of the directory that the remote descriptor
    /// `fd` refers to now: the path of the node of a synthetic directory, or, for a host directory,
    /// the path that its current host path gives, which follows it wherever a rename takes it.
    ///
    /// # Errors
    ///
    /// Fails with [`HOSTFS_ERR_BAD_FD`] for an unknown descriptor, with [`HOSTFS_ERR_NOT_DIR`] for
    /// one that is not a directory, with [`HOSTFS_ERR_NOT_FOUND`] for a directory that no longer
    /// lies in the root of its mount or that its path no longer reaches, and as the lookup of that
    /// path does otherwise (see [`Namespace::path_of`]).
    fn directory_path(&self, fd: i32) -> Result<String, i32> {
        let entry: &FdEntry = self.fd_table.get(fd).ok_or(HOSTFS_ERR_BAD_FD)?;
        if !entry.is_dir {
            return Err(HOSTFS_ERR_NOT_DIR);
        }
        match (&entry.file, entry.mount, entry.node) {
            // TODO (#3997): check the path without walking the ancestors of the directory, which
            // needs their search permission, here and for the paths relative to the directory.
            (Some(dir), Some(mount), _) => self
                .namespace
                .path_of(mount, dir)
                .map_err(|error| io_error_to_code(&error)),
            (None, _, Some(node)) => Ok(self.namespace.node_path(node)),
            _ => Err(HOSTFS_ERR_NOT_FOUND),
        }
    }

    /// Returns `path` as a path from the hostfs mount point: as it is with [`HOSTFS_NO_BASE`], and
    /// otherwise below the path of the directory that the remote descriptor `base` refers to now
    /// (see [`Self::directory_path`]). The lookup of the result applies the rules of the mounts and
    /// of the denied paths from the hostfs mount point, `..` and links included, and starts from the
    /// directory itself if it is a host directory (see [`Namespace::anchor`]).
    fn anchor(&self, base: i32, path: HostResolvedPath) -> Result<AnchoredPath, i32> {
        if base == HOSTFS_NO_BASE {
            return Ok(AnchoredPath::plain(path));
        }
        // An empty path names no entry of the directory, as for `openat()`.
        if path.as_str().is_empty() {
            return Err(HOSTFS_ERR_NOT_FOUND);
        }
        let entry: &FdEntry = self.fd_table.get(base).ok_or(HOSTFS_ERR_BAD_FD)?;
        if let (true, Some(dir), Some(mount)) = (entry.is_dir, &entry.file, entry.mount) {
            return (self.namespace.anchor(mount, dir, path))
                .map_err(|error| io_error_to_code(&error));
        }
        // A synthetic directory stays where the mounts put it.
        let path: HostResolvedPath = match self.directory_path(base)?.as_str() {
            "" if sandbox::names_itself(&path) => HostResolvedPath::from_wire(String::new())?,
            "" => path,
            directory => HostResolvedPath::from_wire(format!("{directory}/{}", path.as_str()))?,
        };
        Ok(AnchoredPath::plain(path))
    }

    /// Checks a path decoded from a long request, as [`check_path`] does, and anchors it at its
    /// base (see [`Self::anchor`]), or answers the request with the failure.
    fn check_anchored_path(
        &self,
        base: i32,
        path: String,
        response_kind: SystemCallMessageKind,
        response: &mut [u8; Message::PAYLOAD_SIZE],
    ) -> Option<AnchoredPath> {
        let path: HostResolvedPath = check_path(path, response_kind, response)?;
        match self.anchor(base, path) {
            Ok(path) => Some(path),
            Err(status) => {
                log::debug!("hostfsd: cannot anchor a path at descriptor {base} (status={status})");
                set_kind(response, response_kind as u16);
                set_payload_data(response, &status.to_le_bytes());
                None
            },
        }
    }

    /// Handles a fully assembled long RENAME request.
    fn handle_long_rename(
        &mut self,
        req: long_msg::LongRenameRequest,
        response: &mut [u8; Message::PAYLOAD_SIZE],
    ) {
        let Some(old_relative) = self.check_anchored_path(
            req.old_base,
            req.old_path,
            SystemCallMessageKind::HostFsRenameResponse,
            response,
        ) else {
            return;
        };
        let Some(new_relative) = self.check_anchored_path(
            req.new_base,
            req.new_path,
            SystemCallMessageKind::HostFsRenameResponse,
            response,
        ) else {
            return;
        };
        let (from_last, to_last): (Final, Final) = (
            rename_final(old_relative.host_path(), new_relative.host_path()),
            rename_final(new_relative.host_path(), old_relative.host_path()),
        );
        let mut from: Lookup<'_> = match self.namespace.lookup(&old_relative, from_last) {
            Ok(from) => from,
            Err(error) => {
                set_kind(response, SystemCallMessageKind::HostFsRenameResponse as u16);
                set_payload_data(response, &io_error_to_code(&error).to_le_bytes());
                return;
            },
        };

        let result: io::Result<()> =
            self.namespace
                .lookup(&new_relative, to_last)
                .and_then(|mut to| {
                    rename_entry(
                        old_relative.host_path(),
                        &mut from,
                        new_relative.host_path(),
                        &mut to,
                    )
                });
        match result {
            Ok(()) => {
                self.fd_table.invalidate_dir_caches();
                set_kind(response, SystemCallMessageKind::HostFsRenameResponse as u16);
                set_payload_data(response, &0i32.to_le_bytes());
            },
            Err(e) => {
                log::debug!(
                    "hostfsd: long rename failed ({:?} -> {:?}): {}",
                    old_relative.as_str(),
                    new_relative.as_str(),
                    e
                );
                set_kind(response, SystemCallMessageKind::HostFsRenameResponse as u16);
                set_payload_data(response, &io_error_to_code(&e).to_le_bytes());
            },
        }
    }

    /// Handles a fully assembled long LINK request.
    fn handle_long_link(
        &mut self,
        req: long_msg::LongLinkRequest,
        response: &mut [u8; Message::PAYLOAD_SIZE],
    ) {
        use ::sysapi::fcntl::atflags::AT_SYMLINK_FOLLOW;

        set_kind(response, SystemCallMessageKind::HostFsLinkResponse as u16);
        if req.flags & !AT_SYMLINK_FOLLOW != 0 {
            set_payload_data(response, &HOSTFS_ERR_INVALID.to_le_bytes());
            return;
        }

        let Some(old_relative) = self.check_anchored_path(
            req.old_base,
            req.old_path,
            SystemCallMessageKind::HostFsLinkResponse,
            response,
        ) else {
            return;
        };
        let Some(new_relative) = self.check_anchored_path(
            req.new_base,
            req.new_path,
            SystemCallMessageKind::HostFsLinkResponse,
            response,
        ) else {
            return;
        };

        let last: Final = if req.flags & AT_SYMLINK_FOLLOW != 0 {
            Final::Follow
        } else {
            Final::NoFollow
        };
        let result: io::Result<()> = self.namespace.lookup(&old_relative, last).and_then(|from| {
            let mut to: Lookup<'_> = self.namespace.lookup(&new_relative, Final::NoFollow)?;
            link_entry(&from, &mut to)
        });
        match result {
            Ok(()) => {
                self.fd_table.invalidate_dir_caches();
                set_payload_data(response, &0i32.to_le_bytes());
            },
            Err(error) => {
                log::debug!(
                    "hostfsd: link failed ({:?} -> {:?}): {}",
                    old_relative.as_str(),
                    new_relative.as_str(),
                    error
                );
                set_payload_data(response, &io_error_to_code(&error).to_le_bytes());
            },
        }
    }

    /// Handles a fully assembled long UNLINK request.
    fn handle_long_unlink(
        &mut self,
        req: long_msg::LongUnlinkRequest,
        response: &mut [u8; Message::PAYLOAD_SIZE],
    ) {
        let Some(path) = self.check_anchored_path(
            req.base,
            req.path,
            SystemCallMessageKind::HostFsUnlinkResponse,
            response,
        ) else {
            return;
        };

        let result: io::Result<()> = self
            .namespace
            .lookup(&path, entry_final(path.host_path()))
            .and_then(|mut lookup| unlink_entry(path.host_path(), &mut lookup));
        match result {
            Ok(()) => {
                self.fd_table.invalidate_dir_caches();
                set_kind(response, SystemCallMessageKind::HostFsUnlinkResponse as u16);
                set_payload_data(response, &0i32.to_le_bytes());
            },
            Err(e) => {
                set_kind(response, SystemCallMessageKind::HostFsUnlinkResponse as u16);
                set_payload_data(response, &io_error_to_code(&e).to_le_bytes());
            },
        }
    }

    /// Handles a fully assembled long MKDIR request.
    fn handle_long_mkdir(
        &mut self,
        req: long_msg::LongMkdirRequest,
        response: &mut [u8; Message::PAYLOAD_SIZE],
    ) {
        let Some(path) = self.check_anchored_path(
            req.base,
            req.path,
            SystemCallMessageKind::HostFsMkdirResponse,
            response,
        ) else {
            return;
        };

        let result: io::Result<()> =
            self.namespace
                .lookup(&path, Final::FollowOrLink)
                .and_then(|mut lookup| {
                    check_writable(&mut lookup, Change::Create)?;
                    lookup.create_dir(req.mode)?;
                    // Set the exact mode, without the umask, through the new directory itself.
                    #[cfg(unix)]
                    let _ = lookup.set_permissions(std::fs::Permissions::from_mode(req.mode));
                    Ok(())
                });
        match result {
            Ok(()) => {
                self.fd_table.invalidate_dir_caches();
                set_kind(response, SystemCallMessageKind::HostFsMkdirResponse as u16);
                set_payload_data(response, &0i32.to_le_bytes());
            },
            Err(e) => {
                set_kind(response, SystemCallMessageKind::HostFsMkdirResponse as u16);
                set_payload_data(response, &io_error_to_code(&e).to_le_bytes());
            },
        }
    }

    /// Handles a fully assembled long RMDIR request.
    fn handle_long_rmdir(
        &mut self,
        req: long_msg::LongRmdirRequest,
        response: &mut [u8; Message::PAYLOAD_SIZE],
    ) {
        let Some(path) = self.check_anchored_path(
            req.base,
            req.path,
            SystemCallMessageKind::HostFsRmdirResponse,
            response,
        ) else {
            return;
        };

        let result: io::Result<()> = self
            .namespace
            .lookup(&path, Final::FollowOrLink)
            .and_then(|mut lookup| remove_dir_entry(&mut lookup));
        match result {
            Ok(()) => {
                self.fd_table.invalidate_dir_caches();
                set_kind(response, SystemCallMessageKind::HostFsRmdirResponse as u16);
                set_payload_data(response, &0i32.to_le_bytes());
            },
            Err(e) => {
                set_kind(response, SystemCallMessageKind::HostFsRmdirResponse as u16);
                set_payload_data(response, &io_error_to_code(&e).to_le_bytes());
            },
        }
    }

    /// Handles a fully assembled long SYMLINK request.
    ///
    /// Creates a symbolic link at `linkpath` pointing to the verbatim `target` string.
    /// The `target` is not sandbox-validated at creation time (POSIX semantics: a link's
    /// target is stored as-is and only resolved on dereference). However, a lookup through
    /// the link later rejects any target that escapes the mount root, so an out-of-sandbox
    /// target simply produces an unusable link rather than a security hole.
    ///
    /// The `linkpath` is looked up without following its final component, so an existing
    /// link at that name is not followed.
    fn handle_long_symlink(
        &mut self,
        req: long_msg::LongSymlinkRequest,
        response: &mut [u8; Message::PAYLOAD_SIZE],
    ) {
        set_kind(response, SystemCallMessageKind::HostFsSymlinkResponse as u16);

        // Reject empty target and embedded NUL bytes — these are invalid as POSIX
        // pathnames and would silently corrupt the link.
        if req.target.is_empty() || req.target.as_bytes().contains(&0) {
            set_payload_data(response, &HOSTFS_ERR_INVALID.to_le_bytes());
            return;
        }

        let Some(path) = self.check_anchored_path(
            req.base,
            req.linkpath,
            SystemCallMessageKind::HostFsSymlinkResponse,
            response,
        ) else {
            return;
        };

        let result: io::Result<()> =
            self.namespace
                .lookup(&path, Final::NoFollow)
                .and_then(|mut lookup| {
                    check_writable(&mut lookup, Change::Create)?;
                    lookup.symlink(OsStr::new(&req.target))
                });
        match result {
            Ok(()) => {
                self.fd_table.invalidate_dir_caches();
                set_payload_data(response, &0i32.to_le_bytes());
            },
            Err(e) => {
                log::debug!("hostfsd: symlink failed ({:?}): {}", path.as_str(), e);
                set_payload_data(response, &symlink_error_to_code(&e).to_le_bytes());
            },
        }
    }

    /// Handles a fully assembled long READLINK request.
    fn handle_long_readlink(
        &mut self,
        req: long_msg::LongReadlinkRequest,
        response: &mut [u8; Message::PAYLOAD_SIZE],
    ) {
        let Some(path) = self.check_anchored_path(
            req.base,
            req.path,
            SystemCallMessageKind::HostFsReadlinkResponse,
            response,
        ) else {
            return;
        };
        self.do_readlink(req.op_id, &path, response);
    }

    /// Handles a fully assembled long LSTAT request.
    fn handle_long_lstat(
        &mut self,
        req: long_msg::LongLstatRequest,
        response: &mut [u8; Message::PAYLOAD_SIZE],
    ) {
        let Some(path) = self.check_anchored_path(
            req.base,
            req.path,
            SystemCallMessageKind::HostFsLstatResponse,
            response,
        ) else {
            return;
        };
        self.do_lstat(req.op_id, &path, response);
    }

    /// Handles a fully assembled long path-based following STAT request.
    ///
    /// Reuses the lstat wire format ([`long_msg::LongLstatRequest`]) because the request
    /// shape is identical (a single path). The distinguishing behavior is in
    /// [`Self::do_pathstat`], which follows symbolic links.
    fn handle_long_pathstat(
        &mut self,
        req: long_msg::LongLstatRequest,
        response: &mut [u8; Message::PAYLOAD_SIZE],
    ) {
        let Some(path) = self.check_anchored_path(
            req.base,
            req.path,
            SystemCallMessageKind::HostFsPathStatResponse,
            response,
        ) else {
            return;
        };
        self.do_pathstat(req.op_id, &path, response);
    }

    /// Handles a fully assembled path-based ownership request.
    fn handle_long_chownat(
        &mut self,
        req: long_msg::LongChownAtRequest,
        response: &mut [u8; Message::PAYLOAD_SIZE],
    ) {
        set_kind(response, SystemCallMessageKind::HostFsChownResponse as u16);
        let nofollow: i32 = ::sysapi::fcntl::atflags::AT_SYMLINK_NOFOLLOW;
        if req.flags != 0 && req.flags != nofollow {
            set_payload_data(response, &HOSTFS_ERR_INVALID.to_le_bytes());
            return;
        }

        let Some(path) = self.check_anchored_path(
            req.base,
            req.path,
            SystemCallMessageKind::HostFsChownResponse,
            response,
        ) else {
            return;
        };

        let last: Final = if req.flags == nofollow {
            Final::NoFollow
        } else {
            Final::Follow
        };
        let lookup: io::Result<Lookup<'_>> = self.namespace.lookup(&path, last);
        #[cfg(unix)]
        let result: io::Result<()> = {
            let owner: Option<u32> = (req.owner != u32::MAX).then_some(req.owner);
            let group: Option<u32> = (req.group != u32::MAX).then_some(req.group);
            lookup.and_then(|mut lookup| {
                check_writable(&mut lookup, Change::Update)?;
                lookup.chown(owner, group)
            })
        };
        #[cfg(not(unix))]
        let result: io::Result<()> = lookup.and_then(|mut lookup| {
            check_writable(&mut lookup, Change::Update)?;
            Err(io::Error::new(io::ErrorKind::Unsupported, "ownership changes are not supported"))
        });

        let status: i32 = result.as_ref().map_or_else(io_error_to_code, |_| 0);
        set_payload_data(response, &status.to_le_bytes());
    }

    /// Handles a path-based timestamp update.
    fn handle_long_update_times(
        &mut self,
        req: long_msg::LongUpdateTimesRequest,
        response: &mut [u8; Message::PAYLOAD_SIZE],
    ) {
        set_kind(response, SystemCallMessageKind::HostFsUpdateTimesAtResponse as u16);

        let no_follow: bool = req.flags & ::sysapi::fcntl::atflags::AT_SYMLINK_NOFOLLOW != 0;
        if req.flags & !::sysapi::fcntl::atflags::AT_SYMLINK_NOFOLLOW != 0 {
            set_payload_data(response, &HOSTFS_ERR_INVALID.to_le_bytes());
            return;
        }
        let Some(path) = self.check_anchored_path(
            req.base,
            req.path,
            SystemCallMessageKind::HostFsUpdateTimesAtResponse,
            response,
        ) else {
            return;
        };

        let last: Final = if no_follow {
            Final::NoFollow
        } else {
            Final::Follow
        };
        let mut lookup: Lookup<'_> = match self.namespace.lookup(&path, last) {
            Ok(lookup) => lookup,
            Err(error) => {
                set_payload_data(response, &io_error_to_code(&error).to_le_bytes());
                return;
            },
        };
        let times: FileTimes = match file_times(&req.times) {
            Ok(times) => times,
            Err(error) => {
                set_payload_data(response, &io_error_to_code(&error).to_le_bytes());
                return;
            },
        };
        // A following lookup already followed a final link, so the entry itself is updated.
        let result: io::Result<()> =
            check_writable(&mut lookup, Change::Update).and_then(|()| lookup.set_times(times));
        let status: i32 = result.map(|()| 0).unwrap_or_else(|e| io_error_to_code(&e));
        set_payload_data(response, &status.to_le_bytes());
    }

    /// Handles a fully assembled long CHMOD request.
    fn handle_long_chmod(
        &mut self,
        req: long_msg::LongModePathRequest,
        response: &mut [u8; Message::PAYLOAD_SIZE],
    ) {
        use ::sysapi::fcntl::atflags::AT_SYMLINK_NOFOLLOW;

        set_kind(response, SystemCallMessageKind::HostFsChmodResponse as u16);
        let flags: i32 = req.flags();
        if flags != 0 && flags != AT_SYMLINK_NOFOLLOW {
            set_payload_data(response, &HOSTFS_ERR_INVALID.to_le_bytes());
            return;
        }

        let no_follow: bool = flags == AT_SYMLINK_NOFOLLOW;
        let Some(path) = self.check_anchored_path(
            req.base(),
            req.path().to_owned(),
            SystemCallMessageKind::HostFsChmodResponse,
            response,
        ) else {
            return;
        };

        let last: Final = if no_follow {
            Final::NoFollow
        } else {
            Final::Follow
        };
        let mut lookup: Lookup<'_> = match self.namespace.lookup(&path, last) {
            Ok(lookup) => lookup,
            Err(error) => {
                set_payload_data(response, &io_error_to_code(&error).to_le_bytes());
                return;
            },
        };
        if let Err(error) = check_writable(&mut lookup, Change::Update) {
            set_payload_data(response, &io_error_to_code(&error).to_le_bytes());
            return;
        }

        if no_follow {
            match lookup.inspect() {
                Ok(Some(EntryKind::Symlink)) => {
                    set_payload_data(response, &HOSTFS_ERR_NOT_SUPPORTED.to_le_bytes());
                    return;
                },
                Ok(_) => {},
                Err(error) => {
                    set_payload_data(response, &io_error_to_code(&error).to_le_bytes());
                    return;
                },
            }
        }

        #[cfg(unix)]
        let permissions = fs::Permissions::from_mode(req.mode() as u32);
        #[cfg(not(unix))]
        let permissions = {
            let mut permissions = match lookup.metadata() {
                Ok(metadata) => metadata.permissions(),
                Err(error) => {
                    set_payload_data(response, &io_error_to_code(&error).to_le_bytes());
                    return;
                },
            };
            permissions
                .set_readonly(req.mode() as u32 & ::sysapi::sys_stat::file_mode::S_IWUSR == 0);
            permissions
        };
        let status: i32 = match lookup.set_permissions(permissions) {
            Ok(()) => 0,
            Err(error) => io_error_to_code(&error),
        };
        set_payload_data(response, &status.to_le_bytes());
    }

    /// Handles an inline single-message FCHMOD request.
    fn handle_fchmod(
        &mut self,
        payload: &[u8; Message::PAYLOAD_SIZE],
        response: &mut [u8; Message::PAYLOAD_SIZE],
    ) {
        set_kind(response, SystemCallMessageKind::HostFsFchmodResponse as u16);
        let request: ChmodRequest = ChmodRequest::decode(payload);
        let Some(entry) = self.fd_table.get(request.fd()) else {
            set_payload_data(response, &HOSTFS_ERR_BAD_FD.to_le_bytes());
            return;
        };

        #[cfg(unix)]
        let permissions = fs::Permissions::from_mode(request.mode());
        #[cfg(not(unix))]
        let permissions = {
            let mut permissions = match entry.host().and_then(File::metadata) {
                Ok(metadata) => metadata.permissions(),
                Err(error) => {
                    set_payload_data(response, &io_error_to_code(&error).to_le_bytes());
                    return;
                },
            };
            permissions.set_readonly(request.mode() & ::sysapi::sys_stat::file_mode::S_IWUSR == 0);
            permissions
        };
        let status: i32 = match update_metadata(
            entry,
            |file| file.set_permissions(permissions.clone()),
            |path| fs::set_permissions(path, permissions.clone()),
        ) {
            Ok(()) => 0,
            Err(error) => io_error_to_code(&error),
        };
        set_payload_data(response, &status.to_le_bytes());
    }

    /// Handles a fully assembled long ACCESS request.
    fn handle_long_access(
        &mut self,
        req: long_msg::LongModePathRequest,
        response: &mut [u8; Message::PAYLOAD_SIZE],
    ) {
        use ::sysapi::{
            fcntl::atflags::{
                AT_EACCESS,
                AT_SYMLINK_NOFOLLOW,
            },
            sys_stat::file_mode::{
                S_IRUSR,
                S_IWUSR,
                S_IXUSR,
            },
            unistd::access_mode::{
                R_OK,
                W_OK,
                X_OK,
            },
        };

        set_kind(response, SystemCallMessageKind::HostFsAccessResponse as u16);
        let valid_modes: i32 = R_OK | W_OK | X_OK;
        let valid_flags: i32 = AT_EACCESS | AT_SYMLINK_NOFOLLOW;
        let mode: i32 = req.mode();
        let flags: i32 = req.flags();
        if mode & !valid_modes != 0 || flags & !valid_flags != 0 {
            set_payload_data(response, &HOSTFS_ERR_INVALID.to_le_bytes());
            return;
        }

        let no_follow: bool = flags & AT_SYMLINK_NOFOLLOW != 0;
        let Some(path) = self.check_anchored_path(
            req.base(),
            req.path().to_owned(),
            SystemCallMessageKind::HostFsAccessResponse,
            response,
        ) else {
            return;
        };

        let last: Final = if no_follow {
            Final::NoFollow
        } else {
            Final::Follow
        };
        let mut lookup: Lookup<'_> = match self.namespace.lookup(&path, last) {
            Ok(lookup) => lookup,
            Err(error) => {
                set_payload_data(response, &io_error_to_code(&error).to_le_bytes());
                return;
            },
        };
        // A read-only mount or a synthetic directory may be read and searched, but never changed.
        if mode & W_OK != 0
            && let Err(error) = check_writable(&mut lookup, Change::Update)
        {
            set_payload_data(response, &io_error_to_code(&error).to_le_bytes());
            return;
        }
        if lookup.synthetic().is_some() {
            set_payload_data(response, &0i32.to_le_bytes());
            return;
        }
        let metadata: fs::Metadata = match lookup.metadata() {
            Ok(metadata) => metadata,
            Err(error) => {
                set_payload_data(response, &io_error_to_code(&error).to_le_bytes());
                return;
            },
        };

        #[cfg(unix)]
        let owner_mode: u32 = metadata.permissions().mode();
        #[cfg(not(unix))]
        let owner_mode: u32 = S_IRUSR
            | if metadata.permissions().readonly() {
                0
            } else {
                S_IWUSR
            }
            | if metadata.is_dir() { S_IXUSR } else { 0 };
        let denied: bool = (mode & R_OK != 0 && owner_mode & S_IRUSR == 0)
            || (mode & W_OK != 0 && owner_mode & S_IWUSR == 0)
            || (mode & X_OK != 0 && owner_mode & S_IXUSR == 0);
        let status: i32 = if denied { HOSTFS_ERR_PERMISSION } else { 0 };
        set_payload_data(response, &status.to_le_bytes());
    }

    /// Handles an inline single-message READLINK request.
    fn handle_readlink(
        &mut self,
        payload: &[u8; Message::PAYLOAD_SIZE],
        response: &mut [u8; Message::PAYLOAD_SIZE],
    ) {
        let req: ReadlinkRequest = match ReadlinkRequest::decode(payload) {
            Some(r) => r,
            None => {
                set_kind(response, SystemCallMessageKind::HostFsReadlinkResponse as u16);
                let err = ReadlinkResponse {
                    status: HOSTFS_ERR_INVALID,
                    target_len: 0,
                    target: [0u8; MAX_INLINE_READLINK_TARGET],
                };
                err.encode(response);
                return;
            },
        };
        let path_len: usize = (req.path_len as usize).min(MAX_INLINE_PATH_LEN);
        let path = match HostResolvedPath::from_wire_bytes(&req.path[..path_len]) {
            Ok(s) => s,
            Err(_) => {
                set_kind(response, SystemCallMessageKind::HostFsReadlinkResponse as u16);
                let err = ReadlinkResponse {
                    status: HOSTFS_ERR_INVALID,
                    target_len: 0,
                    target: [0u8; MAX_INLINE_READLINK_TARGET],
                };
                err.encode(response);
                return;
            },
        };
        self.do_readlink(get_op_id(payload), &path, response);
    }

    /// Handles an inline single-message LSTAT request.
    fn handle_lstat(
        &mut self,
        payload: &[u8; Message::PAYLOAD_SIZE],
        response: &mut [u8; Message::PAYLOAD_SIZE],
    ) {
        let req: LstatRequest = match LstatRequest::decode(payload) {
            Some(r) => r,
            None => {
                set_kind(response, SystemCallMessageKind::HostFsLstatResponse as u16);
                let err = LstatResponse {
                    status: HOSTFS_ERR_INVALID,
                    size: 0,
                    mode: 0,
                    kind: file_kind::OTHER,
                };
                err.encode(response);
                return;
            },
        };
        let path_len: usize = (req.path_len as usize).min(MAX_INLINE_PATH_LEN);
        let path = match HostResolvedPath::from_wire_bytes(&req.path[..path_len]) {
            Ok(s) => s,
            Err(_) => {
                set_kind(response, SystemCallMessageKind::HostFsLstatResponse as u16);
                let err = LstatResponse {
                    status: HOSTFS_ERR_INVALID,
                    size: 0,
                    mode: 0,
                    kind: file_kind::OTHER,
                };
                err.encode(response);
                return;
            },
        };
        self.do_lstat(get_op_id(payload), &path, response);
    }

    /// Handles an inline single-message path-based following STAT request.
    ///
    /// Reuses the [`LstatRequest`] wire format (a single inline path). Unlike
    /// [`Self::handle_lstat`], the resolution follows symbolic links (see
    /// [`Self::do_pathstat`]).
    fn handle_pathstat(
        &mut self,
        payload: &[u8; Message::PAYLOAD_SIZE],
        response: &mut [u8; Message::PAYLOAD_SIZE],
    ) {
        let req: LstatRequest = match LstatRequest::decode(payload) {
            Some(r) => r,
            None => {
                set_kind(response, SystemCallMessageKind::HostFsPathStatResponse as u16);
                let err = LstatResponse {
                    status: HOSTFS_ERR_INVALID,
                    size: 0,
                    mode: 0,
                    kind: file_kind::OTHER,
                };
                err.encode(response);
                return;
            },
        };
        let path_len: usize = (req.path_len as usize).min(MAX_INLINE_PATH_LEN);
        let path = match HostResolvedPath::from_wire_bytes(&req.path[..path_len]) {
            Ok(s) => s,
            Err(_) => {
                set_kind(response, SystemCallMessageKind::HostFsPathStatResponse as u16);
                let err = LstatResponse {
                    status: HOSTFS_ERR_INVALID,
                    size: 0,
                    mode: 0,
                    kind: file_kind::OTHER,
                };
                err.encode(response);
                return;
            },
        };
        self.do_pathstat(get_op_id(payload), &path, response);
    }

    /// Shared `readlink` implementation used by both the inline and multi-part
    /// request handlers.
    ///
    /// `op_id` is the request's operation identifier. It is required because a
    /// successful read of a long target produces a multi-part response whose body
    /// embeds the op_id at a fixed offset for vfsd-side routing — callers (inline or
    /// long path) cannot rely on `set_op_id` having been applied to `response` yet.
    fn do_readlink(
        &mut self,
        op_id: OperationId,
        path: &impl LookupPath,
        response: &mut [u8; Message::PAYLOAD_SIZE],
    ) {
        set_kind(response, SystemCallMessageKind::HostFsReadlinkResponse as u16);

        // Read the link itself, as POSIX readlink requires: ENOENT for a missing entry and
        // EINVAL for an entry that is not a symbolic link.
        let target: io::Result<PathBuf> = self
            .namespace
            .lookup(path, Final::NoFollow)
            .and_then(|mut lookup| lookup.read_link());
        match target {
            Ok(target_path) => {
                // Preserve the verbatim target bytes on Unix: `to_string_lossy` would
                // replace invalid UTF-8 sequences with U+FFFD, silently corrupting
                // non-UTF-8 link targets. On Windows, paths are natively UTF-16 and the
                // hostfs wire format is byte-oriented, so a lossy UTF-8 conversion is
                // the closest faithful representation available.
                #[cfg(unix)]
                let target_owned: Vec<u8> = {
                    use std::os::unix::ffi::OsStrExt;
                    target_path.as_os_str().as_bytes().to_vec()
                };
                #[cfg(not(unix))]
                let target_owned: Vec<u8> = target_path.to_string_lossy().into_owned().into_bytes();
                self.answer_path(op_id, &target_owned, response);
            },
            Err(e) => {
                let err = ReadlinkResponse {
                    status: io_error_to_code(&e),
                    target_len: 0,
                    target: [0u8; MAX_INLINE_READLINK_TARGET],
                };
                err.encode(response);
            },
        }
    }

    /// Answers a `readlink()` request, or a request for the path of a directory descriptor, with
    /// `target_bytes`: inline if they fit, in a multi-part response otherwise.
    fn answer_path(
        &mut self,
        op_id: OperationId,
        target_bytes: &[u8],
        response: &mut [u8; Message::PAYLOAD_SIZE],
    ) {
        // Targets exceeding the per-response cap are rejected outright rather
        // than truncated so callers get a deterministic, clear error.
        if target_bytes.len() > ::sysapi::limits::PATH_MAX {
            log::warn!(
                "hostfsd: path answer exceeds PATH_MAX ({} > {})",
                target_bytes.len(),
                ::sysapi::limits::PATH_MAX
            );
            let err = ReadlinkResponse {
                status: HOSTFS_ERR_INVALID,
                target_len: 0,
                target: [0u8; MAX_INLINE_READLINK_TARGET],
            };
            err.encode(response);
            return;
        }
        if target_bytes.len() <= MAX_INLINE_READLINK_TARGET {
            // Inline fast path: target fits in a single response message.
            let mut target_buf: [u8; MAX_INLINE_READLINK_TARGET] =
                [0u8; MAX_INLINE_READLINK_TARGET];
            target_buf[..target_bytes.len()].copy_from_slice(target_bytes);
            let resp = ReadlinkResponse {
                status: 0,
                target_len: target_bytes.len() as u16,
                target: target_buf,
            };
            resp.encode(response);
            return;
        }
        // Multi-part response: emit a stream of `HostFsReadlinkResponsePart`
        // messages. The first part is written into `response` (and returned
        // by `handle_request`); the rest are queued in `extra_responses` for
        // the caller to drain.
        self.emit_long_readlink_response(response, op_id, 0, target_bytes);
    }

    /// Handles a request for the path of a directory descriptor from the hostfs mount point (see
    /// [`Self::directory_path`]), which `fchdir()` makes the working directory. The response has
    /// the format of a `readlink()` response.
    fn handle_directory_path(
        &mut self,
        payload: &[u8; Message::PAYLOAD_SIZE],
        response: &mut [u8; Message::PAYLOAD_SIZE],
    ) {
        set_kind(response, SystemCallMessageKind::HostFsReadlinkResponse as u16);
        let req: StatRequest = StatRequest::decode(payload);
        match self.directory_path(req.fd) {
            Ok(path) => self.answer_path(get_op_id(payload), path.as_bytes(), response),
            Err(status) => ReadlinkResponse {
                status,
                target_len: 0,
                target: [0u8; MAX_INLINE_READLINK_TARGET],
            }
            .encode(response),
        }
    }

    /// Builds a multi-part `HostFsReadlinkResponsePart` stream for a successful
    /// `readlink` whose target exceeds the inline capacity.
    ///
    /// Wire-format details (body layout, per-part framing, chunk size) live in
    /// [`long_msg::serialize_long_readlink_response`] and
    /// [`long_msg::chunk_long_response`]. This method only encodes the policy that
    /// is local to the daemon: the first chunk is written into `first_response`,
    /// and the remaining chunks are queued in `extra_responses` for the caller to
    /// drain via [`Self::take_next_response_part`].
    ///
    /// The `op_id` is recorded in each outer frame's request-ID field and in the first four bytes
    /// of the assembled body, where vfsd's hostfs response assembler reads it.
    fn emit_long_readlink_response(
        &mut self,
        first_response: &mut [u8; Message::PAYLOAD_SIZE],
        op_id: OperationId,
        status: i32,
        target_bytes: &[u8],
    ) {
        // `target_bytes.len()` is bounded above by `PATH_MAX` at the call site, which
        // is well below `MAX_PATH_LEN` (u16::MAX), so the serializer cannot return
        // `None` here. Use a debug-only assert and fall through with an empty body
        // in release builds rather than panic on a malformed input.
        let body: Vec<u8> = long_msg::serialize_long_readlink_response(op_id, status, target_bytes)
            .unwrap_or_default();
        debug_assert!(
            !body.is_empty(),
            "serialize_long_readlink_response failed: target len {} exceeds wire limit",
            target_bytes.len()
        );

        // `target_bytes.len()` is bounded above by `PATH_MAX` at the call site,
        // which keeps the chunked stream well below `MAX_LONG_RESPONSE_PARTS`. The
        // chunker can therefore not return `None` in practice, but guard with a
        // debug assert and drop the response in release builds rather than emit a
        // wrapped/malformed stream.
        let parts_vec: Vec<[u8; Message::PAYLOAD_SIZE]> = match long_msg::chunk_long_response(
            SystemCallMessageKind::HostFsReadlinkResponsePart as u16,
            op_id,
            &body,
        ) {
            Some(v) => v,
            None => {
                debug_assert!(
                    false,
                    "chunk_long_response rejected body of {} bytes (exceeds wire-format limit)",
                    body.len()
                );
                log::error!(
                    "hostfsd: dropping readlink response body ({} bytes) that exceeds the \
                     long-response part limit",
                    body.len()
                );
                return;
            },
        };
        let mut parts: std::vec::IntoIter<[u8; Message::PAYLOAD_SIZE]> = parts_vec.into_iter();
        if let Some(first) = parts.next() {
            *first_response = first;
        }
        self.extra_responses.extend(parts);
    }

    /// Shared `lstat` implementation used by both the inline and multi-part
    /// request handlers.
    fn do_lstat(
        &mut self,
        op_id: OperationId,
        path: &impl LookupPath,
        response: &mut [u8; Message::PAYLOAD_SIZE],
    ) {
        set_kind(response, SystemCallMessageKind::HostFsLstatResponse as u16);

        let metadata: io::Result<Option<fs::Metadata>> = self
            .namespace
            .lookup(path, Final::NoFollow)
            .and_then(metadata_unless_synthetic);
        match metadata {
            Ok(None) => self.answer_synthetic_stat(op_id, response),
            Ok(Some(meta)) => {
                let kind: u8 = metadata_kind(&meta);
                let mode: u32 = metadata_mode(&meta, kind);
                let resp = LstatResponse {
                    status: 0,
                    size: meta.len(),
                    mode,
                    kind,
                };
                resp.encode(response);
                self.queue_stat_times(op_id, metadata_times(&meta));
            },
            Err(e) => {
                let err = LstatResponse {
                    status: io_error_to_code(&e),
                    size: 0,
                    mode: 0,
                    kind: file_kind::OTHER,
                };
                err.encode(response);
            },
        }
    }

    /// Shared path-based *following* stat implementation used by both the inline and
    /// multi-part request handlers.
    ///
    /// This is the following counterpart to [`Self::do_lstat`]: its lookup follows symbolic
    /// links within the sandbox, including the final component. It is the host-side
    /// implementation of a following `fstatat`/`stat(2)` over hostfs.
    ///
    /// The response reuses [`LstatResponse`] (identical wire shape: status, size, mode,
    /// kind) but is tagged with the [`SystemCallMessageKind::HostFsPathStatResponse`]
    /// header. Because the final component is followed, [`metadata_kind`] never reports
    /// [`file_kind::SYMLINK`]: a dangling final link surfaces as the host `ENOENT`, and a
    /// resolved link reports the target's kind.
    fn do_pathstat(
        &mut self,
        op_id: OperationId,
        path: &impl LookupPath,
        response: &mut [u8; Message::PAYLOAD_SIZE],
    ) {
        set_kind(response, SystemCallMessageKind::HostFsPathStatResponse as u16);

        let metadata: io::Result<Option<fs::Metadata>> = self
            .namespace
            .lookup(path, Final::Follow)
            .and_then(metadata_unless_synthetic);
        match metadata {
            Ok(None) => self.answer_synthetic_stat(op_id, response),
            Ok(Some(meta)) => {
                let kind: u8 = metadata_kind(&meta);
                let mode: u32 = metadata_mode(&meta, kind);
                let resp = LstatResponse {
                    status: 0,
                    size: meta.len(),
                    mode,
                    kind,
                };
                resp.encode(response);
                self.queue_stat_times(op_id, metadata_times(&meta));
            },
            Err(e) => {
                let err = LstatResponse {
                    status: io_error_to_code(&e),
                    size: 0,
                    mode: 0,
                    kind: file_kind::OTHER,
                };
                err.encode(response);
            },
        }
    }

    /// Answers a path-based stat of a synthetic directory, and queues its timestamps.
    fn answer_synthetic_stat(
        &mut self,
        op_id: OperationId,
        response: &mut [u8; Message::PAYLOAD_SIZE],
    ) {
        let resp: LstatResponse = LstatResponse {
            status: 0,
            size: 0,
            mode: SYNTHETIC_DIR_MODE,
            kind: file_kind::DIRECTORY,
        };
        resp.encode(response);
        self.queue_stat_times(op_id, SYNTHETIC_DIR_TIMES);
    }

    fn handle_open(
        &mut self,
        payload: &[u8; Message::PAYLOAD_SIZE],
        response: &mut [u8; Message::PAYLOAD_SIZE],
    ) {
        let req: OpenRequest = OpenRequest::decode(payload);
        let path_len: usize = (req.path_len as usize).min(req.path.len());
        let path = match HostResolvedPath::from_wire_bytes(&req.path[..path_len]) {
            Ok(s) => s,
            Err(_) => {
                set_kind(response, SystemCallMessageKind::HostFsOpenResponse as u16);
                set_payload_data(response, &HOSTFS_ERR_INVALID.to_le_bytes());
                return;
            },
        };

        let mut lookup = match self.resolve_open_path(&path, req.flags) {
            Ok(p) => p,
            Err(error) => {
                log::warn!("hostfsd: path resolution failed: {:?}", path.as_str());
                set_kind(response, SystemCallMessageKind::HostFsOpenResponse as u16);
                set_payload_data(response, &error.to_le_bytes());
                return;
            },
        };

        let flags: i32 = req.flags;
        let wronly: bool = (flags & O_ACCMODE) == O_WRONLY;
        let rdwr: bool = (flags & O_ACCMODE) == O_RDWR;

        // Check if this is a directory open.
        let o_directory: bool = (flags & O_DIRECTORY) != 0;

        // POSIX: open(path, O_DIRECTORY) requires distinguishing between
        // "path does not exist" (ENOENT) and "exists but not a directory" (ENOTDIR).
        let kind: Option<EntryKind> = lookup.kind();
        if o_directory && kind != Some(EntryKind::Directory) {
            let code: i32 = if kind.is_some() {
                HOSTFS_ERR_NOT_DIR
            } else {
                HOSTFS_ERR_NOT_FOUND
            };
            set_kind(response, SystemCallMessageKind::HostFsOpenResponse as u16);
            set_payload_data(response, &code.to_le_bytes());
            return;
        }

        let is_dir: bool = o_directory || kind == Some(EntryKind::Directory);

        // Reject write-mode opens on directories without O_DIRECTORY. Without this
        // check, opening a directory with O_RDWR silently succeeds as read-only,
        // which violates POSIX semantics.
        if is_dir && !o_directory && (wronly || rdwr) {
            set_kind(response, SystemCallMessageKind::HostFsOpenResponse as u16);
            set_payload_data(response, &HOSTFS_ERR_IS_DIR.to_le_bytes());
            return;
        }

        // A read-only mount, or a synthetic directory, can neither be written, truncated, nor
        // created in, whatever the permissions of the host.
        if let Some(change) = open_change(flags, kind.is_some(), wronly || rdwr)
            && let Err(error) = check_writable(&mut lookup, change)
        {
            set_kind(response, SystemCallMessageKind::HostFsOpenResponse as u16);
            set_payload_data(response, &io_error_to_code(&error).to_le_bytes());
            return;
        }
        let execute_only: bool = flags & O_EXEC != 0;
        let mount: Option<MountId> = lookup.mount();
        let nodes: Vec<OsString> = self.nodes(lookup.node());
        let denied: Vec<OsString> = self.denied(lookup.rules());
        if let Some(node) = lookup.synthetic() {
            let entry: FdEntry = FdEntry::new(None, true, execute_only, None, self.access(None));
            let id: HostFileId = HostFileId::Synthetic(node.into());
            self.answer_identified_open(entry.at_node(node).with_nodes(nodes), Some(id), response);
            return;
        }

        let (file, created): (File, bool) = if is_dir {
            // For directories, open as read-only. Readdir lists the directory through the handle.
            match open_dir_handle(&mut lookup, flags) {
                Ok(file) => (file, false),
                Err(e) => {
                    log::debug!(
                        "hostfsd: directory open failed (path={:?}, kind={:?}): {}",
                        path.as_str(),
                        e.kind(),
                        e
                    );
                    set_kind(response, SystemCallMessageKind::HostFsOpenResponse as u16);
                    set_payload_data(response, &io_error_to_code(&e).to_le_bytes());
                    return;
                },
            }
        } else {
            match open_regular_file(&mut lookup, req.mode, flags) {
                Ok(result) => result,
                Err(e) => {
                    log::debug!(
                        "hostfsd: open failed (path={:?}, flags={:#x}, kind={:?}): {}",
                        path.as_str(),
                        flags,
                        e.kind(),
                        e
                    );
                    set_kind(response, SystemCallMessageKind::HostFsOpenResponse as u16);
                    set_payload_data(response, &io_error_to_code(&e).to_le_bytes());
                    return;
                },
            }
        };

        if created {
            #[cfg(unix)]
            {
                let permissions: std::fs::Permissions = std::fs::Permissions::from_mode(req.mode);
                if let Err(error) = file.set_permissions(permissions) {
                    drop(file);
                    let _ = lookup.unlink();
                    set_kind(response, SystemCallMessageKind::HostFsOpenResponse as u16);
                    set_payload_data(response, &io_error_to_code(&error).to_le_bytes());
                    return;
                }
            }
        }

        let entry: FdEntry =
            FdEntry::new(Some(file), is_dir, execute_only, mount, self.access(mount));
        self.answer_open(entry.with_nodes(nodes).with_denied(denied), response);
    }

    fn handle_close(
        &mut self,
        payload: &[u8; Message::PAYLOAD_SIZE],
        response: &mut [u8; Message::PAYLOAD_SIZE],
    ) {
        let req: CloseRequest = CloseRequest::decode(payload);
        let success: bool = self.fd_table.close(req.fd);
        let status: i32 = if success { 0 } else { HOSTFS_ERR_IO };
        set_kind(response, SystemCallMessageKind::HostFsCloseResponse as u16);
        set_payload_data(response, &status.to_le_bytes());
    }

    fn handle_read(
        &mut self,
        payload: &[u8; Message::PAYLOAD_SIZE],
        response: &mut [u8; Message::PAYLOAD_SIZE],
    ) {
        let req: ReadRequest = ReadRequest::decode(payload);
        let entry: &mut FdEntry = match self.fd_table.get_mut(req.fd) {
            Some(e) => e,
            None => {
                let resp: ReadResponse = ReadResponse {
                    bytes_read: -1,
                    data: [0u8; MAX_INLINE_READ_DATA],
                };
                resp.encode(response);
                set_kind(response, SystemCallMessageKind::HostFsReadResponse as u16);
                return;
            },
        };

        // Reject reads on directory file descriptors, synthetic ones included.
        let file: &mut File = match entry.file.as_mut() {
            Some(file) if !entry.is_dir && !entry.execute_only => file,
            _ => {
                let resp: ReadResponse = ReadResponse {
                    bytes_read: if entry.execute_only {
                        HOSTFS_ERR_BAD_FD
                    } else {
                        -1
                    },
                    data: [0u8; MAX_INLINE_READ_DATA],
                };
                resp.encode(response);
                set_kind(response, SystemCallMessageKind::HostFsReadResponse as u16);
                return;
            },
        };

        // For positional reads (offset >= 0), save and restore the current position
        // to provide pread() semantics: the file position is not affected.
        let saved_pos: Option<u64> = if req.offset >= 0 {
            let pos: Option<u64> = file.stream_position().ok();
            if file.seek(SeekFrom::Start(req.offset as u64)).is_err() {
                let resp: ReadResponse = ReadResponse {
                    bytes_read: -1,
                    data: [0u8; MAX_INLINE_READ_DATA],
                };
                resp.encode(response);
                set_kind(response, SystemCallMessageKind::HostFsReadResponse as u16);
                return;
            }
            pos
        } else {
            None
        };

        let read_count: usize = (req.count as usize).min(MAX_INLINE_READ_DATA);
        let mut data: [u8; MAX_INLINE_READ_DATA] = [0u8; MAX_INLINE_READ_DATA];

        let result = file.read(&mut data[..read_count]);

        // Restore position after positional read.
        if let Some(pos) = saved_pos {
            let _ = file.seek(SeekFrom::Start(pos));
        }

        match result {
            Ok(n) => {
                let resp: ReadResponse = ReadResponse {
                    bytes_read: n as i32,
                    data,
                };
                resp.encode(response);
                set_kind(response, SystemCallMessageKind::HostFsReadResponse as u16);
            },
            Err(e) => {
                log::debug!("hostfsd: read failed (fd={}, kind={:?}): {}", req.fd, e.kind(), e);
                let resp: ReadResponse = ReadResponse {
                    bytes_read: -1,
                    data: [0u8; MAX_INLINE_READ_DATA],
                };
                resp.encode(response);
                set_kind(response, SystemCallMessageKind::HostFsReadResponse as u16);
            },
        }
    }

    fn handle_write(
        &mut self,
        payload: &[u8; Message::PAYLOAD_SIZE],
        response: &mut [u8; Message::PAYLOAD_SIZE],
    ) {
        let req: WriteRequest = WriteRequest::decode(payload);
        let entry: &mut FdEntry = match self.fd_table.get_mut(req.fd) {
            Some(e) => e,
            None => {
                let resp: WriteResponse = WriteResponse {
                    bytes_written: -1,
                    offset: -1,
                };
                resp.encode(response);
                set_kind(response, SystemCallMessageKind::HostFsWriteResponse as u16);
                return;
            },
        };

        // Reject writes on directory file descriptors, synthetic ones included, and on descriptors
        // of read-only mounts, whatever the permissions of the host.
        let rejection: Option<i32> = if entry.execute_only {
            Some(HOSTFS_ERR_BAD_FD)
        } else if entry.is_dir {
            Some(-1)
        } else if entry.access.is_read_only() {
            log::debug!("hostfsd: write through a read-only descriptor ({:?})", entry.mount);
            Some(HOSTFS_ERR_READ_ONLY)
        } else {
            None
        };
        let file: &mut File = match (rejection, entry.file.as_mut()) {
            (None, Some(file)) => file,
            (rejection, _) => {
                let resp: WriteResponse = WriteResponse {
                    bytes_written: rejection.unwrap_or(-1),
                    offset: -1,
                };
                resp.encode(response);
                set_kind(response, SystemCallMessageKind::HostFsWriteResponse as u16);
                return;
            },
        };

        // For positional writes (offset >= 0), save and restore the current position
        // to provide pwrite() semantics: the file position is not affected.
        let saved_pos: Option<u64> = if req.offset >= 0 {
            let pos: Option<u64> = file.stream_position().ok();
            if file.seek(SeekFrom::Start(req.offset as u64)).is_err() {
                let resp: WriteResponse = WriteResponse {
                    bytes_written: -1,
                    offset: -1,
                };
                resp.encode(response);
                set_kind(response, SystemCallMessageKind::HostFsWriteResponse as u16);
                return;
            }
            pos
        } else {
            None
        };

        let write_count: usize = (req.data_len as usize).min(MAX_INLINE_WRITE_DATA);
        let data: &[u8] = &req.data[..write_count];
        // A write without an offset appends, wherever the file position is: vfsd sends the writes
        // of a descriptor with `O_APPEND` that way, and every other write at its offset, which a
        // positional write keeps, as POSIX requires.
        let result: io::Result<usize> = match saved_pos {
            None => append(file, data),
            Some(_) => file.write(data),
        };
        let resulting_offset: i64 = file
            .stream_position()
            .ok()
            .and_then(|offset| i64::try_from(offset).ok())
            .unwrap_or(-1);

        // Restore position after positional write.
        if let Some(pos) = saved_pos {
            let _ = file.seek(SeekFrom::Start(pos));
        }

        match result {
            Ok(n) => {
                let resp: WriteResponse = WriteResponse {
                    bytes_written: n as i32,
                    offset: resulting_offset,
                };
                resp.encode(response);
                set_kind(response, SystemCallMessageKind::HostFsWriteResponse as u16);
            },
            Err(e) => {
                log::debug!("hostfsd: write failed (fd={}, kind={:?}): {}", req.fd, e.kind(), e);
                let resp: WriteResponse = WriteResponse {
                    bytes_written: -1,
                    offset: -1,
                };
                resp.encode(response);
                set_kind(response, SystemCallMessageKind::HostFsWriteResponse as u16);
            },
        }
    }

    fn handle_stat(
        &mut self,
        payload: &[u8; Message::PAYLOAD_SIZE],
        response: &mut [u8; Message::PAYLOAD_SIZE],
    ) {
        let req: StatRequest = StatRequest::decode(payload);
        let entry: &FdEntry = match self.fd_table.get(req.fd) {
            Some(e) => e,
            None => {
                let resp: StatResponse = StatResponse {
                    status: HOSTFS_ERR_IO,
                    size: 0,
                    mode: 0,
                    is_dir: 0,
                };
                resp.encode(response);
                set_kind(response, SystemCallMessageKind::HostFsStatResponse as u16);
                return;
            },
        };

        // The open handle is the object that the guest opened, even if its path has changed since.
        let Some(file) = entry.file.as_ref() else {
            let resp: StatResponse = StatResponse {
                status: 0,
                size: 0,
                mode: SYNTHETIC_DIR_MODE,
                is_dir: 1,
            };
            resp.encode(response);
            set_kind(response, SystemCallMessageKind::HostFsStatResponse as u16);
            self.queue_stat_times(get_op_id(payload), SYNTHETIC_DIR_TIMES);
            return;
        };
        match file.metadata() {
            Ok(meta) => {
                #[cfg(unix)]
                let mode: u32 = meta.permissions().mode();
                #[cfg(not(unix))]
                let mode: u32 = if meta.permissions().readonly() {
                    0o444
                } else {
                    0o644
                };
                let resp: StatResponse = StatResponse {
                    status: 0,
                    size: meta.len(),
                    mode,
                    is_dir: if meta.is_dir() { 1 } else { 0 },
                };
                resp.encode(response);
                set_kind(response, SystemCallMessageKind::HostFsStatResponse as u16);
                self.queue_stat_times(get_op_id(payload), metadata_times(&meta));
            },
            Err(e) => {
                log::debug!("hostfsd: stat failed (fd={}, kind={:?}): {}", req.fd, e.kind(), e);
                let resp: StatResponse = StatResponse {
                    status: io_error_to_code(&e),
                    size: 0,
                    mode: 0,
                    is_dir: 0,
                };
                resp.encode(response);
                set_kind(response, SystemCallMessageKind::HostFsStatResponse as u16);
            },
        }
    }

    /// Queues timestamps after successful stat metadata.
    fn queue_stat_times(&mut self, op_id: OperationId, times: StatTimesResponse) {
        let mut response: [u8; Message::PAYLOAD_SIZE] = [0; Message::PAYLOAD_SIZE];
        set_kind(&mut response, SystemCallMessageKind::HostFsStatTimesResponse as u16);
        set_op_id(&mut response, op_id);
        times.encode(&mut response);
        self.extra_responses.push_back(response);
    }

    /// Handles a descriptor-based file-system statistics request.
    fn handle_statvfs(
        &mut self,
        payload: &[u8; Message::PAYLOAD_SIZE],
        response: &mut [u8; Message::PAYLOAD_SIZE],
    ) {
        let req: StatRequest = StatRequest::decode(payload);
        let stats: Result<HostStatVfs, i32> = match self.fd_table.get(req.fd) {
            Some(entry) => match &entry.file {
                Some(file) => statvfs::of_file(file)
                    .map(|stats| statvfs::mark_read_only(stats, entry.access.is_read_only()))
                    .map_err(|error| io_error_to_code(&error)),
                None => Ok(statvfs::synthetic()),
            },
            None => Err(HOSTFS_ERR_BAD_FD),
        };
        self.answer_statvfs(get_op_id(payload), stats, response);
    }

    /// Handles a fully assembled path-based file-system statistics request.
    ///
    /// Reuses the lstat wire format ([`long_msg::LongLstatRequest`]), as the request carries a path
    /// only.
    fn handle_long_statvfs(
        &mut self,
        req: long_msg::LongLstatRequest,
        response: &mut [u8; Message::PAYLOAD_SIZE],
    ) {
        let Some(path) = self.check_anchored_path(
            req.base,
            req.path,
            SystemCallMessageKind::HostFsStatVfsResponse,
            response,
        ) else {
            return;
        };
        let stats: Result<HostStatVfs, i32> = self.path_statvfs(&path);
        self.answer_statvfs(req.op_id, stats, response);
    }

    /// Gets the statistics of the file system that holds a path, which must name an entry.
    ///
    /// The path is looked up as a following stat looks it up, and the statistics come from the
    /// handle of the entry that the lookup reached. A trailing separator, `.` or `..` requires a
    /// directory, which the sandbox does not check on Windows.
    fn path_statvfs(&self, path: &impl LookupPath) -> Result<HostStatVfs, i32> {
        let code = |error: io::Error| io_error_to_code(&error);
        let mut lookup = self.namespace.lookup(path, Final::Follow).map_err(code)?;
        if lookup.synthetic().is_some() {
            return Ok(statvfs::synthetic());
        }
        let metadata: fs::Metadata = lookup.metadata().map_err(code)?;
        let final_name: &str = path.as_str().rsplit('/').next().unwrap_or("");
        if matches!(final_name, "" | "." | "..") && !metadata.is_dir() {
            return Err(HOSTFS_ERR_NOT_DIR);
        }
        let read_only: bool = lookup.read_only();
        let entry: &File = lookup.handle().map_err(code)?.ok_or(HOSTFS_ERR_NOT_FOUND)?;
        statvfs::of_file(entry)
            .map(|stats| statvfs::mark_read_only(stats, read_only))
            .map_err(code)
    }

    /// Answers a file-system statistics request, and queues the file-node counts after a success.
    fn answer_statvfs(
        &mut self,
        op_id: OperationId,
        stats: Result<HostStatVfs, i32>,
        response: &mut [u8; Message::PAYLOAD_SIZE],
    ) {
        set_kind(response, SystemCallMessageKind::HostFsStatVfsResponse as u16);
        match stats {
            Ok((blocks, files)) => {
                blocks.encode(response);
                let mut continuation: [u8; Message::PAYLOAD_SIZE] = [0; Message::PAYLOAD_SIZE];
                let kind: SystemCallMessageKind = SystemCallMessageKind::HostFsStatVfsFilesResponse;
                set_kind(&mut continuation, kind as u16);
                set_op_id(&mut continuation, op_id);
                files.encode(&mut continuation);
                self.extra_responses.push_back(continuation);
            },
            Err(status) => StatVfsResponse {
                status,
                ..StatVfsResponse::default()
            }
            .encode(response),
        }
    }

    fn handle_readdir(
        &mut self,
        payload: &[u8; Message::PAYLOAD_SIZE],
        response: &mut [u8; Message::PAYLOAD_SIZE],
    ) {
        let req: ReadDirRequest = ReadDirRequest::decode(payload);

        // Copy the entry out of the cache so the mutable borrow of `self.fd_table` is
        // released before we may need `&mut self` to emit a multi-part response.
        let cached: Result<Option<(String, bool, u64)>, i32> = match self.fd_table.get_mut(req.fd) {
            Some(entry) if !entry.execute_only => entry
                .readdir_at(req.offset as usize, &self.namespace)
                .map(|cached| {
                    cached.map(|c| (c.name.to_string_lossy().into_owned(), c.is_dir, c.size))
                })
                .map_err(|e| {
                    log::debug!(
                        "hostfsd: readdir failed (fd={}, kind={:?}): {}",
                        req.fd,
                        e.kind(),
                        e
                    );
                    io_error_to_code(&e)
                }),
            entry => {
                log::warn!("hostfsd: readdir on unreadable fd {} (offset={})", req.fd, req.offset);
                Err(if entry.is_some() {
                    HOSTFS_ERR_BAD_FD
                } else {
                    HOSTFS_ERR_IO
                })
            },
        };

        let (name, is_dir, size) = match cached {
            Ok(Some(t)) => t,
            // A zero name_len signals the end of the directory with a successful status, or else
            // the failure that its status reports.
            other => {
                set_kind(response, SystemCallMessageKind::HostFsReadDirResponse as u16);
                ReadDirEntry {
                    status: other.err().unwrap_or(0),
                    name_len: 0,
                    is_dir: 0,
                    size: 0,
                    name: [0u8; MAX_DIR_ENTRY_NAME_LEN],
                }
                .encode(response);
                return;
            },
        };

        let name_bytes: &[u8] = name.as_bytes();
        if name_bytes.len() <= MAX_DIR_ENTRY_NAME_LEN {
            // Inline fast path: the name fits in a single response message.
            let mut entry_name: [u8; MAX_DIR_ENTRY_NAME_LEN] = [0u8; MAX_DIR_ENTRY_NAME_LEN];
            entry_name[..name_bytes.len()].copy_from_slice(name_bytes);

            let resp: ReadDirEntry = ReadDirEntry {
                status: 0,
                name_len: name_bytes.len() as u16,
                is_dir: if is_dir { 1 } else { 0 },
                size,
                name: entry_name,
            };
            resp.encode(response);
            set_kind(response, SystemCallMessageKind::HostFsReadDirResponse as u16);
        } else {
            // Multi-part response: the name exceeds the inline capacity, so emit a
            // `HostFsReadDirResponsePart` stream carrying the full name.
            let op_id: OperationId = get_op_id(payload);
            self.emit_long_readdir_response(response, op_id, is_dir, size, name_bytes);
        }
    }

    /// Builds a multi-part `HostFsReadDirResponsePart` stream for a directory entry
    /// whose name exceeds the inline `ReadDirEntry` capacity.
    ///
    /// Wire-format details (body layout, per-part framing, chunk size) live in
    /// [`long_msg::serialize_long_readdir_response`] and
    /// [`long_msg::chunk_long_response`]. The first chunk is written into
    /// `first_response`, and the remaining chunks are queued in `extra_responses` for
    /// the caller to drain via [`Self::take_next_response_part`].
    ///
    /// As with the readlink multi-part response, the `op_id` is carried by both each outer frame's
    /// request-ID field and the first four bytes of the assembled response body.
    fn emit_long_readdir_response(
        &mut self,
        first_response: &mut [u8; Message::PAYLOAD_SIZE],
        op_id: OperationId,
        is_dir: bool,
        size: u64,
        name_bytes: &[u8],
    ) {
        let body: Vec<u8> =
            match long_msg::serialize_long_readdir_response(op_id, is_dir, size, name_bytes) {
                Some(body) => body,
                None => {
                    // Unreachable in practice: host filenames are bounded far below the u16
                    // name-length limit. Guard against emitting a zeroed (and therefore
                    // malformed) frame by falling back to a single-message end-of-directory
                    // marker, so the getdents sweep terminates cleanly instead of leaving the
                    // caller hung on a frame it cannot parse. The op_id is stamped by the
                    // caller (`run` in `handle_request`) because this is not a multi-part
                    // response header.
                    debug_assert!(
                        false,
                        "serialize_long_readdir_response failed: name len {} exceeds wire limit",
                        name_bytes.len()
                    );
                    log::error!(
                        "hostfsd: readdir entry name ({} bytes) exceeds the wire-format limit; \
                         ending directory listing early",
                        name_bytes.len()
                    );
                    set_kind(first_response, SystemCallMessageKind::HostFsReadDirResponse as u16);
                    set_payload_data(first_response, &[0u8; 2]);
                    return;
                },
            };

        let parts_vec: Vec<[u8; Message::PAYLOAD_SIZE]> = match long_msg::chunk_long_response(
            SystemCallMessageKind::HostFsReadDirResponsePart as u16,
            op_id,
            &body,
        ) {
            Some(v) => v,
            None => {
                debug_assert!(
                    false,
                    "chunk_long_response rejected body of {} bytes (exceeds wire-format limit)",
                    body.len()
                );
                log::error!(
                    "hostfsd: dropping readdir response body ({} bytes) that exceeds the \
                     long-response part limit",
                    body.len()
                );
                // Fall back to a well-formed single-message end-of-directory marker so the
                // caller's getdents sweep terminates cleanly.
                set_kind(first_response, SystemCallMessageKind::HostFsReadDirResponse as u16);
                set_payload_data(first_response, &[0u8; 2]);
                return;
            },
        };
        let mut parts: std::vec::IntoIter<[u8; Message::PAYLOAD_SIZE]> = parts_vec.into_iter();
        if let Some(first) = parts.next() {
            *first_response = first;
        }
        self.extra_responses.extend(parts);
    }

    fn handle_mkdir(
        &mut self,
        payload: &[u8; Message::PAYLOAD_SIZE],
        response: &mut [u8; Message::PAYLOAD_SIZE],
    ) {
        let req: MkdirRequest = MkdirRequest::decode(payload);
        let path_len: usize = (req.path_len as usize).min(MAX_INLINE_PATH_LEN);
        let path = match HostResolvedPath::from_wire_bytes(&req.path[..path_len]) {
            Ok(s) => s,
            Err(_) => {
                set_kind(response, SystemCallMessageKind::HostFsMkdirResponse as u16);
                set_payload_data(response, &HOSTFS_ERR_INVALID.to_le_bytes());
                return;
            },
        };

        let result: io::Result<()> =
            self.namespace
                .lookup(&path, Final::FollowOrLink)
                .and_then(|mut lookup| {
                    check_writable(&mut lookup, Change::Create)?;
                    lookup.create_dir(0o777)
                });
        match result {
            Ok(()) => {
                self.fd_table.invalidate_dir_caches();
                set_kind(response, SystemCallMessageKind::HostFsMkdirResponse as u16);
                set_payload_data(response, &0i32.to_le_bytes());
            },
            Err(e) => {
                log::debug!("hostfsd: mkdir failed ({:?}): {}", path.as_str(), e);
                set_kind(response, SystemCallMessageKind::HostFsMkdirResponse as u16);
                set_payload_data(response, &io_error_to_code(&e).to_le_bytes());
            },
        }
    }

    fn handle_rmdir(
        &mut self,
        payload: &[u8; Message::PAYLOAD_SIZE],
        response: &mut [u8; Message::PAYLOAD_SIZE],
    ) {
        let req: RmdirRequest = RmdirRequest::decode(payload);
        let path_len: usize = (req.path_len as usize).min(MAX_INLINE_PATH_LEN);
        let path = match HostResolvedPath::from_wire_bytes(&req.path[..path_len]) {
            Ok(s) => s,
            Err(_) => {
                set_kind(response, SystemCallMessageKind::HostFsRmdirResponse as u16);
                set_payload_data(response, &HOSTFS_ERR_INVALID.to_le_bytes());
                return;
            },
        };

        let result: io::Result<()> = self
            .namespace
            .lookup(&path, Final::FollowOrLink)
            .and_then(|mut lookup| remove_dir_entry(&mut lookup));
        match result {
            Ok(()) => {
                self.fd_table.invalidate_dir_caches();
                set_kind(response, SystemCallMessageKind::HostFsRmdirResponse as u16);
                set_payload_data(response, &0i32.to_le_bytes());
            },
            Err(e) => {
                set_kind(response, SystemCallMessageKind::HostFsRmdirResponse as u16);
                set_payload_data(response, &io_error_to_code(&e).to_le_bytes());
            },
        }
    }

    fn handle_unlink(
        &mut self,
        payload: &[u8; Message::PAYLOAD_SIZE],
        response: &mut [u8; Message::PAYLOAD_SIZE],
    ) {
        let req: UnlinkRequest = UnlinkRequest::decode(payload);
        let path_len: usize = (req.path_len as usize).min(MAX_INLINE_PATH_LEN);
        let path = match HostResolvedPath::from_wire_bytes(&req.path[..path_len]) {
            Ok(s) => s,
            Err(_) => {
                set_kind(response, SystemCallMessageKind::HostFsUnlinkResponse as u16);
                set_payload_data(response, &HOSTFS_ERR_INVALID.to_le_bytes());
                return;
            },
        };

        let result: io::Result<()> = self
            .namespace
            .lookup(&path, entry_final(&path))
            .and_then(|mut lookup| unlink_entry(&path, &mut lookup));
        match result {
            Ok(()) => {
                self.fd_table.invalidate_dir_caches();
                set_kind(response, SystemCallMessageKind::HostFsUnlinkResponse as u16);
                set_payload_data(response, &0i32.to_le_bytes());
            },
            Err(e) => {
                set_kind(response, SystemCallMessageKind::HostFsUnlinkResponse as u16);
                set_payload_data(response, &io_error_to_code(&e).to_le_bytes());
            },
        }
    }

    fn handle_rename(
        &mut self,
        payload: &[u8; Message::PAYLOAD_SIZE],
        response: &mut [u8; Message::PAYLOAD_SIZE],
    ) {
        let req: RenameRequest = RenameRequest::decode(payload);
        let old_len: usize = req.old_path_len as usize;
        let new_len: usize = req.new_path_len as usize;

        // Reject if paths exceed the inline buffer capacity.
        if old_len > MAX_INLINE_PATH_LEN || old_len + new_len > MAX_INLINE_PATH_LEN {
            log::warn!("hostfsd: rename paths too long (old={old_len}, new={new_len})");
            set_kind(response, SystemCallMessageKind::HostFsRenameResponse as u16);
            set_payload_data(response, &HOSTFS_ERR_INVALID.to_le_bytes());
            return;
        }

        let old_relative = match HostResolvedPath::from_wire_bytes(&req.paths[..old_len]) {
            Ok(s) => s,
            Err(_) => {
                set_kind(response, SystemCallMessageKind::HostFsRenameResponse as u16);
                set_payload_data(response, &HOSTFS_ERR_INVALID.to_le_bytes());
                return;
            },
        };
        let new_relative =
            match HostResolvedPath::from_wire_bytes(&req.paths[old_len..old_len + new_len]) {
                Ok(s) => s,
                Err(_) => {
                    set_kind(response, SystemCallMessageKind::HostFsRenameResponse as u16);
                    set_payload_data(response, &HOSTFS_ERR_INVALID.to_le_bytes());
                    return;
                },
            };

        let (from_last, to_last): (Final, Final) = (
            rename_final(&old_relative, &new_relative),
            rename_final(&new_relative, &old_relative),
        );
        let result: io::Result<()> =
            self.namespace
                .lookup(&old_relative, from_last)
                .and_then(|mut from| {
                    let mut to: Lookup<'_> = self.namespace.lookup(&new_relative, to_last)?;
                    rename_entry(&old_relative, &mut from, &new_relative, &mut to)
                });
        match result {
            Ok(()) => {
                self.fd_table.invalidate_dir_caches();
                set_kind(response, SystemCallMessageKind::HostFsRenameResponse as u16);
                set_payload_data(response, &0i32.to_le_bytes());
            },
            Err(e) => {
                log::debug!(
                    "hostfsd: rename failed ({:?} -> {:?}, kind={:?}): {}",
                    old_relative.as_str(),
                    new_relative.as_str(),
                    e.kind(),
                    e
                );
                set_kind(response, SystemCallMessageKind::HostFsRenameResponse as u16);
                set_payload_data(response, &io_error_to_code(&e).to_le_bytes());
            },
        }
    }

    fn handle_lseek(
        &mut self,
        payload: &[u8; Message::PAYLOAD_SIZE],
        response: &mut [u8; Message::PAYLOAD_SIZE],
    ) {
        let req: LseekRequest = LseekRequest::decode(payload);
        let entry: &mut FdEntry = match self.fd_table.get_mut(req.fd) {
            Some(e) => e,
            None => {
                // Invalid FD → return EBADF-equivalent via structured error code in data.
                set_kind(response, SystemCallMessageKind::HostFsLseekResponse as u16);
                set_payload_data(response, &(HOSTFS_ERR_IO as i64).to_le_bytes());
                return;
            },
        };

        let seek_from: SeekFrom = match req.whence {
            SEEK_SET => {
                if req.offset < 0 {
                    // POSIX: SEEK_SET with negative offset → EINVAL.
                    set_kind(response, SystemCallMessageKind::HostFsLseekResponse as u16);
                    set_payload_data(response, &(HOSTFS_ERR_INVALID as i64).to_le_bytes());
                    return;
                }
                SeekFrom::Start(req.offset as u64)
            },
            SEEK_CUR => SeekFrom::Current(req.offset),
            SEEK_END => SeekFrom::End(req.offset),
            _ => {
                // Unknown whence → EINVAL.
                set_kind(response, SystemCallMessageKind::HostFsLseekResponse as u16);
                set_payload_data(response, &(HOSTFS_ERR_INVALID as i64).to_le_bytes());
                return;
            },
        };

        // A synthetic directory has no data, so its offset is virtual, as that of an execute-only
        // descriptor.
        let virtual_offset: bool = entry.execute_only || entry.file.is_none();
        let result: Result<u64, i32> = if virtual_offset {
            seek_execute(entry, seek_from)
        } else {
            entry
                .host_mut()
                .and_then(|file| file.seek(seek_from))
                .map_err(|_| HOSTFS_ERR_IO)
        };
        match result {
            Ok(pos) => {
                let resp: LseekResponse = LseekResponse { offset: pos as i64 };
                resp.encode(response);
                set_kind(response, SystemCallMessageKind::HostFsLseekResponse as u16);
            },
            Err(error) => {
                log::warn!("hostfsd: lseek failed (fd={}, error={})", req.fd, error);
                set_kind(response, SystemCallMessageKind::HostFsLseekResponse as u16);
                set_payload_data(response, &(error as i64).to_le_bytes());
            },
        }
    }

    fn handle_truncate(
        &mut self,
        payload: &[u8; Message::PAYLOAD_SIZE],
        response: &mut [u8; Message::PAYLOAD_SIZE],
    ) {
        let req: TruncateRequest = TruncateRequest::decode(payload);

        // Reject negative lengths (POSIX: ftruncate with negative length → EINVAL).
        if req.length < 0 {
            set_kind(response, SystemCallMessageKind::HostFsTruncateResponse as u16);
            set_payload_data(response, &HOSTFS_ERR_INVALID.to_le_bytes());
            return;
        }

        let entry: &mut FdEntry = match self.fd_table.get_mut(req.fd) {
            Some(e) => e,
            None => {
                set_kind(response, SystemCallMessageKind::HostFsTruncateResponse as u16);
                set_payload_data(response, &HOSTFS_ERR_IO.to_le_bytes());
                return;
            },
        };

        if entry.execute_only {
            set_kind(response, SystemCallMessageKind::HostFsTruncateResponse as u16);
            set_payload_data(response, &HOSTFS_ERR_BAD_FD.to_le_bytes());
            return;
        }

        // Reject truncate on directory file descriptors.
        if entry.is_dir {
            set_kind(response, SystemCallMessageKind::HostFsTruncateResponse as u16);
            set_payload_data(response, &HOSTFS_ERR_IS_DIR.to_le_bytes());
            return;
        }

        // The guest cannot truncate a file of a read-only mount, whatever the permissions of the
        // host.
        if entry.access.is_read_only() {
            log::debug!("hostfsd: truncate through a read-only descriptor ({:?})", entry.mount);
            set_kind(response, SystemCallMessageKind::HostFsTruncateResponse as u16);
            set_payload_data(response, &HOSTFS_ERR_READ_ONLY.to_le_bytes());
            return;
        }

        match entry
            .host()
            .and_then(|file| file.set_len(req.length as u64))
        {
            Ok(()) => {
                set_kind(response, SystemCallMessageKind::HostFsTruncateResponse as u16);
                set_payload_data(response, &0i32.to_le_bytes());
            },
            Err(e) => {
                set_kind(response, SystemCallMessageKind::HostFsTruncateResponse as u16);
                set_payload_data(response, &io_error_to_code(&e).to_le_bytes());
            },
        }
    }

    fn handle_chown(
        &mut self,
        payload: &[u8; Message::PAYLOAD_SIZE],
        response: &mut [u8; Message::PAYLOAD_SIZE],
    ) {
        let req: ChownRequest = ChownRequest::decode(payload);
        set_kind(response, SystemCallMessageKind::HostFsChownResponse as u16);
        let entry: &FdEntry = match self.fd_table.get(req.fd) {
            Some(entry) => entry,
            None => {
                set_payload_data(response, &HOSTFS_ERR_IO.to_le_bytes());
                return;
            },
        };

        #[cfg(unix)]
        let result: io::Result<()> = {
            let owner: Option<u32> = (req.owner != u32::MAX).then_some(req.owner);
            let group: Option<u32> = (req.group != u32::MAX).then_some(req.group);
            update_metadata(
                entry,
                |file| ::std::os::unix::fs::fchown(file, owner, group),
                |path| ::std::os::unix::fs::chown(path, owner, group),
            )
        };
        #[cfg(not(unix))]
        let result: io::Result<()> = {
            let unsupported = || {
                Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "ownership changes are not supported",
                ))
            };
            update_metadata(entry, |_: &File| unsupported(), |_: &Path| unsupported())
        };

        let status: i32 = result.as_ref().map_or_else(io_error_to_code, |_| 0);
        set_payload_data(response, &status.to_le_bytes());
    }

    fn handle_update_times(
        &mut self,
        payload: &[u8; Message::PAYLOAD_SIZE],
        response: &mut [u8; Message::PAYLOAD_SIZE],
    ) {
        set_kind(response, SystemCallMessageKind::HostFsUpdateTimesResponse as u16);
        let request: UpdateTimesRequest = match UpdateTimesRequest::decode(payload) {
            Some(request) => request,
            None => {
                set_payload_data(response, &HOSTFS_ERR_INVALID.to_le_bytes());
                return;
            },
        };
        let times: FileTimes = match file_times(&request.times) {
            Ok(times) => times,
            Err(error) => {
                set_payload_data(response, &io_error_to_code(&error).to_le_bytes());
                return;
            },
        };
        let entry: &FdEntry = match self.fd_table.get(request.fd) {
            Some(entry) => entry,
            None => {
                set_payload_data(response, &HOSTFS_ERR_BAD_FD.to_le_bytes());
                return;
            },
        };
        let status: i32 =
            update_metadata(entry, |file| file.set_times(times), |path| fs::set_times(path, times))
                .map(|()| 0)
                .unwrap_or_else(|error| io_error_to_code(&error));
        set_payload_data(response, &status.to_le_bytes());
    }

    fn handle_flush(
        &mut self,
        payload: &[u8; Message::PAYLOAD_SIZE],
        response: &mut [u8; Message::PAYLOAD_SIZE],
    ) {
        let req: FlushRequest = FlushRequest::decode(payload);
        let entry: &mut FdEntry = match self.fd_table.get_mut(req.fd) {
            Some(e) => e,
            None => {
                set_kind(response, SystemCallMessageKind::HostFsFlushResponse as u16);
                set_payload_data(response, &HOSTFS_ERR_IO.to_le_bytes());
                return;
            },
        };

        if entry.execute_only {
            set_kind(response, SystemCallMessageKind::HostFsFlushResponse as u16);
            set_payload_data(response, &HOSTFS_ERR_BAD_FD.to_le_bytes());
            return;
        }
        // A synthetic directory has no data to flush.
        match entry.file.as_mut().map_or(Ok(()), Write::flush) {
            Ok(()) => {
                set_kind(response, SystemCallMessageKind::HostFsFlushResponse as u16);
                set_payload_data(response, &0i32.to_le_bytes());
            },
            Err(e) => {
                set_kind(response, SystemCallMessageKind::HostFsFlushResponse as u16);
                set_payload_data(response, &io_error_to_code(&e).to_le_bytes());
            },
        }
    }
}

/// Converts an `io::Error` to a simple integer error code.
///
/// These codes are defined in the `hostfs-api` crate as `HOSTFS_ERR_*` constants.
///
/// `ELOOP` (too many levels of symbolic links) is detected via the raw OS error code
/// because `std::io::ErrorKind::FilesystemLoop` is unstable. The Linux/macOS code is
/// `40`/`62`; on Windows the closest equivalent reported by `CreateFileW` when a
/// reparse-point chain cannot be resolved is `ERROR_CANT_RESOLVE_FILENAME` (1921).
fn io_error_to_code(e: &io::Error) -> i32 {
    // ELOOP-style errors do not have a stable `ErrorKind`, so probe the raw OS code.
    if let Some(raw) = e.raw_os_error() {
        #[cfg(unix)]
        if raw == ::sysapi::errno::EPERM {
            return HOSTFS_ERR_NOT_PERMITTED;
        }
        #[cfg(target_os = "linux")]
        const ELOOP_RAW: i32 = 40;
        #[cfg(target_os = "macos")]
        const ELOOP_RAW: i32 = 62;
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        const ELOOP_RAW: i32 = i32::MIN; // sentinel: no match on this platform
        if raw == ELOOP_RAW {
            return HOSTFS_ERR_LOOP;
        }
        #[cfg(windows)]
        if raw == ERROR_CANT_RESOLVE_FILENAME {
            return HOSTFS_ERR_LOOP;
        }
    }
    match e.kind() {
        io::ErrorKind::NotFound => HOSTFS_ERR_NOT_FOUND,
        io::ErrorKind::PermissionDenied => HOSTFS_ERR_PERMISSION,
        io::ErrorKind::AlreadyExists => HOSTFS_ERR_EXISTS,
        io::ErrorKind::CrossesDevices => HOSTFS_ERR_CROSS_DEVICE,
        io::ErrorKind::InvalidInput => HOSTFS_ERR_INVALID,
        io::ErrorKind::NotADirectory => HOSTFS_ERR_NOT_DIR,
        io::ErrorKind::IsADirectory => HOSTFS_ERR_IS_DIR,
        io::ErrorKind::DirectoryNotEmpty => HOSTFS_ERR_NOT_EMPTY,
        io::ErrorKind::Unsupported => HOSTFS_ERR_NOT_SUPPORTED,
        io::ErrorKind::ReadOnlyFilesystem => HOSTFS_ERR_READ_ONLY,
        io::ErrorKind::ResourceBusy => HOSTFS_ERR_BUSY,
        _ => HOSTFS_ERR_IO,
    }
}

/// Whether `path` ends with a separator, `.` or `..`, which require it to name a directory, while
/// a lookup of `path` drops a trailing separator, so that its final entry may be a file. The
/// separators are those that the lookup splits at: `/`, and also `\` on Windows.
fn names_directory(path: &HostResolvedPath) -> bool {
    let separator = |c: char| c == '/' || (cfg!(windows) && c == '\\');
    matches!(path.as_str().rsplit(separator).next(), Some("" | "." | ".."))
}

/// Returns how an operation on the final entry of `path` itself looks `path` up: without following
/// a final link, unless `path` ends with `..`, or is a lone `.`, which names no entry but a
/// directory that the lookup resolves, so that it fails as its prefix does, with `ENOTDIR` after a
/// file or `ENOENT` after a missing entry, while a lookup that leaves the final component
/// uninspected rejects it (`EACCES`).
fn entry_final(path: &HostResolvedPath) -> Final {
    match Path::new(path.as_str()).components().next_back() {
        Some(Component::Normal(_)) => Final::NoFollow,
        _ => Final::FollowOrLink,
    }
}

/// Returns how a rename between `path` and `other` looks `path` up: as it follows a final link,
/// unless either path requires a directory (see [`names_directory()`]), which only the entries
/// themselves may be, as on Linux, where a link named so fails with `ENOTDIR`, whatever it leads
/// to (see [`entry_final()`]).
fn rename_final(path: &HostResolvedPath, other: &HostResolvedPath) -> Final {
    match names_directory(path) || names_directory(other) {
        true => entry_final(path),
        false => Final::FollowOrLink,
    }
}

/// Renames the final entry of `from`, the lookup of `from_path`, to the final entry of `to`, the
/// lookup of `to_path`.
///
/// The root of a mount and the directories of the namespace keep their names, so renaming or
/// replacing one fails with `EBUSY`, and an entry cannot move to another mount (`EXDEV`). Nor can
/// a directory move from or to a path that a denied path extends (`EACCES`): it would take a denied
/// entry out of the path, or bring one into it, unknown to the descriptors open in the directory.
/// A path that requires a directory (see [`names_directory()`]) never moves a file: it fails with
/// `ENOTDIR`, or with `EISDIR` if only `to_path` requires one and names a directory, which a file
/// cannot replace, but with `ENOENT` for a missing source, whatever the destination is. Nor does a
/// directory then replace anything but a directory (`ENOTDIR`), as on Linux, and the host moves
/// the source only if it still is a directory.
fn rename_entry(
    from_path: &HostResolvedPath,
    from: &mut Lookup<'_>,
    to_path: &HostResolvedPath,
    to: &mut Lookup<'_>,
) -> io::Result<()> {
    if from.node().is_some() || to.node().is_some() {
        return Err(io::ErrorKind::ResourceBusy.into());
    }
    if (!from.rules().is_empty() || !to.rules().is_empty())
        && from.inspect()? == Some(EntryKind::Directory)
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    if from.mount() != to.mount() {
        return Err(io::ErrorKind::CrossesDevices.into());
    }
    check_writable(from, Change::Remove)?;
    if !names_directory(from_path) && !names_directory(to_path) {
        return from.rename(to);
    }
    let moved: EntryKind = from.inspect()?.ok_or(io::ErrorKind::NotFound)?;
    let replaced: Option<EntryKind> = to.inspect()?;
    if moved == EntryKind::Directory {
        if replaced.is_some_and(|kind| kind != EntryKind::Directory) {
            return Err(io::ErrorKind::NotADirectory.into());
        }
        return from.rename_directory(to);
    }
    if !names_directory(from_path) && replaced == Some(EntryKind::Directory) {
        return Err(io::ErrorKind::IsADirectory.into());
    }
    Err(io::ErrorKind::NotADirectory.into())
}

/// Creates the final entry of `to` as a hard link to the final entry of `from`, which must be in
/// the same mount (`EXDEV`). The root of a mount and the directories of the namespace exist.
fn link_entry(from: &Lookup<'_>, to: &mut Lookup<'_>) -> io::Result<()> {
    if to.node().is_some() {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    if from.mount() != to.mount() {
        return Err(io::ErrorKind::CrossesDevices.into());
    }
    check_writable(to, Change::Create)?;
    from.link(to)
}

/// Removes the final entry of `lookup`, the lookup of `path`, which must not be a directory: the
/// root of a mount and the directories of the namespace are directories. A path that requires a
/// directory (see [`names_directory()`]) removes nothing: it fails with `EISDIR` for a directory,
/// `ENOTDIR` for another entry, and `ENOENT` for a missing one, whatever replaces it meanwhile.
fn unlink_entry(path: &HostResolvedPath, lookup: &mut Lookup<'_>) -> io::Result<()> {
    if lookup.node().is_some() {
        return Err(io::ErrorKind::IsADirectory.into());
    }
    check_writable(lookup, Change::Remove)?;
    if names_directory(path) {
        return Err(match lookup.inspect()? {
            None => io::ErrorKind::NotFound,
            Some(EntryKind::Directory) => io::ErrorKind::IsADirectory,
            Some(_) => io::ErrorKind::NotADirectory,
        }
        .into());
    }
    lookup.unlink()
}

/// Removes the final entry of `lookup`, which must be an empty directory: removing the root of a
/// mount or a directory of the namespace fails with `EBUSY`.
fn remove_dir_entry(lookup: &mut Lookup<'_>) -> io::Result<()> {
    if lookup.node().is_some() {
        return Err(io::ErrorKind::ResourceBusy.into());
    }
    check_writable(lookup, Change::Remove)?;
    lookup.remove_dir()
}

/// How an operation changes the final entry of a lookup.
#[derive(Clone, Copy)]
enum Change {
    /// The operation creates the entry.
    Create,
    /// The operation changes the entry, which must exist.
    Update,
    /// The operation removes or moves the entry.
    Remove,
}

/// Returns how an open with `flags` changes the entry that it opens, which exists if `exists` is
/// set, and which the open `writes` if set, or `None` if the open changes nothing.
fn open_change(flags: i32, exists: bool, writes: bool) -> Option<Change> {
    if flags & O_CREAT != 0 && !exists {
        Some(Change::Create)
    } else if writes || flags & O_TRUNC != 0 {
        Some(Change::Update)
    } else {
        None
    }
}

/// Fails if the guest cannot `change` the final entry of `lookup`, because the directory that holds
/// it, or that the path names, belongs to a read-only mount or is synthetic.
///
/// Such a directory rejects every change with `EROFS`, whatever the permissions of the host, after
/// the errors that Linux reports first: `EEXIST` for an entry to create that exists, and `ENOENT`
/// for a missing entry to update. Linux rejects a removal or a move before it looks the entry up.
fn check_writable(lookup: &mut Lookup<'_>, change: Change) -> io::Result<()> {
    if !lookup.read_only() {
        return Ok(());
    }
    let error: io::ErrorKind = match change {
        Change::Create if lookup.inspect()?.is_some() => io::ErrorKind::AlreadyExists,
        Change::Update if lookup.inspect()?.is_none() => io::ErrorKind::NotFound,
        Change::Create | Change::Update | Change::Remove => io::ErrorKind::ReadOnlyFilesystem,
    };
    Err(error.into())
}

/// Returns the metadata of the entry that `lookup` reached, or `None` for a synthetic directory,
/// which has no host metadata.
fn metadata_unless_synthetic(mut lookup: Lookup<'_>) -> io::Result<Option<fs::Metadata>> {
    if lookup.synthetic().is_some() {
        return Ok(None);
    }
    lookup.metadata().map(Some)
}

/// Keeps seek state without requiring data access on metadata-only native handles.
fn seek_execute(entry: &mut FdEntry, from: SeekFrom) -> Result<u64, i32> {
    let (base, offset): (u64, i64) = match from {
        SeekFrom::Start(position) => (position, 0),
        SeekFrom::Current(offset) => (entry.execute_position, offset),
        SeekFrom::End(offset) => (
            match &entry.file {
                Some(file) => file
                    .metadata()
                    .map_err(|error| io_error_to_code(&error))?
                    .len(),
                // A synthetic directory has no data.
                None => 0,
            },
            offset,
        ),
    };
    let position: u64 = base.checked_add_signed(offset).ok_or(if offset < 0 {
        HOSTFS_ERR_INVALID
    } else {
        HOSTFS_ERR_OVERFLOW
    })?;
    if position > i64::MAX as u64 {
        return Err(HOSTFS_ERR_OVERFLOW);
    }
    entry.execute_position = position;
    Ok(position)
}

/// Opens a directory as a [`File`] in a cross-platform way.
///
/// On Windows, a directory handle requires `FILE_FLAG_BACKUP_SEMANTICS`. This helper sets that
/// flag so that directory handles (e.g., dirfds opened with `O_DIRECTORY`) can be obtained.
fn open_dir_handle(lookup: &mut Lookup<'_>, flags: i32) -> io::Result<File> {
    let mut options: OpenOptions = OpenOptions::new();
    options.read(true);
    configure_open_flags(&mut options, flags, true);
    #[cfg(windows)]
    {
        const GENERIC_READ: u32 = 0x8000_0000;
        const FILE_WRITE_ATTRIBUTES: u32 = 0x0000_0100;
        if flags & O_EXEC == 0 {
            options.access_mode(GENERIC_READ | FILE_WRITE_ATTRIBUTES);
        }
    }
    open_checked(lookup, &options, flags)
}

/// Keeps final-component checks in the native open, including after sandbox preflight.
fn configure_open_flags(options: &mut OpenOptions, flags: i32, directory: bool) {
    #[cfg(unix)]
    {
        let execute_flags: i32 = if flags & O_EXEC != 0 { libc::O_PATH } else { 0 };
        options.custom_flags(
            (if flags & O_NOFOLLOW != 0 {
                libc::O_NOFOLLOW
            } else {
                0
            }) | (if directory { libc::O_DIRECTORY } else { 0 })
                | execute_flags,
        );
    }
    #[cfg(windows)]
    {
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        const FILE_EXECUTE: u32 = 0x0000_0020;
        const FILE_READ_ATTRIBUTES: u32 = 0x0000_0080;
        const FILE_WRITE_ATTRIBUTES: u32 = 0x0000_0100;
        if flags & O_EXEC != 0 {
            options.access_mode(FILE_EXECUTE | FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES);
        }
        options.custom_flags(
            (if flags & O_NOFOLLOW != 0 {
                FILE_FLAG_OPEN_REPARSE_POINT
            } else {
                0
            }) | (if directory {
                FILE_FLAG_BACKUP_SEMANTICS
            } else {
                0
            }),
        );
    }
}

/// Opens the looked-up entry and rejects a handle to a link, which `O_NOFOLLOW` kept or which
/// replaced the entry after the lookup. Also checks the existing execute permission model.
fn open_checked(lookup: &mut Lookup<'_>, options: &OpenOptions, flags: i32) -> io::Result<File> {
    let file: File = lookup.open(options)?;
    if file.metadata()?.file_type().is_symlink() {
        #[cfg(windows)]
        return Err(io::Error::from_raw_os_error(ERROR_CANT_RESOLVE_FILENAME));
        #[cfg(unix)]
        return Err(io::Error::from_raw_os_error(libc::ELOOP));
    }
    if flags & O_EXEC != 0 {
        let metadata: fs::Metadata = file.metadata()?;
        if metadata_mode(&metadata, metadata_kind(&metadata))
            & ::sysapi::sys_stat::file_mode::S_IXUSR
            == 0
        {
            return Err(io::Error::from(io::ErrorKind::PermissionDenied));
        }
    }
    Ok(file)
}

/// Translates an `io::Error` from a symlink creation attempt into a hostfs error code.
///
/// Has the same behaviour as [`io_error_to_code`] for the cases it can handle, plus a
/// Windows-specific mapping of `ERROR_PRIVILEGE_NOT_HELD` (raw OS code 1314) to
/// [`HOSTFS_ERR_NOT_SUPPORTED`]. That error appears when the daemon is run without
/// Developer Mode and without the symlink privilege, and surfacing it as a distinct
/// code lets the guest report a clearer diagnostic.
fn symlink_error_to_code(e: &io::Error) -> i32 {
    #[cfg(windows)]
    {
        // ERROR_PRIVILEGE_NOT_HELD: returned when setting a symbolic link's reparse point
        // without SeCreateSymbolicLinkPrivilege (e.g., no Developer Mode).
        const ERROR_PRIVILEGE_NOT_HELD: i32 = 1314;
        if e.raw_os_error() == Some(ERROR_PRIVILEGE_NOT_HELD) {
            return HOSTFS_ERR_NOT_SUPPORTED;
        }
    }
    io_error_to_code(e)
}

/// Derives a hostfs [`file_kind`] discriminant from host [`fs::Metadata`].
///
/// Symbolic links take precedence over the regular/dir classification because the
/// metadata is expected to come from [`fs::symlink_metadata`] (an `lstat`), and the
/// caller wants to know that the path resolves to a link rather than what the link
/// points to.
fn metadata_kind(meta: &fs::Metadata) -> u8 {
    let ft = meta.file_type();
    if ft.is_symlink() {
        file_kind::SYMLINK
    } else if ft.is_dir() {
        file_kind::DIRECTORY
    } else if ft.is_file() {
        file_kind::REGULAR
    } else {
        file_kind::OTHER
    }
}

/// Host timestamps with full available precision.
#[cfg(unix)]
fn metadata_times(meta: &fs::Metadata) -> StatTimesResponse {
    let time = |tv_sec: i64, tv_nsec: i64| {
        let tv_nsec: u32 = match u32::try_from(tv_nsec) {
            Ok(tv_nsec) if tv_nsec < 1_000_000_000 => tv_nsec,
            _ => {
                log::warn!("hostfsd: invalid metadata nanoseconds (tv_nsec={})", tv_nsec);
                0
            },
        };
        StatTime { tv_sec, tv_nsec }
    };
    StatTimesResponse {
        atim: time(meta.atime(), meta.atime_nsec()),
        mtim: time(meta.mtime(), meta.mtime_nsec()),
        ctim: time(meta.ctime(), meta.ctime_nsec()),
    }
}

/// Host timestamps with full available precision.
#[cfg(not(unix))]
fn metadata_times(meta: &fs::Metadata) -> StatTimesResponse {
    let time = |result: io::Result<SystemTime>| {
        let Ok(value) = result else {
            return StatTime {
                tv_sec: 0,
                tv_nsec: 0,
            };
        };
        match value.duration_since(UNIX_EPOCH) {
            Ok(duration) => StatTime {
                tv_sec: duration.as_secs() as i64,
                tv_nsec: duration.subsec_nanos(),
            },
            Err(error) => {
                let duration = error.duration();
                let nanos: u32 = duration.subsec_nanos();
                if nanos == 0 {
                    StatTime {
                        tv_sec: -(duration.as_secs() as i64),
                        tv_nsec: 0,
                    }
                } else {
                    StatTime {
                        tv_sec: -(duration.as_secs() as i64) - 1,
                        tv_nsec: 1_000_000_000 - nanos,
                    }
                }
            },
        }
    };
    let modified: StatTime = time(meta.modified());
    StatTimesResponse {
        atim: time(meta.accessed()),
        mtim: modified,
        ctim: modified,
    }
}

/// Reports a `st_mode`-style value for an `lstat` response.
///
/// On Unix, the host kernel already supplies a `st_mode` that includes both the
/// permission bits and the type bits. On Windows, the Rust standard library exposes a
/// permission *boolean* (read-only) and no file-type bits, so a synthetic value is
/// built from POSIX-style constants. The guest must treat the value as informational
/// — the authoritative file kind is the separate [`LstatResponse::kind`] field.
fn metadata_mode(meta: &fs::Metadata, kind: u8) -> u32 {
    #[cfg(unix)]
    {
        let _ = kind;
        meta.permissions().mode()
    }
    #[cfg(not(unix))]
    {
        // POSIX file-type constants. Defined locally to avoid pulling sysapi into this
        // host-side crate just for two integer literals.
        const S_IFREG: u32 = 0o100_000;
        const S_IFDIR: u32 = 0o040_000;
        const S_IFLNK: u32 = 0o120_000;
        const PERM_RW: u32 = 0o666;
        const PERM_RO: u32 = 0o444;
        const PERM_DIR: u32 = 0o755;
        let type_bits: u32 = match kind {
            file_kind::SYMLINK => S_IFLNK,
            file_kind::DIRECTORY => S_IFDIR,
            file_kind::REGULAR => S_IFREG,
            _ => 0,
        };
        let perm_bits: u32 = if kind == file_kind::DIRECTORY {
            PERM_DIR
        } else if meta.permissions().readonly() {
            PERM_RO
        } else {
            PERM_RW
        };
        type_bits | perm_bits
    }
}

//==================================================================================================
// Multi-part Message Assembler
//==================================================================================================

/// Maximum buffer size for any valid long request.
const MAX_LONG_BUFFER_SIZE: usize = long_msg::MAX_LONG_MESSAGE_SIZE;

/// Maximum allowed value of `total_parts` for a long request.
///
/// Senders compute `total_parts` with `div_ceil(buffer.len(), PAYLOAD_SIZE)`, so the
/// theoretical bound is `ceil(MAX_LONG_BUFFER_SIZE / PAYLOAD_SIZE)`. Rejecting on
/// `total_parts * PAYLOAD_SIZE > MAX_LONG_BUFFER_SIZE` would spuriously refuse valid
/// maximum-sized requests whose final part is only partially filled. Per-part overflow
/// is enforced separately while appending payload bytes (see [`HostFsAssembler::add_part`]).
const MAX_TOTAL_PARTS: u16 =
    MAX_LONG_BUFFER_SIZE.div_ceil(SystemCallMessagePart::PAYLOAD_SIZE) as u16;

/// Result of attempting to add a part to the assembler.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AssemblyStatus {
    /// More parts are needed to complete the request.
    NeedMore,
    /// All parts received — the request is ready for dispatch.
    Complete,
    /// A new request started before the current request was complete.
    Interrupted,
    /// A fatal assembly error occurred (e.g., out-of-order parts, buffer overflow).
    ///
    /// On error, the assembler state (recorded header and buffered bytes) is
    /// *preserved*, not reset. This lets the caller recover the in-flight
    /// `op_id` (from the first 4 bytes of part 0, when available) and the
    /// recorded header to build a well-formed error response. The caller must
    /// explicitly drain the assembler afterwards via
    /// [`HostFsAssembler::take_assembled`] (or [`HostFsAssembler::reset`]).
    Error,
}

/// Assembles multi-part hostfs IKC request messages.
///
/// Since vfsd sends all parts of a request sequentially before starting another
/// multi-part operation (single-threaded event loop on guest side), we only need
/// to track a single in-flight multi-part request at a time.
struct HostFsAssembler {
    /// Header of the request currently being assembled (recorded from the first part).
    header: Option<SystemCallMessageKind>,
    /// Request identifier recorded from the first part.
    request_id: Option<OperationId>,
    /// Total number of parts expected.
    total_parts: u16,
    /// Number of parts received so far.
    parts_received: u16,
    /// Expected part_number for the next part (sequential ordering).
    next_part_number: u16,
    /// Accumulated payload bytes.
    buffer: Vec<u8>,
}

impl HostFsAssembler {
    fn new() -> Self {
        Self {
            header: None,
            request_id: None,
            total_parts: 0,
            parts_received: 0,
            next_part_number: 0,
            buffer: Vec::new(),
        }
    }

    /// Returns the header recorded from the first part of the current request.
    ///
    /// This is used for dispatch after assembly is complete so that a malformed
    /// stream with inconsistent headers does not cause a wrong-format deserialization.
    fn recorded_header(&self) -> SystemCallMessageKind {
        self.header
            .unwrap_or(SystemCallMessageKind::HostFsOpenRequestPart)
    }

    /// Returns the request identifier recorded from the first part.
    fn recorded_request_id(&self) -> OperationId {
        self.request_id.unwrap_or(OperationId::INVALID)
    }

    /// Returns whether the assembler holds the first parts of a request.
    fn is_assembling(&self) -> bool {
        self.header.is_some()
    }

    /// Adds a part to the assembler.
    ///
    /// Returns [`AssemblyStatus::Complete`] if all parts have been received.
    /// Returns [`AssemblyStatus::NeedMore`] if more parts are needed.
    /// Returns [`AssemblyStatus::Error`] on a fatal assembly error. On error, the
    /// assembler's recorded header and buffered bytes are preserved so the caller
    /// can recover the in-flight `op_id` (from the first 4 bytes of part 0) and the
    /// recorded header in order to build a well-formed error response. The caller
    /// is responsible for clearing the assembler state afterwards via
    /// [`HostFsAssembler::take_assembled`].
    ///
    /// Validates that:
    /// - `total_parts` is non-zero.
    /// - The resulting buffer would not exceed `MAX_LONG_BUFFER_SIZE`.
    /// - The header matches the in-flight request.
    /// - `part_number` matches the expected sequential order.
    /// - `total_parts` is consistent across all parts in a stream.
    fn add_part(
        &mut self,
        header: SystemCallMessageKind,
        request_id: OperationId,
        part: SystemCallMessagePart,
    ) -> AssemblyStatus {
        let total: u16 = part.total_parts;
        let number: u16 = part.part_number;
        let size: u8 = part.payload_size;

        // Reject requests with zero total_parts.
        if total == 0 {
            log::error!("hostfsd: assembler received part with total_parts=0, dropping");
            return AssemblyStatus::Error;
        }

        // Cap total_parts to prevent excessive allocations. Use the ceiling-based bound
        // so that valid maximum-sized requests (whose last part may be partially filled)
        // are not spuriously rejected. Per-part overflow is enforced below while
        // appending payload bytes.
        if total > MAX_TOTAL_PARTS {
            log::error!(
                "hostfsd: assembler total_parts={} exceeds maximum {}, dropping",
                total,
                MAX_TOTAL_PARTS
            );
            return AssemblyStatus::Error;
        }

        // A stray `part_number == 0` arriving mid-stream means a new request has
        // started before the in-flight one completed. vfsd's single-threaded,
        // sequential send loop makes this unexpected, but if it ever happens we
        // must not silently discard the in-flight bytes: doing so would orphan the
        // previous op_id on vfsd's pending-op table. Instead, surface an interruption so
        // the caller can recover the in-flight op_id from the buffered bytes, emit a
        // well-formed error response, and replay the new part after resetting the assembler.
        if self.header.is_some() && number == 0 && self.parts_received < self.total_parts {
            log::error!(
                "hostfsd: assembler received new part_number=0 ({:?}) while {}/{} parts of {:?} \
                 were still in flight; failing in-flight request",
                header,
                self.parts_received,
                self.total_parts,
                self.header,
            );
            return AssemblyStatus::Interrupted;
        }

        // Check if this is the first part of a new request.
        if self.header.is_none() {
            self.header = Some(header);
            self.request_id = Some(request_id);
            self.total_parts = total;
            self.parts_received = 0;
            self.next_part_number = 0;
            self.buffer.clear();
            self.buffer.reserve(
                MAX_LONG_BUFFER_SIZE.min(total as usize * SystemCallMessagePart::PAYLOAD_SIZE),
            );
        } else if self.header != Some(header) {
            // Header mismatch: the stream is malformed. Preserve buffered bytes and
            // the recorded header so the caller can echo the original op_id.
            log::error!(
                "hostfsd: assembler header mismatch (expected {:?}, got {:?})",
                self.header,
                header
            );
            return AssemblyStatus::Error;
        }

        if self.request_id != Some(request_id) {
            log::error!(
                "hostfsd: assembler request identifier mismatch (expected {:?}, got {:?})",
                self.request_id,
                request_id
            );
            return AssemblyStatus::Error;
        }

        // Validate that total_parts is consistent with the first part's value.
        if total != self.total_parts {
            log::error!(
                "hostfsd: assembler total_parts mismatch (expected {}, got {})",
                self.total_parts,
                total
            );
            return AssemblyStatus::Error;
        }

        // Validate sequential part_number ordering.
        if number != self.next_part_number {
            log::error!(
                "hostfsd: assembler part_number out of order (expected {}, got {})",
                self.next_part_number,
                number
            );
            return AssemblyStatus::Error;
        }

        // Append the payload bytes, enforcing the cumulative buffer cap so a stream
        // whose advertised `total_parts` is within bounds but whose declared payload
        // sizes overflow `MAX_LONG_BUFFER_SIZE` is rejected.
        let payload_len: usize = (size as usize).min(SystemCallMessagePart::PAYLOAD_SIZE);
        if self.buffer.len().saturating_add(payload_len) > MAX_LONG_BUFFER_SIZE {
            log::error!(
                "hostfsd: assembler buffer would exceed max size {} (have {}, +{}), dropping",
                MAX_LONG_BUFFER_SIZE,
                self.buffer.len(),
                payload_len,
            );
            return AssemblyStatus::Error;
        }
        self.buffer.extend_from_slice(&part.payload[..payload_len]);
        self.parts_received += 1;
        self.next_part_number += 1;

        if self.parts_received >= self.total_parts {
            AssemblyStatus::Complete
        } else {
            AssemblyStatus::NeedMore
        }
    }

    /// Takes the assembled bytes, resetting the assembler for the next request.
    ///
    /// The caller should read `recorded_header()` before calling this method,
    /// as it resets the recorded header.
    fn take_assembled(&mut self) -> Vec<u8> {
        let buf = std::mem::take(&mut self.buffer);
        self.reset();
        buf
    }

    /// Resets the assembler state.
    fn reset(&mut self) {
        self.header = None;
        self.request_id = None;
        self.total_parts = 0;
        self.parts_received = 0;
        self.next_part_number = 0;
        self.buffer.clear();
    }
}

#[cfg(test)]
mod tests;
