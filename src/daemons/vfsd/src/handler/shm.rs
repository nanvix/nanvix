// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! POSIX shared-memory objects.
//!
//! The namespace of shared-memory objects lives in [`::vfs::shm`]; this module serves the requests
//! of the C library on it. The daemon owns the memory objects of the kernel that hold the memory of
//! the objects: it creates them, resizes them for `ftruncate()`, destroys them once the namespace
//! releases them, and grants each process that maps an object the right to map its memory object,
//! writable if the descriptor of the process is open for writing.

//==================================================================================================
// Imports
//==================================================================================================

use crate::error::{
    ResponseContext,
    build_error,
};
use ::sys::{
    error::ErrorCode,
    ipc::{
        Message,
        MessageType,
    },
    kcall::mm::{
        __kcall_memory_object_create,
        __kcall_memory_object_destroy,
        __kcall_memory_object_grant,
        __kcall_memory_object_resize,
    },
    mm::{
        AccessPermission,
        MemoryObjectIdentifier,
    },
    pm::{
        ProcessIdentifier,
        ThreadIdentifier,
    },
};
use ::sysapi::{
    ffi::c_int,
    sys_types::off_t,
};
use ::syscall::{
    SystemCallMessage,
    SystemCallMessageKind,
    shm::message::{
        SharedMemoryMapRequest,
        SharedMemoryOpenRequest,
        SharedMemoryResponse,
        SharedMemoryUnlinkRequest,
        object_name,
    },
    unistd::message::FileTruncateResponse,
};
use ::vfs::shm::SharedMemoryAccess;

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Handles a request of `shm_open()`, and answers it. If the kernel rejects the answer, as when the
/// thread of the caller terminated, the new descriptor is withdrawn, as no thread would know of it.
/// An answer that the kernel delivers but that the thread never reads leaves the descriptor open,
/// as an answer of `open()` does, until `exec()` or process exit closes it.
pub(crate) fn handle_open(context: ResponseContext, request: SharedMemoryOpenRequest) {
    let tid: ThreadIdentifier = context.source_tid();
    let opened: Result<c_int, ErrorCode> = object_name(&request.name)
        .map_err(|error| error.code)
        .and_then(|name| {
            ::vfs::shm::open(name, request.oflag, request.mode, create_memory, |memory| {
                resize_memory(memory, 0)
            })
        });
    let fd: c_int = match opened {
        Ok(fd) => fd,
        Err(code) => return context.send(&build_error(tid, code)),
    };
    let Ok(value) = u64::try_from(fd) else {
        return context.send(&build_error(tid, ErrorCode::BadFile));
    };
    // Report the generation of the descriptor table, for the C library to stamp the cache entry of
    // the new descriptor with it.
    let epoch: u64 = ::vfs::fd::vfs_current_generation();
    let kind: SystemCallMessageKind = SystemCallMessageKind::SharedMemoryOpenResponse;
    let response: Message = SharedMemoryResponse::build(tid, kind, value, epoch, false);
    if let Err(_error) = context.try_send(&response) {
        ::syslog::warn!("failed to send shm_open reply (fd={fd}, error={_error:?})");
        if let Err(_code) = ::vfs::shm::withdraw(fd) {
            ::syslog::warn!("failed to withdraw descriptor (fd={fd}, code={_code:?})");
        }
    }
}

/// Handles a request of `shm_unlink()`.
pub(crate) fn handle_unlink(
    context: ResponseContext,
    request: SharedMemoryUnlinkRequest,
) -> Message {
    let tid: ThreadIdentifier = context.source_tid();
    let unlinked: Result<(), ErrorCode> = object_name(&request.name)
        .map_err(|error| error.code)
        .and_then(::vfs::shm::unlink);
    match unlinked {
        Ok(()) => {
            let kind: SystemCallMessageKind = SystemCallMessageKind::SharedMemoryUnlinkResponse;
            SharedMemoryResponse::build(tid, kind, 0, 0, false)
        },
        Err(code) => build_error(tid, code),
    }
}

/// Handles a request of `mmap()` for the memory object of a shared-memory descriptor: grants the
/// caller the right to map it, writable if the descriptor is open for writing, and answers with
/// its identifier and whether the descriptor is open for writing, which the caller enforces, as its
/// grant may be writable through another descriptor.
///
/// The grant does not keep the memory object alive: if the daemon destroys it before the caller
/// maps it, as it does once another thread of the caller closed the last descriptor of an unlinked
/// object, the mapping fails, as it would have if that `close()` had come first.
pub(crate) fn handle_map(context: ResponseContext, message: SystemCallMessage) -> Message {
    let tid: ThreadIdentifier = context.source_tid();
    let pid: ProcessIdentifier = context.source_pid();
    let request: SharedMemoryMapRequest = SharedMemoryMapRequest::from_bytes(message.payload);
    let granted: Result<SharedMemoryAccess, ErrorCode> =
        ::vfs::shm::access(request.fd()).and_then(|access| {
            let permission: AccessPermission = match access.writable {
                true => AccessPermission::RDWR,
                false => AccessPermission::RDONLY,
            };
            let memory: MemoryObjectIdentifier = MemoryObjectIdentifier::new(access.memory);
            __kcall_memory_object_grant(memory, pid, permission)
                .map(|()| access)
                .map_err(|error| error.code)
        });
    match granted {
        Ok(access) => {
            let kind: SystemCallMessageKind = SystemCallMessageKind::SharedMemoryMapResponse;
            SharedMemoryResponse::build(tid, kind, u64::from(access.memory), 0, access.writable)
        },
        Err(code) => {
            ::syslog::warn!("shm mmap failed (pid={pid:?}, fd={}, code={code:?})", request.fd());
            build_error(tid, code)
        },
    }
}

/// Handles `ftruncate()` on shared-memory descriptor `fd`, which resizes its memory object.
pub(crate) fn handle_truncate(source: ThreadIdentifier, fd: c_int, length: off_t) -> Message {
    match ::vfs::shm::truncate(fd, length, resize_memory) {
        Ok(()) => FileTruncateResponse::build(source, 0, ProcessIdentifier::VFSD, MessageType::Ipc),
        Err(code) => build_error(source, code),
    }
}

/// Destroys the memory objects of the shared-memory objects that the namespace released.
pub(crate) fn destroy_released() {
    for memory in ::vfs::shm::take_released() {
        if let Err(error) = __kcall_memory_object_destroy(MemoryObjectIdentifier::new(memory)) {
            ::syslog::warn!("failed to destroy memory object (memory={memory}, error={error:?})");
        }
    }
}

/// Creates a memory object for a new shared-memory object.
fn create_memory() -> Result<u32, ErrorCode> {
    __kcall_memory_object_create()
        .map(MemoryObjectIdentifier::raw)
        .map_err(|error| error.code)
}

/// Sets the size of memory object `memory` to `size` bytes.
fn resize_memory(memory: u32, size: u64) -> Result<(), ErrorCode> {
    let size: usize = usize::try_from(size).map_err(|_| ErrorCode::FileTooLarge)?;
    __kcall_memory_object_resize(MemoryObjectIdentifier::new(memory), size)
        .map_err(|error| error.code)
}
