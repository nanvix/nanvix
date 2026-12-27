// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Configuration
//==================================================================================================

#![deny(clippy::all)]
#![cfg_attr(not(feature = "std"), no_std)]
#![cfg_attr(test, feature(variant_count))] // Unit tests require this.

//==================================================================================================
// Modules
//==================================================================================================

#[cfg(not(feature = "rustc-dep-of-std"))]
extern crate alloc;

#[cfg(any(feature = "syscall", feature = "rustc-dep-of-std"))]
extern crate syslog;

#[cfg(any(feature = "rustc-dep-of-std", feature = "staticlib"))]
#[allow(unused_extern_crates)]
extern crate libc_stdlib;

#[cfg(feature = "rustc-dep-of-std")]
#[allow(unused_extern_crates)]
extern crate nvx;

#[cfg(feature = "rustc-dep-of-std")]
pub use ::syslog;

#[cfg(feature = "rustc-dep-of-std")]
pub use ::sysapi;

#[cfg(feature = "rustc-dep-of-std")]
pub use ::sys::error;

#[cfg(feature = "rustc-dep-of-std")]
pub use ::sysalloc;

pub mod errno;

/// POSIX asynchronous I/O.
pub mod aio;

/// Definitions for internet operations.
pub mod arpa;

/// Format of directory entries
pub mod dirent;

/// Dynamic linking.
pub mod dlfcn;

/// Time types.
pub mod time;

/// Virtual environments.
pub mod venv;

/// File control operations.
pub mod fcntl;

/// Messages.
pub mod message;

/// POSIX message queues.
pub mod mqueue;

/// Internet protocols for network stack.
pub mod netinet;

/// Posix threads.
pub mod pthread;

/// Standard symbolic constants and types.
pub mod unistd;

/// Execution scheduling.
pub mod sched;

/// Session-control protocol of the resident exec supervisor.
pub mod session;

/// Named semaphores.
pub mod semaphore;

/// POSIX shared-memory objects.
pub mod shm;

/// Signals.
pub mod signal;

/// System-specific headers.
pub mod sys;

/// Definitions for I/O polling.
pub mod poll;

/// Standard library functions.
pub mod stdlib;

/// Client-side path utilities (tilde expansion).
#[cfg(feature = "syscall")]
pub(crate) mod path;

/// Descriptor backend classification.
#[cfg(any(feature = "syscall", test))]
mod fd_route;

/// Client-side file-descriptor resolution cache.
#[cfg(feature = "syscall")]
pub(crate) mod fdtable;

/// Backend selection for resolved `close()` requests.
#[cfg(feature = "syscall")]
pub(crate) mod close_route;

/// Correlated IPC request helpers.
#[cfg(feature = "syscall")]
pub(crate) mod rpc;

/// Gates that let `fork()` take some of the locks of the library ahead of the other threads.
#[cfg(feature = "syscall")]
pub(crate) mod fork_gate;

/// Handlers that keep the process-wide locks of the library consistent across `fork()`. The order
/// in which they run, and the table of `pthread_atfork()`, issue no kernel calls, so they are
/// host-testable.
#[cfg(any(feature = "syscall", test))]
pub(crate) mod fork_handlers;

// Safe wrappers.
#[cfg(feature = "syscall")]
pub mod safe;

//==================================================================================================
// Imports
//==================================================================================================

pub use ::config::fds::SOCKET_FD_BASE;
use ::core::{
    convert::TryFrom,
    mem,
};
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    ipc::{
        Message,
        RequestIdentifier,
        REQUEST_IDENTIFIER_OFFSET,
        REQUEST_IDENTIFIER_PREFIX_SIZE,
    },
    pm::ProcessIdentifier,
};

//==================================================================================================
// Boot-Order Invariants
//==================================================================================================

// Boot-order invariant for the init/root process identifier.
//
// The kernel spawns the guest daemon set (`procd`, `memd`, `vfsd`) on a contiguous pid block
// immediately after the kernel process, then assigns the init/root workload the pid that follows
// the daemon set. The VFS derives the root identity from `ProcessIdentifier::INIT` on that basis,
// so pin the layout with a compile-time check: a daemon renumbering, or a change to the guest
// daemon set, becomes a build error instead of silently re-pointing the root at the wrong process.
//
// This lives in `syscall` because the fixed three-daemon layout pinned below is part of the system
// call interface's boot contract.
mod boot_order_invariants {
    use ::sys::pm::ProcessIdentifier;

    ::static_assert::assert_eq!(ProcessIdentifier::PROCD_RAW == ProcessIdentifier::KERNEL_RAW + 1);
    ::static_assert::assert_eq!(ProcessIdentifier::MEMD_RAW == ProcessIdentifier::PROCD_RAW + 1);
    ::static_assert::assert_eq!(ProcessIdentifier::VFSD_RAW == ProcessIdentifier::MEMD_RAW + 1);
    ::static_assert::assert_eq!(ProcessIdentifier::INIT_RAW == ProcessIdentifier::VFSD_RAW + 1);
    // The init workload follows the *entire* guest daemon set, so the number of guest daemon names
    // must equal the number of guest daemon pids reserved above. Adding a daemon to
    // `GUEST_DAEMON_NAMES` without reserving a pid here (or vice versa) is a compile error.
    ::static_assert::assert_eq!(
        ::config::daemons::GUEST_DAEMON_NAMES.len()
            == [
                ProcessIdentifier::PROCD_RAW,
                ProcessIdentifier::MEMD_RAW,
                ProcessIdentifier::VFSD_RAW,
            ]
            .len()
    );
}

//==================================================================================================
// Structures
//==================================================================================================

/// Identifies the operation carried by a system call message.
///
/// The discriminant of each variant is the on-the-wire identifier of its operation: it is encoded
/// in the [`SystemCallMessageHeader`] of every [`SystemCallMessage`] and decoded back through
/// `TryFrom<u16>`. Every variant therefore has an explicit value, so that wire values do not depend
/// on the order in which variants are declared. Assigned values must never change or be reused: new
/// variants take the value that follows the highest one in the enum, and retired operations keep
/// their variant to reserve its value, as `TimesRequest` and `TimesResponse` do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u16)]
pub enum SystemCallMessageKind {
    OpenAtRequestPart = 0,
    OpenAtResponse = 1,
    UnlinkAtRequestPart = 2,
    UnlinkAtResponse = 3,
    CloseRequest = 4,
    CloseResponse = 5,
    RenameAtRequestPart = 6,
    RenameAtResponse = 7,
    FileStatAtRequestPart = 8,
    FileStatAtResponsePart = 9,
    FileDataSyncRequest = 10,
    FileDataSyncResponse = 11,
    FileSyncRequest = 12,
    FileSyncResponse = 13,
    SeekRequest = 14,
    SeekResponse = 15,
    FileSpaceControlRequest = 16,
    FileSpaceControlResponse = 17,
    FileTruncateRequest = 18,
    FileTruncateResponse = 19,
    FileAdvisoryInformationRequest = 20,
    FileAdvisoryInformationResponse = 21,
    FileStatRequest = 22,
    FileStatResponse = 23,
    WriteRequest = 24,
    WriteResponse = 25,
    ReadRequest = 26,
    ReadResponse = 27,
    PartialWriteRequest = 28,
    PartialWriteResponse = 29,
    PartialReadRequest = 30,
    PartialReadResponse = 31,
    SymbolicLinkAtRequestPart = 32,
    SymbolicLinkAtResponse = 33,
    LinkAtRequestPart = 34,
    LinkAtResponse = 35,
    ReadLinkAtRequestPart = 36,
    ReadLinkAtResponsePart = 37,
    MakeDirectoryAtRequestPart = 38,
    MakeDirectoryAtResponse = 39,
    UpdateFileAccessTimeAtRequestPart = 40,
    UpdateFileAccessTimeAtResponse = 41,
    UpdateFileAccessTimeRequest = 42,
    UpdateFileAccessTimeResponse = 43,
    FileControlRequest = 44,
    FileControlResponse = 45,
    CreateSocketRequest = 46,
    CreateSocketResponse = 47,
    BindSocketRequest = 48,
    BindSocketResponse = 49,
    ListenSocketRequest = 50,
    ListenSocketResponse = 51,
    AcceptSocketRequest = 52,
    AcceptSocketResponse = 53,
    ShutdownSocketRequest = 54,
    ShutdownSocketResponse = 55,
    ReceiveSocketRequest = 56,
    ReceiveSocketResponse = 57,
    SendSocketRequest = 58,
    SendSocketResponse = 59,
    // Reserved legacy slots. The old 40-byte times response no longer fits in the correlated
    // syscall payload; keep these variants so that their wire values are never reused.
    TimesRequest = 60,
    TimesResponse = 61,
    FileChownAtRequestPart = 62,
    FileChownAtResponse = 63,
    FileChownRequest = 64,
    FileChownResponse = 65,
    FileChmodAtRequestPart = 66,
    FileChmodAtResponse = 67,
    FileChmodRequest = 68,
    FileChmodResponse = 69,
    ConnectSocketRequest = 70,
    ConnectSocketResponse = 71,
    CreateSocketPairRequest = 72,
    CreateSocketPairResponse = 73,
    GetPeerNameRequest = 74,
    GetPeerNameResponse = 75,
    GetSockNameRequest = 76,
    GetSockNameResponse = 77,
    PipeRequest = 78,
    PipeResponse = 79,
    GetCurrentWorkingDirectoryRequest = 80,
    GetCurrentWorkingDirectoryResponse = 81,
    GetCurrentWorkingDirectoryResponsePart = 82,
    GetDirectoryEntriesRequest = 83,
    GetDirectoryEntriesResponse = 84,
    GetDirectoryEntriesResponsePart = 85,
    FileChdirRequest = 86,
    FileChdirResponse = 87,
    ChangeDirectoryRequestPart = 88,
    ChangeDirectoryResponse = 89,
    FileAccessAtRequestPart = 90,
    FileAccessAtResponse = 91,
    GetIdsRequest = 92,
    GetIdsResponse = 93,
    PollRequestPart = 94,
    PollResponsePart = 95,
    SelectRequest = 96,
    SelectResponse = 97,
    HostFsOpenRequest = 98,
    HostFsOpenResponse = 99,
    HostFsCloseRequest = 100,
    HostFsCloseResponse = 101,
    HostFsReadRequest = 102,
    HostFsReadResponse = 103,
    HostFsWriteRequest = 104,
    HostFsWriteResponse = 105,
    HostFsStatRequest = 106,
    HostFsStatResponse = 107,
    HostFsReadDirRequest = 108,
    HostFsReadDirResponse = 109,
    HostFsMkdirRequest = 110,
    HostFsMkdirResponse = 111,
    HostFsRmdirRequest = 112,
    HostFsRmdirResponse = 113,
    HostFsUnlinkRequest = 114,
    HostFsUnlinkResponse = 115,
    HostFsRenameRequest = 116,
    HostFsRenameResponse = 117,
    HostFsLseekRequest = 118,
    HostFsLseekResponse = 119,
    HostFsTruncateRequest = 120,
    HostFsTruncateResponse = 121,
    HostFsFlushRequest = 122,
    HostFsFlushResponse = 123,
    HostFsOpenRequestPart = 124,
    HostFsRenameRequestPart = 125,
    HostFsUnlinkRequestPart = 126,
    HostFsMkdirRequestPart = 127,
    HostFsRmdirRequestPart = 128,
    HostFsSymlinkRequestPart = 129,
    HostFsSymlinkResponse = 130,
    HostFsReadlinkRequest = 131,
    HostFsReadlinkRequestPart = 132,
    HostFsReadlinkResponse = 133,
    HostFsReadlinkResponsePart = 134,
    HostFsLstatRequest = 135,
    HostFsLstatRequestPart = 136,
    HostFsLstatResponse = 137,
    HostFsPathStatRequest = 138,
    HostFsPathStatRequestPart = 139,
    HostFsPathStatResponse = 140,
    HostMountRequestPart = 141,
    HostMountResponse = 142,
    HostUmountRequestPart = 143,
    HostUmountResponse = 144,
    HostFsReadDirResponsePart = 145,
    ResolveFdRequest = 146,
    ResolveFdResponse = 147,
    Dup2Request = 148,
    Dup2Response = 149,
    RegisterSocketRequest = 150,
    RegisterSocketResponse = 151,
    TtyControlRequest = 152,
    TtyControlResponse = 153,
    // Multi-part variant of `SelectRequest`. `select()` is the lone fixed syscall message whose
    // wire layout exceeds the single-message payload once a client-id trailer is reserved, so its
    // request is transported as a `*Part` stream (see `SelectRequest`).
    SelectRequestPart = 154,
    // Datagram socket I/O carrying an explicit peer address (`sendto()`/`recvfrom()`).
    SendToSocketRequest = 155,
    SendToSocketResponse = 156,
    ReceiveFromSocketRequest = 157,
    ReceiveFromSocketResponse = 158,
    FileCreationMaskRequest = 159,
    FileCreationMaskResponse = 160,
    PollSocketRequest = 161,
    PollSocketResponse = 162,
    PollInputRequest = 163,
    ConsoleInputAvailable = 164,
    ConsoleInputSubscribe = 165,
    ConsoleReadCancelRequest = 166,
    ConsoleReadCancelResponse = 167,
    PollInputResponse = 168,
    ConsoleReadRetry = 169,
    PipeOpCancelRequest = 170,
    PipeOpCancelResponse = 171,
    PipeReadRetry = 172,
    /// Timestamp continuation for successful hostfs stat operations.
    HostFsStatTimesResponse = 173,
    /// Descriptor-based hostfs ownership request.
    HostFsChownRequest = 174,
    /// Multi-part path-based hostfs ownership request.
    HostFsChownAtRequestPart = 175,
    /// Hostfs ownership response.
    HostFsChownResponse = 176,
    /// Descriptor-based hostfs timestamp update.
    HostFsUpdateTimesRequest = 177,
    HostFsUpdateTimesResponse = 178,
    /// Path-based hostfs timestamp update.
    HostFsUpdateTimesAtRequestPart = 179,
    HostFsUpdateTimesAtResponse = 180,
    /// Multi-part hard-link request for hostfs.
    HostFsLinkRequestPart = 181,
    /// Hard-link response from hostfs.
    HostFsLinkResponse = 182,
    HostFsChmodRequestPart = 183,
    HostFsChmodResponse = 184,
    HostFsFchmodRequest = 185,
    HostFsFchmodResponse = 186,
    HostFsAccessRequestPart = 187,
    HostFsAccessResponse = 188,
    /// Internal VFSD request to retry a completed HostFS read delivery.
    HostFsReadRetry = 189,
    /// Descriptor-based file-system statistics request (`fstatvfs()`).
    FileSystemStatRequest = 190,
    /// Multi-part path-based file-system statistics request (`statvfs()`).
    FileSystemStatAtRequestPart = 191,
    /// Multi-part file-system statistics response.
    FileSystemStatResponsePart = 192,
    /// Descriptor-based hostfs file-system statistics request.
    HostFsStatVfsRequest = 193,
    /// Multi-part path-based hostfs file-system statistics request.
    HostFsStatVfsRequestPart = 194,
    /// Hostfs file-system statistics response: status, fragment size, and block counts.
    HostFsStatVfsResponse = 195,
    /// File-node continuation of a successful hostfs file-system statistics response.
    HostFsStatVfsFilesResponse = 196,
    /// Multi-part request of `sem_open()`.
    SemaphoreOpenRequestPart = 197,
    SemaphoreOpenResponse = 198,
    SemaphoreCloseRequest = 199,
    SemaphoreCloseResponse = 200,
    /// Multi-part request of `sem_unlink()`.
    SemaphoreUnlinkRequestPart = 201,
    SemaphoreUnlinkResponse = 202,
    SemaphorePostRequest = 203,
    SemaphorePostResponse = 204,
    /// Request of `sem_wait()`, which vfsd answers once the caller acquires the semaphore.
    SemaphoreWaitRequest = 205,
    SemaphoreWaitResponse = 206,
    SemaphoreTryWaitRequest = 207,
    SemaphoreTryWaitResponse = 208,
    SemaphoreGetValueRequest = 209,
    SemaphoreGetValueResponse = 210,
    /// Request to cancel a `SemaphoreWaitRequest` that a signal or a timeout interrupted.
    SemaphoreWaitCancelRequest = 211,
    SemaphoreWaitCancelResponse = 212,
    /// Request to cancel a networkd call that a signal interrupted.
    SocketCancelRequest = 213,
    SocketCancelResponse = 214,
    /// Request to get or set an option of a socket (`getsockopt()` and `setsockopt()`).
    SocketOptionRequest = 215,
    SocketOptionResponse = 216,
    /// Multi-part request of `mq_open()`.
    MessageQueueOpenRequestPart = 217,
    MessageQueueOpenResponse = 218,
    MessageQueueCloseRequest = 219,
    MessageQueueCloseResponse = 220,
    /// Multi-part request of `mq_unlink()`.
    MessageQueueUnlinkRequestPart = 221,
    MessageQueueUnlinkResponse = 222,
    /// Request of `mq_send()`, whose message follows in a bulk transfer.
    MessageQueueSendRequest = 223,
    MessageQueueSendResponse = 224,
    /// Request of `mq_receive()`, which vfsd answers with a bulk transfer of the message.
    MessageQueueReceiveRequest = 225,
    MessageQueueReceiveResponse = 226,
    MessageQueueGetAttrRequest = 227,
    MessageQueueGetAttrResponse = 228,
    MessageQueueSetAttrRequest = 229,
    MessageQueueSetAttrResponse = 230,
    /// Request to cancel a send or a receive that a signal or a timeout interrupted.
    MessageQueueCancelRequest = 231,
    MessageQueueCancelResponse = 232,
    /// Internal VFSD request to retry the delivery of messages to waiting receivers.
    MessageQueueRetry = 233,
    /// Request that gets, and may first set, the limits of the caller on a resource.
    ResourceLimitRequest = 234,
    ResourceLimitResponse = 235,
    /// Request of `flock()`, which vfsd answers once it completes if it may wait for its lock.
    FileLockRequest = 236,
    FileLockResponse = 237,
    /// Request to cancel a `FileLockRequest` that a signal interrupted.
    FileLockCancelRequest = 238,
    FileLockCancelResponse = 239,
    /// Request of a record lock command of `fcntl()`, which vfsd answers once it completes if it
    /// may wait for its lock.
    RecordLockRequest = 240,
    RecordLockResponse = 241,
    /// Request to cancel a `RecordLockRequest` that a signal interrupted.
    RecordLockCancelRequest = 242,
    RecordLockCancelResponse = 243,
    /// Messages of the session-control protocol of the exec supervisor (see [`session`]).
    SessionExecRequestPart = 244,
    SessionCancelRequest = 245,
    SessionShutdownRequest = 246,
    SessionReady = 247,
    SessionStarted = 248,
    SessionExited = 249,
    SessionFailed = 250,
    SessionBusy = 251,
    /// Host notification of the mode of the console (see `poll::input_message::ConsoleMode`).
    ConsoleMode = 252,
    /// Multi-part request of `shm_open()`.
    SharedMemoryOpenRequestPart = 253,
    SharedMemoryOpenResponse = 254,
    /// Multi-part request of `shm_unlink()`.
    SharedMemoryUnlinkRequestPart = 255,
    SharedMemoryUnlinkResponse = 256,
    /// Request of `mmap()` for the memory object of a shared-memory descriptor.
    SharedMemoryMapRequest = 257,
    SharedMemoryMapResponse = 258,
    /// Request for the path of a hostfs directory descriptor from the hostfs mount point, which
    /// `fchdir()` makes the working directory. Hostfsd answers it as a `readlink()` request.
    HostFsDirectoryPathRequest = 259,
}
// Manual TryFrom<u16> implementation for SystemCallMessageKind.
impl TryFrom<u16> for SystemCallMessageKind {
    type Error = ();

    fn try_from(value: u16) -> Result<Self, Self::Error> {
        use SystemCallMessageKind::*;
        // Match against the enum discriminants themselves so the wire values have a single source
        // of truth and are not duplicated as literals here.
        match value {
            x if x == OpenAtRequestPart as u16 => Ok(OpenAtRequestPart),
            x if x == OpenAtResponse as u16 => Ok(OpenAtResponse),
            x if x == UnlinkAtRequestPart as u16 => Ok(UnlinkAtRequestPart),
            x if x == UnlinkAtResponse as u16 => Ok(UnlinkAtResponse),
            x if x == CloseRequest as u16 => Ok(CloseRequest),
            x if x == CloseResponse as u16 => Ok(CloseResponse),
            x if x == RenameAtRequestPart as u16 => Ok(RenameAtRequestPart),
            x if x == RenameAtResponse as u16 => Ok(RenameAtResponse),
            x if x == FileStatAtRequestPart as u16 => Ok(FileStatAtRequestPart),
            x if x == FileStatAtResponsePart as u16 => Ok(FileStatAtResponsePart),
            x if x == FileDataSyncRequest as u16 => Ok(FileDataSyncRequest),
            x if x == FileDataSyncResponse as u16 => Ok(FileDataSyncResponse),
            x if x == FileSyncRequest as u16 => Ok(FileSyncRequest),
            x if x == FileSyncResponse as u16 => Ok(FileSyncResponse),
            x if x == SeekRequest as u16 => Ok(SeekRequest),
            x if x == SeekResponse as u16 => Ok(SeekResponse),
            x if x == FileSpaceControlRequest as u16 => Ok(FileSpaceControlRequest),
            x if x == FileSpaceControlResponse as u16 => Ok(FileSpaceControlResponse),
            x if x == FileTruncateRequest as u16 => Ok(FileTruncateRequest),
            x if x == FileTruncateResponse as u16 => Ok(FileTruncateResponse),
            x if x == FileAdvisoryInformationRequest as u16 => Ok(FileAdvisoryInformationRequest),
            x if x == FileAdvisoryInformationResponse as u16 => Ok(FileAdvisoryInformationResponse),
            x if x == FileStatRequest as u16 => Ok(FileStatRequest),
            x if x == FileStatResponse as u16 => Ok(FileStatResponse),
            x if x == WriteRequest as u16 => Ok(WriteRequest),
            x if x == WriteResponse as u16 => Ok(WriteResponse),
            x if x == ReadRequest as u16 => Ok(ReadRequest),
            x if x == ReadResponse as u16 => Ok(ReadResponse),
            x if x == PartialWriteRequest as u16 => Ok(PartialWriteRequest),
            x if x == PartialWriteResponse as u16 => Ok(PartialWriteResponse),
            x if x == PartialReadRequest as u16 => Ok(PartialReadRequest),
            x if x == PartialReadResponse as u16 => Ok(PartialReadResponse),
            x if x == SymbolicLinkAtRequestPart as u16 => Ok(SymbolicLinkAtRequestPart),
            x if x == SymbolicLinkAtResponse as u16 => Ok(SymbolicLinkAtResponse),
            x if x == LinkAtRequestPart as u16 => Ok(LinkAtRequestPart),
            x if x == LinkAtResponse as u16 => Ok(LinkAtResponse),
            x if x == ReadLinkAtRequestPart as u16 => Ok(ReadLinkAtRequestPart),
            x if x == ReadLinkAtResponsePart as u16 => Ok(ReadLinkAtResponsePart),
            x if x == MakeDirectoryAtRequestPart as u16 => Ok(MakeDirectoryAtRequestPart),
            x if x == MakeDirectoryAtResponse as u16 => Ok(MakeDirectoryAtResponse),
            x if x == UpdateFileAccessTimeAtRequestPart as u16 => {
                Ok(UpdateFileAccessTimeAtRequestPart)
            },
            x if x == UpdateFileAccessTimeAtResponse as u16 => Ok(UpdateFileAccessTimeAtResponse),
            x if x == UpdateFileAccessTimeRequest as u16 => Ok(UpdateFileAccessTimeRequest),
            x if x == UpdateFileAccessTimeResponse as u16 => Ok(UpdateFileAccessTimeResponse),
            x if x == FileControlRequest as u16 => Ok(FileControlRequest),
            x if x == FileControlResponse as u16 => Ok(FileControlResponse),
            x if x == CreateSocketRequest as u16 => Ok(CreateSocketRequest),
            x if x == CreateSocketResponse as u16 => Ok(CreateSocketResponse),
            x if x == BindSocketRequest as u16 => Ok(BindSocketRequest),
            x if x == BindSocketResponse as u16 => Ok(BindSocketResponse),
            x if x == ListenSocketRequest as u16 => Ok(ListenSocketRequest),
            x if x == ListenSocketResponse as u16 => Ok(ListenSocketResponse),
            x if x == AcceptSocketRequest as u16 => Ok(AcceptSocketRequest),
            x if x == AcceptSocketResponse as u16 => Ok(AcceptSocketResponse),
            x if x == ShutdownSocketRequest as u16 => Ok(ShutdownSocketRequest),
            x if x == ShutdownSocketResponse as u16 => Ok(ShutdownSocketResponse),
            x if x == ReceiveSocketRequest as u16 => Ok(ReceiveSocketRequest),
            x if x == ReceiveSocketResponse as u16 => Ok(ReceiveSocketResponse),
            x if x == SendSocketRequest as u16 => Ok(SendSocketRequest),
            x if x == SendSocketResponse as u16 => Ok(SendSocketResponse),
            x if x == TimesRequest as u16 => Ok(TimesRequest),
            x if x == TimesResponse as u16 => Ok(TimesResponse),
            x if x == FileChownAtRequestPart as u16 => Ok(FileChownAtRequestPart),
            x if x == FileChownAtResponse as u16 => Ok(FileChownAtResponse),
            x if x == FileChownRequest as u16 => Ok(FileChownRequest),
            x if x == FileChownResponse as u16 => Ok(FileChownResponse),
            x if x == FileChmodAtRequestPart as u16 => Ok(FileChmodAtRequestPart),
            x if x == FileChmodAtResponse as u16 => Ok(FileChmodAtResponse),
            x if x == FileChmodRequest as u16 => Ok(FileChmodRequest),
            x if x == FileChmodResponse as u16 => Ok(FileChmodResponse),
            x if x == ConnectSocketRequest as u16 => Ok(ConnectSocketRequest),
            x if x == ConnectSocketResponse as u16 => Ok(ConnectSocketResponse),
            x if x == CreateSocketPairRequest as u16 => Ok(CreateSocketPairRequest),
            x if x == CreateSocketPairResponse as u16 => Ok(CreateSocketPairResponse),
            x if x == GetPeerNameRequest as u16 => Ok(GetPeerNameRequest),
            x if x == GetPeerNameResponse as u16 => Ok(GetPeerNameResponse),
            x if x == GetSockNameRequest as u16 => Ok(GetSockNameRequest),
            x if x == GetSockNameResponse as u16 => Ok(GetSockNameResponse),
            x if x == PipeRequest as u16 => Ok(PipeRequest),
            x if x == PipeResponse as u16 => Ok(PipeResponse),
            x if x == GetCurrentWorkingDirectoryRequest as u16 => {
                Ok(GetCurrentWorkingDirectoryRequest)
            },
            x if x == GetCurrentWorkingDirectoryResponse as u16 => {
                Ok(GetCurrentWorkingDirectoryResponse)
            },
            x if x == GetCurrentWorkingDirectoryResponsePart as u16 => {
                Ok(GetCurrentWorkingDirectoryResponsePart)
            },
            x if x == GetDirectoryEntriesRequest as u16 => Ok(GetDirectoryEntriesRequest),
            x if x == GetDirectoryEntriesResponse as u16 => Ok(GetDirectoryEntriesResponse),
            x if x == GetDirectoryEntriesResponsePart as u16 => Ok(GetDirectoryEntriesResponsePart),
            x if x == FileChdirRequest as u16 => Ok(FileChdirRequest),
            x if x == FileChdirResponse as u16 => Ok(FileChdirResponse),
            x if x == ChangeDirectoryRequestPart as u16 => Ok(ChangeDirectoryRequestPart),
            x if x == ChangeDirectoryResponse as u16 => Ok(ChangeDirectoryResponse),
            x if x == FileAccessAtRequestPart as u16 => Ok(FileAccessAtRequestPart),
            x if x == FileAccessAtResponse as u16 => Ok(FileAccessAtResponse),
            x if x == GetIdsRequest as u16 => Ok(GetIdsRequest),
            x if x == GetIdsResponse as u16 => Ok(GetIdsResponse),
            x if x == PollRequestPart as u16 => Ok(PollRequestPart),
            x if x == PollResponsePart as u16 => Ok(PollResponsePart),
            x if x == SelectRequest as u16 => Ok(SelectRequest),
            x if x == SelectResponse as u16 => Ok(SelectResponse),
            x if x == HostMountRequestPart as u16 => Ok(HostMountRequestPart),
            x if x == HostMountResponse as u16 => Ok(HostMountResponse),
            x if x == HostUmountRequestPart as u16 => Ok(HostUmountRequestPart),
            x if x == HostUmountResponse as u16 => Ok(HostUmountResponse),
            x if x == HostFsOpenRequest as u16 => Ok(HostFsOpenRequest),
            x if x == HostFsOpenResponse as u16 => Ok(HostFsOpenResponse),
            x if x == HostFsCloseRequest as u16 => Ok(HostFsCloseRequest),
            x if x == HostFsCloseResponse as u16 => Ok(HostFsCloseResponse),
            x if x == HostFsReadRequest as u16 => Ok(HostFsReadRequest),
            x if x == HostFsReadResponse as u16 => Ok(HostFsReadResponse),
            x if x == HostFsWriteRequest as u16 => Ok(HostFsWriteRequest),
            x if x == HostFsWriteResponse as u16 => Ok(HostFsWriteResponse),
            x if x == HostFsStatRequest as u16 => Ok(HostFsStatRequest),
            x if x == HostFsStatResponse as u16 => Ok(HostFsStatResponse),
            x if x == HostFsReadDirRequest as u16 => Ok(HostFsReadDirRequest),
            x if x == HostFsReadDirResponse as u16 => Ok(HostFsReadDirResponse),
            x if x == HostFsReadDirResponsePart as u16 => Ok(HostFsReadDirResponsePart),
            x if x == HostFsMkdirRequest as u16 => Ok(HostFsMkdirRequest),
            x if x == HostFsMkdirResponse as u16 => Ok(HostFsMkdirResponse),
            x if x == HostFsRmdirRequest as u16 => Ok(HostFsRmdirRequest),
            x if x == HostFsRmdirResponse as u16 => Ok(HostFsRmdirResponse),
            x if x == HostFsUnlinkRequest as u16 => Ok(HostFsUnlinkRequest),
            x if x == HostFsUnlinkResponse as u16 => Ok(HostFsUnlinkResponse),
            x if x == HostFsRenameRequest as u16 => Ok(HostFsRenameRequest),
            x if x == HostFsRenameResponse as u16 => Ok(HostFsRenameResponse),
            x if x == HostFsLseekRequest as u16 => Ok(HostFsLseekRequest),
            x if x == HostFsLseekResponse as u16 => Ok(HostFsLseekResponse),
            x if x == HostFsTruncateRequest as u16 => Ok(HostFsTruncateRequest),
            x if x == HostFsTruncateResponse as u16 => Ok(HostFsTruncateResponse),
            x if x == HostFsFlushRequest as u16 => Ok(HostFsFlushRequest),
            x if x == HostFsFlushResponse as u16 => Ok(HostFsFlushResponse),
            x if x == HostFsOpenRequestPart as u16 => Ok(HostFsOpenRequestPart),
            x if x == HostFsRenameRequestPart as u16 => Ok(HostFsRenameRequestPart),
            x if x == HostFsUnlinkRequestPart as u16 => Ok(HostFsUnlinkRequestPart),
            x if x == HostFsMkdirRequestPart as u16 => Ok(HostFsMkdirRequestPart),
            x if x == HostFsRmdirRequestPart as u16 => Ok(HostFsRmdirRequestPart),
            x if x == HostFsSymlinkRequestPart as u16 => Ok(HostFsSymlinkRequestPart),
            x if x == HostFsSymlinkResponse as u16 => Ok(HostFsSymlinkResponse),
            x if x == HostFsReadlinkRequest as u16 => Ok(HostFsReadlinkRequest),
            x if x == HostFsReadlinkRequestPart as u16 => Ok(HostFsReadlinkRequestPart),
            x if x == HostFsReadlinkResponse as u16 => Ok(HostFsReadlinkResponse),
            x if x == HostFsReadlinkResponsePart as u16 => Ok(HostFsReadlinkResponsePart),
            x if x == HostFsLstatRequest as u16 => Ok(HostFsLstatRequest),
            x if x == HostFsLstatRequestPart as u16 => Ok(HostFsLstatRequestPart),
            x if x == HostFsLstatResponse as u16 => Ok(HostFsLstatResponse),
            x if x == HostFsPathStatRequest as u16 => Ok(HostFsPathStatRequest),
            x if x == HostFsPathStatRequestPart as u16 => Ok(HostFsPathStatRequestPart),
            x if x == HostFsPathStatResponse as u16 => Ok(HostFsPathStatResponse),
            x if x == ResolveFdRequest as u16 => Ok(ResolveFdRequest),
            x if x == ResolveFdResponse as u16 => Ok(ResolveFdResponse),
            x if x == Dup2Request as u16 => Ok(Dup2Request),
            x if x == Dup2Response as u16 => Ok(Dup2Response),
            x if x == RegisterSocketRequest as u16 => Ok(RegisterSocketRequest),
            x if x == RegisterSocketResponse as u16 => Ok(RegisterSocketResponse),
            x if x == TtyControlRequest as u16 => Ok(TtyControlRequest),
            x if x == TtyControlResponse as u16 => Ok(TtyControlResponse),
            x if x == SelectRequestPart as u16 => Ok(SelectRequestPart),
            x if x == SendToSocketRequest as u16 => Ok(SendToSocketRequest),
            x if x == SendToSocketResponse as u16 => Ok(SendToSocketResponse),
            x if x == ReceiveFromSocketRequest as u16 => Ok(ReceiveFromSocketRequest),
            x if x == ReceiveFromSocketResponse as u16 => Ok(ReceiveFromSocketResponse),
            x if x == FileCreationMaskRequest as u16 => Ok(FileCreationMaskRequest),
            x if x == FileCreationMaskResponse as u16 => Ok(FileCreationMaskResponse),
            x if x == PollSocketRequest as u16 => Ok(PollSocketRequest),
            x if x == PollSocketResponse as u16 => Ok(PollSocketResponse),
            x if x == PollInputRequest as u16 => Ok(PollInputRequest),
            x if x == ConsoleInputAvailable as u16 => Ok(ConsoleInputAvailable),
            x if x == ConsoleInputSubscribe as u16 => Ok(ConsoleInputSubscribe),
            x if x == ConsoleReadCancelRequest as u16 => Ok(ConsoleReadCancelRequest),
            x if x == ConsoleReadCancelResponse as u16 => Ok(ConsoleReadCancelResponse),
            x if x == PollInputResponse as u16 => Ok(PollInputResponse),
            x if x == ConsoleReadRetry as u16 => Ok(ConsoleReadRetry),
            x if x == PipeOpCancelRequest as u16 => Ok(PipeOpCancelRequest),
            x if x == PipeOpCancelResponse as u16 => Ok(PipeOpCancelResponse),
            x if x == PipeReadRetry as u16 => Ok(PipeReadRetry),
            x if x == HostFsStatTimesResponse as u16 => Ok(HostFsStatTimesResponse),
            x if x == HostFsChownRequest as u16 => Ok(HostFsChownRequest),
            x if x == HostFsChownAtRequestPart as u16 => Ok(HostFsChownAtRequestPart),
            x if x == HostFsChownResponse as u16 => Ok(HostFsChownResponse),
            x if x == HostFsUpdateTimesRequest as u16 => Ok(HostFsUpdateTimesRequest),
            x if x == HostFsUpdateTimesResponse as u16 => Ok(HostFsUpdateTimesResponse),
            x if x == HostFsUpdateTimesAtRequestPart as u16 => Ok(HostFsUpdateTimesAtRequestPart),
            x if x == HostFsUpdateTimesAtResponse as u16 => Ok(HostFsUpdateTimesAtResponse),
            x if x == HostFsLinkRequestPart as u16 => Ok(HostFsLinkRequestPart),
            x if x == HostFsLinkResponse as u16 => Ok(HostFsLinkResponse),
            x if x == HostFsChmodRequestPart as u16 => Ok(HostFsChmodRequestPart),
            x if x == HostFsChmodResponse as u16 => Ok(HostFsChmodResponse),
            x if x == HostFsFchmodRequest as u16 => Ok(HostFsFchmodRequest),
            x if x == HostFsFchmodResponse as u16 => Ok(HostFsFchmodResponse),
            x if x == HostFsAccessRequestPart as u16 => Ok(HostFsAccessRequestPart),
            x if x == HostFsAccessResponse as u16 => Ok(HostFsAccessResponse),
            x if x == HostFsReadRetry as u16 => Ok(HostFsReadRetry),
            x if x == FileSystemStatRequest as u16 => Ok(FileSystemStatRequest),
            x if x == FileSystemStatAtRequestPart as u16 => Ok(FileSystemStatAtRequestPart),
            x if x == FileSystemStatResponsePart as u16 => Ok(FileSystemStatResponsePart),
            x if x == HostFsStatVfsRequest as u16 => Ok(HostFsStatVfsRequest),
            x if x == HostFsStatVfsRequestPart as u16 => Ok(HostFsStatVfsRequestPart),
            x if x == HostFsStatVfsResponse as u16 => Ok(HostFsStatVfsResponse),
            x if x == HostFsStatVfsFilesResponse as u16 => Ok(HostFsStatVfsFilesResponse),
            x if x == SemaphoreOpenRequestPart as u16 => Ok(SemaphoreOpenRequestPart),
            x if x == SemaphoreOpenResponse as u16 => Ok(SemaphoreOpenResponse),
            x if x == SemaphoreCloseRequest as u16 => Ok(SemaphoreCloseRequest),
            x if x == SemaphoreCloseResponse as u16 => Ok(SemaphoreCloseResponse),
            x if x == SemaphoreUnlinkRequestPart as u16 => Ok(SemaphoreUnlinkRequestPart),
            x if x == SemaphoreUnlinkResponse as u16 => Ok(SemaphoreUnlinkResponse),
            x if x == SemaphorePostRequest as u16 => Ok(SemaphorePostRequest),
            x if x == SemaphorePostResponse as u16 => Ok(SemaphorePostResponse),
            x if x == SemaphoreWaitRequest as u16 => Ok(SemaphoreWaitRequest),
            x if x == SemaphoreWaitResponse as u16 => Ok(SemaphoreWaitResponse),
            x if x == SemaphoreTryWaitRequest as u16 => Ok(SemaphoreTryWaitRequest),
            x if x == SemaphoreTryWaitResponse as u16 => Ok(SemaphoreTryWaitResponse),
            x if x == SemaphoreGetValueRequest as u16 => Ok(SemaphoreGetValueRequest),
            x if x == SemaphoreGetValueResponse as u16 => Ok(SemaphoreGetValueResponse),
            x if x == SemaphoreWaitCancelRequest as u16 => Ok(SemaphoreWaitCancelRequest),
            x if x == SemaphoreWaitCancelResponse as u16 => Ok(SemaphoreWaitCancelResponse),
            x if x == SocketCancelRequest as u16 => Ok(SocketCancelRequest),
            x if x == SocketCancelResponse as u16 => Ok(SocketCancelResponse),
            x if x == SocketOptionRequest as u16 => Ok(SocketOptionRequest),
            x if x == SocketOptionResponse as u16 => Ok(SocketOptionResponse),
            x if x == MessageQueueOpenRequestPart as u16 => Ok(MessageQueueOpenRequestPart),
            x if x == MessageQueueOpenResponse as u16 => Ok(MessageQueueOpenResponse),
            x if x == MessageQueueCloseRequest as u16 => Ok(MessageQueueCloseRequest),
            x if x == MessageQueueCloseResponse as u16 => Ok(MessageQueueCloseResponse),
            x if x == MessageQueueUnlinkRequestPart as u16 => Ok(MessageQueueUnlinkRequestPart),
            x if x == MessageQueueUnlinkResponse as u16 => Ok(MessageQueueUnlinkResponse),
            x if x == MessageQueueSendRequest as u16 => Ok(MessageQueueSendRequest),
            x if x == MessageQueueSendResponse as u16 => Ok(MessageQueueSendResponse),
            x if x == MessageQueueReceiveRequest as u16 => Ok(MessageQueueReceiveRequest),
            x if x == MessageQueueReceiveResponse as u16 => Ok(MessageQueueReceiveResponse),
            x if x == MessageQueueGetAttrRequest as u16 => Ok(MessageQueueGetAttrRequest),
            x if x == MessageQueueGetAttrResponse as u16 => Ok(MessageQueueGetAttrResponse),
            x if x == MessageQueueSetAttrRequest as u16 => Ok(MessageQueueSetAttrRequest),
            x if x == MessageQueueSetAttrResponse as u16 => Ok(MessageQueueSetAttrResponse),
            x if x == MessageQueueCancelRequest as u16 => Ok(MessageQueueCancelRequest),
            x if x == MessageQueueCancelResponse as u16 => Ok(MessageQueueCancelResponse),
            x if x == MessageQueueRetry as u16 => Ok(MessageQueueRetry),
            x if x == ResourceLimitRequest as u16 => Ok(ResourceLimitRequest),
            x if x == ResourceLimitResponse as u16 => Ok(ResourceLimitResponse),
            x if x == FileLockRequest as u16 => Ok(FileLockRequest),
            x if x == FileLockResponse as u16 => Ok(FileLockResponse),
            x if x == FileLockCancelRequest as u16 => Ok(FileLockCancelRequest),
            x if x == FileLockCancelResponse as u16 => Ok(FileLockCancelResponse),
            x if x == RecordLockRequest as u16 => Ok(RecordLockRequest),
            x if x == RecordLockResponse as u16 => Ok(RecordLockResponse),
            x if x == RecordLockCancelRequest as u16 => Ok(RecordLockCancelRequest),
            x if x == RecordLockCancelResponse as u16 => Ok(RecordLockCancelResponse),
            x if x == SessionExecRequestPart as u16 => Ok(SessionExecRequestPart),
            x if x == SessionCancelRequest as u16 => Ok(SessionCancelRequest),
            x if x == SessionShutdownRequest as u16 => Ok(SessionShutdownRequest),
            x if x == SessionReady as u16 => Ok(SessionReady),
            x if x == SessionStarted as u16 => Ok(SessionStarted),
            x if x == SessionExited as u16 => Ok(SessionExited),
            x if x == SessionFailed as u16 => Ok(SessionFailed),
            x if x == SessionBusy as u16 => Ok(SessionBusy),
            x if x == ConsoleMode as u16 => Ok(ConsoleMode),
            x if x == SharedMemoryOpenRequestPart as u16 => Ok(SharedMemoryOpenRequestPart),
            x if x == SharedMemoryOpenResponse as u16 => Ok(SharedMemoryOpenResponse),
            x if x == SharedMemoryUnlinkRequestPart as u16 => Ok(SharedMemoryUnlinkRequestPart),
            x if x == SharedMemoryUnlinkResponse as u16 => Ok(SharedMemoryUnlinkResponse),
            x if x == SharedMemoryMapRequest as u16 => Ok(SharedMemoryMapRequest),
            x if x == SharedMemoryMapResponse as u16 => Ok(SharedMemoryMapResponse),
            x if x == HostFsDirectoryPathRequest as u16 => Ok(HostFsDirectoryPathRequest),
            _ => Err(()),
        }
    }
}

impl SystemCallMessageKind {
    /// Returns `true` if this header identifies an event of the session-control protocol.
    pub fn is_session_event(&self) -> bool {
        matches!(
            self,
            Self::SessionReady
                | Self::SessionStarted
                | Self::SessionExited
                | Self::SessionFailed
                | Self::SessionBusy
        )
    }

    /// Returns `true` if this header identifies a host filesystem operation.
    pub fn is_hostfs(&self) -> bool {
        matches!(
            self,
            Self::HostFsOpenRequest
                | Self::HostFsOpenResponse
                | Self::HostFsUpdateTimesRequest
                | Self::HostFsUpdateTimesResponse
                | Self::HostFsUpdateTimesAtRequestPart
                | Self::HostFsUpdateTimesAtResponse
                | Self::HostFsCloseRequest
                | Self::HostFsCloseResponse
                | Self::HostFsReadRequest
                | Self::HostFsReadResponse
                | Self::HostFsWriteRequest
                | Self::HostFsWriteResponse
                | Self::HostFsStatRequest
                | Self::HostFsStatResponse
                | Self::HostFsReadDirRequest
                | Self::HostFsReadDirResponse
                | Self::HostFsReadDirResponsePart
                | Self::HostFsMkdirRequest
                | Self::HostFsMkdirResponse
                | Self::HostFsRmdirRequest
                | Self::HostFsRmdirResponse
                | Self::HostFsUnlinkRequest
                | Self::HostFsUnlinkResponse
                | Self::HostFsRenameRequest
                | Self::HostFsRenameResponse
                | Self::HostFsLseekRequest
                | Self::HostFsLseekResponse
                | Self::HostFsTruncateRequest
                | Self::HostFsTruncateResponse
                | Self::HostFsFlushRequest
                | Self::HostFsFlushResponse
                | Self::HostFsOpenRequestPart
                | Self::HostFsRenameRequestPart
                | Self::HostFsUnlinkRequestPart
                | Self::HostFsMkdirRequestPart
                | Self::HostFsRmdirRequestPart
                | Self::HostFsSymlinkRequestPart
                | Self::HostFsSymlinkResponse
                | Self::HostFsReadlinkRequest
                | Self::HostFsReadlinkRequestPart
                | Self::HostFsReadlinkResponse
                | Self::HostFsReadlinkResponsePart
                | Self::HostFsLstatRequest
                | Self::HostFsLstatRequestPart
                | Self::HostFsLstatResponse
                | Self::HostFsPathStatRequest
                | Self::HostFsPathStatRequestPart
                | Self::HostFsPathStatResponse
                | Self::HostFsStatTimesResponse
                | Self::HostFsChownRequest
                | Self::HostFsChownAtRequestPart
                | Self::HostFsChownResponse
                | Self::HostFsLinkRequestPart
                | Self::HostFsLinkResponse
                | Self::HostFsChmodRequestPart
                | Self::HostFsChmodResponse
                | Self::HostFsFchmodRequest
                | Self::HostFsFchmodResponse
                | Self::HostFsAccessRequestPart
                | Self::HostFsAccessResponse
                | Self::HostFsStatVfsRequest
                | Self::HostFsStatVfsRequestPart
                | Self::HostFsStatVfsResponse
                | Self::HostFsStatVfsFilesResponse
                | Self::HostFsDirectoryPathRequest
        )
    }

    /// Returns the corresponding response kind for a hostfs request kind.
    ///
    /// This provides an explicit mapping instead of relying on enum discriminant arithmetic.
    /// Returns `None` if this is not a hostfs request kind.
    pub fn hostfs_response_kind(&self) -> Option<Self> {
        match self {
            Self::HostFsOpenRequest | Self::HostFsOpenRequestPart => Some(Self::HostFsOpenResponse),
            Self::HostFsCloseRequest => Some(Self::HostFsCloseResponse),
            Self::HostFsReadRequest => Some(Self::HostFsReadResponse),
            Self::HostFsWriteRequest => Some(Self::HostFsWriteResponse),
            Self::HostFsStatRequest => Some(Self::HostFsStatResponse),
            Self::HostFsReadDirRequest => Some(Self::HostFsReadDirResponse),
            Self::HostFsMkdirRequest | Self::HostFsMkdirRequestPart => {
                Some(Self::HostFsMkdirResponse)
            },
            Self::HostFsRmdirRequest | Self::HostFsRmdirRequestPart => {
                Some(Self::HostFsRmdirResponse)
            },
            Self::HostFsUnlinkRequest | Self::HostFsUnlinkRequestPart => {
                Some(Self::HostFsUnlinkResponse)
            },
            Self::HostFsRenameRequest | Self::HostFsRenameRequestPart => {
                Some(Self::HostFsRenameResponse)
            },
            Self::HostFsLseekRequest => Some(Self::HostFsLseekResponse),
            Self::HostFsTruncateRequest => Some(Self::HostFsTruncateResponse),
            Self::HostFsFlushRequest => Some(Self::HostFsFlushResponse),
            Self::HostFsSymlinkRequestPart => Some(Self::HostFsSymlinkResponse),
            Self::HostFsReadlinkRequest
            | Self::HostFsReadlinkRequestPart
            | Self::HostFsDirectoryPathRequest => Some(Self::HostFsReadlinkResponse),
            Self::HostFsLstatRequest | Self::HostFsLstatRequestPart => {
                Some(Self::HostFsLstatResponse)
            },
            Self::HostFsPathStatRequest | Self::HostFsPathStatRequestPart => {
                Some(Self::HostFsPathStatResponse)
            },
            Self::HostFsChownRequest | Self::HostFsChownAtRequestPart => {
                Some(Self::HostFsChownResponse)
            },
            Self::HostFsUpdateTimesRequest => Some(Self::HostFsUpdateTimesResponse),
            Self::HostFsUpdateTimesAtRequestPart => Some(Self::HostFsUpdateTimesAtResponse),
            Self::HostFsLinkRequestPart => Some(Self::HostFsLinkResponse),
            Self::HostFsChmodRequestPart => Some(Self::HostFsChmodResponse),
            Self::HostFsFchmodRequest => Some(Self::HostFsFchmodResponse),
            Self::HostFsAccessRequestPart => Some(Self::HostFsAccessResponse),
            Self::HostFsStatVfsRequest | Self::HostFsStatVfsRequestPart => {
                Some(Self::HostFsStatVfsResponse)
            },
            _ => None,
        }
    }

    /// Returns `true` if this header is a hostfs response variant.
    ///
    /// `HostFsReadlinkResponsePart` and `HostFsReadDirResponsePart` are intentionally excluded
    /// because vfsd must assemble their bodies before dispatch. Their request-ID field echoes the
    /// hostfs operation identifier, which also lives in the first four bytes of the assembled body.
    /// They are dispatched through `is_hostfs_multipart_response` and the dedicated assemblers in
    /// vfsd.
    pub fn is_hostfs_response(&self) -> bool {
        matches!(
            self,
            Self::HostFsOpenResponse
                | Self::HostFsCloseResponse
                | Self::HostFsReadResponse
                | Self::HostFsWriteResponse
                | Self::HostFsStatResponse
                | Self::HostFsReadDirResponse
                | Self::HostFsMkdirResponse
                | Self::HostFsRmdirResponse
                | Self::HostFsUnlinkResponse
                | Self::HostFsRenameResponse
                | Self::HostFsLseekResponse
                | Self::HostFsTruncateResponse
                | Self::HostFsFlushResponse
                | Self::HostFsSymlinkResponse
                | Self::HostFsReadlinkResponse
                | Self::HostFsLstatResponse
                | Self::HostFsPathStatResponse
                | Self::HostFsStatTimesResponse
                | Self::HostFsChownResponse
                | Self::HostFsUpdateTimesResponse
                | Self::HostFsUpdateTimesAtResponse
                | Self::HostFsLinkResponse
                | Self::HostFsChmodResponse
                | Self::HostFsFchmodResponse
                | Self::HostFsAccessResponse
                | Self::HostFsStatVfsResponse
                | Self::HostFsStatVfsFilesResponse
        )
    }

    /// Returns `true` if this header represents a *part* of a multi-part hostfs *response* stream.
    pub fn is_hostfs_multipart_response(&self) -> bool {
        matches!(self, Self::HostFsReadlinkResponsePart | Self::HostFsReadDirResponsePart)
    }
}

/// Header shared by correlated system call requests and responses.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(C, packed)]
pub struct SystemCallMessageHeader {
    /// Operation carried by the message.
    kind: SystemCallMessageKind,
    /// Identifier that correlates a response with its request.
    request_id: RequestIdentifier,
}
::static_assert::assert_eq_size!(SystemCallMessageHeader, REQUEST_IDENTIFIER_PREFIX_SIZE);
::static_assert::assert_eq!(
    mem::offset_of!(SystemCallMessageHeader, request_id) == REQUEST_IDENTIFIER_OFFSET
);

#[repr(C, packed)]
/// Correlated system call message carried in an IPC payload.
pub struct SystemCallMessage {
    /// Message header.
    header: SystemCallMessageHeader,
    /// Message payload.
    pub payload: [u8; Self::PAYLOAD_SIZE],
}
::static_assert::assert_eq_size!(SystemCallMessage, Message::PAYLOAD_SIZE);
::static_assert::assert_eq!(
    mem::offset_of!(SystemCallMessage, payload) == REQUEST_IDENTIFIER_PREFIX_SIZE
);

//==================================================================================================
// Constants
//==================================================================================================

///
/// # Description
///
/// Process identifier used to route system calls to the host I/O handler.
///
pub const HOST_IO: ProcessIdentifier = ProcessIdentifier::KERNEL;

///
/// # Description
///
/// Process identifier of the network daemon.
///
pub const NETWORKD: ProcessIdentifier = ProcessIdentifier::NETWORKD;

/// Destination process for networking system call requests.
pub const NETWORK_DESTINATION: ProcessIdentifier = NETWORKD;

/// Source process for networking system call responses.
///
/// Must match the daemon that handles the request so responses carry the correct origin.
pub const NETWORK_SOURCE: ProcessIdentifier = NETWORKD;

///
/// # Description
///
/// Process identifier of the VFS daemon.
///
pub const VFSD: ProcessIdentifier = ProcessIdentifier::VFSD;

/// Destination process for VFS/filesystem system call requests.
///
/// Requests are routed to the guest-side vfsd daemon.
pub const VFS_DESTINATION: ProcessIdentifier = VFSD;

/// Message type for VFS/filesystem system call requests.
///
/// Messages use local IPC routed within the guest kernel.
pub const VFS_MESSAGE_TYPE: ::sys::ipc::MessageType = ::sys::ipc::MessageType::Ipc;

/// Process identifier for push/pull data transfers in VFS operations.
///
/// Data is transferred directly between the caller and vfsd via rendezvous.
pub const VFS_PUSH_PULL_PID: ProcessIdentifier = ProcessIdentifier::VFSD;

/// Thread identifier for push/pull data transfers in VFS operations.
pub const VFS_PUSH_PULL_TID: ::sys::pm::ThreadIdentifier = ::sys::pm::ThreadIdentifier::VFSD;

//==================================================================================================
// Implementations
//==================================================================================================

impl SystemCallMessageHeader {
    const fn new(kind: SystemCallMessageKind, request_id: RequestIdentifier) -> Self {
        Self { kind, request_id }
    }

    /// Returns the operation carried by the message.
    pub const fn kind(self) -> SystemCallMessageKind {
        self.kind
    }

    /// Returns the identifier that correlates a response with its request.
    pub const fn request_id(self) -> RequestIdentifier {
        self.request_id
    }
}

impl SystemCallMessage {
    pub const PAYLOAD_SIZE: usize = Message::PAYLOAD_SIZE - REQUEST_IDENTIFIER_PREFIX_SIZE;

    pub fn new(kind: SystemCallMessageKind, payload: [u8; Self::PAYLOAD_SIZE]) -> Self {
        Self {
            header: SystemCallMessageHeader::new(kind, RequestIdentifier::NONE),
            payload,
        }
    }

    /// Returns the message header.
    pub const fn header(&self) -> SystemCallMessageHeader {
        self.header
    }

    /// Returns the operation carried by the message.
    pub const fn kind(&self) -> SystemCallMessageKind {
        self.header.kind()
    }

    /// Returns the identifier that correlates a response with its request.
    pub const fn request_id(&self) -> RequestIdentifier {
        self.header.request_id()
    }

    pub fn try_from_bytes(bytes: [u8; Message::PAYLOAD_SIZE]) -> Result<Self, Error> {
        // Check if message header is valid.
        let _kind: SystemCallMessageKind =
            SystemCallMessageKind::try_from(u16::from_ne_bytes([bytes[0], bytes[1]]))
                .map_err(|_| Error::new(ErrorCode::InvalidMessage, "invalid message header"))?;

        let message: SystemCallMessage = unsafe { mem::transmute(bytes) };

        Ok(message)
    }

    pub fn into_bytes(self) -> [u8; Message::PAYLOAD_SIZE] {
        unsafe { mem::transmute(self) }
    }
}

// A nested request may have to set aside complete multipart responses for every other active
// request. `getdents()` has the largest legal response in the syscall protocol, so this assertion
// keeps the shared stash bound synchronized with protocol growth.
::static_assert::assert_eq!(
    ::sys::ipc::RESPONSE_STASH_CAPACITY
        >= (::sys::ipc::MAX_ACTIVE_REQUESTS - 1)
            * crate::dirent::message::GetDirectoryEntriesResponse::MAX_SIZE
                .div_ceil(crate::message::SystemCallMessagePart::PAYLOAD_SIZE)
);

//==================================================================================================
// Tests
//==================================================================================================

#[cfg(test)]
mod tests;
