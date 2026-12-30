// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Client side of the POSIX shared-memory objects, which the VFS daemon keeps.
//!
//! `shm_open()` and `shm_unlink()` send the name of an object to the daemon, which answers
//! `shm_open()` with a descriptor of the object. `mmap()` of such a descriptor asks the daemon for
//! the memory object of the descriptor and for the right to map it (see [`map_request()`]), and then
//! maps the memory object with a kernel call.

//==================================================================================================
// Imports
//==================================================================================================

use super::message::{
    object_name,
    SharedMemoryMapRequest,
    SharedMemoryOpenRequest,
    SharedMemoryResponse,
    SharedMemoryUnlinkRequest,
};
use crate::{
    message::MessagePartitioner,
    SystemCallMessage,
    SystemCallMessageKind,
};
use ::alloc::{
    string::ToString,
    vec::Vec,
};
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    ipc::{
        Message,
        RequestToken,
    },
    mm::MemoryObjectIdentifier,
    pm::ThreadIdentifier,
};
use ::sysapi::{
    ffi::c_int,
    sys_types::mode_t,
};

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Opens the shared-memory object `name`, as `oflag` and `mode` ask (see `vfs::shm::open()`), and
/// returns a descriptor of it, which has `FD_CLOEXEC` set.
pub fn shm_open(name: &str, oflag: c_int, mode: mode_t) -> Result<c_int, Error> {
    let request: SharedMemoryOpenRequest = SharedMemoryOpenRequest {
        oflag,
        mode,
        name: object_name(name)?.to_string(),
    };
    let response: SharedMemoryResponse =
        call(request, SystemCallMessageKind::SharedMemoryOpenResponse)?;
    let fd: c_int = c_int::try_from(response.value())
        .map_err(|_| Error::new(ErrorCode::InvalidMessage, "invalid shared-memory descriptor"))?;
    // Seed the resolution cache with the descriptor, as `open()` does.
    crate::fdtable::record(fd, crate::fdtable::Route::Vfs, fd, response.epoch());
    Ok(fd)
}

/// Removes the name `name` of a shared-memory object.
pub fn shm_unlink(name: &str) -> Result<(), Error> {
    let request: SharedMemoryUnlinkRequest = SharedMemoryUnlinkRequest {
        name: object_name(name)?.to_string(),
    };
    call(request, SystemCallMessageKind::SharedMemoryUnlinkResponse).map(|_| ())
}

/// Asks the daemon for the memory object of shared-memory descriptor `fd`, and for the right to map
/// it. Returns the memory object, and whether the process may map it shared and writable, that is,
/// whether `fd` is open for writing.
pub fn map_request(fd: c_int) -> Result<(MemoryObjectIdentifier, bool), Error> {
    let tid: ThreadIdentifier = ::sys::kcall::pm::__kcall_gettid()?;
    let mut request: Message = SharedMemoryMapRequest::build(tid, fd);
    let token: RequestToken = crate::rpc::send_request(&mut request)?;
    let response: Message = crate::rpc::recv_response(&token)?;
    let response: SharedMemoryResponse =
        parse_response(&response, SystemCallMessageKind::SharedMemoryMapResponse)?;
    let memory: u32 = u32::try_from(response.value())
        .map_err(|_| Error::new(ErrorCode::InvalidMessage, "invalid memory object"))?;
    Ok((MemoryObjectIdentifier::new(memory), response.writable()))
}

/// Sends a multipart request, and returns its response, of kind `expected`.
fn call<T: MessagePartitioner>(
    request: T,
    expected: SystemCallMessageKind,
) -> Result<SharedMemoryResponse, Error> {
    let tid: ThreadIdentifier = ::sys::kcall::pm::__kcall_gettid()?;
    let mut requests: Vec<Message> =
        request.into_parts(tid, crate::VFS_DESTINATION, crate::VFS_MESSAGE_TYPE)?;
    let token: RequestToken = crate::rpc::send_requests(&mut requests)?;
    let response: Message = crate::rpc::recv_response(&token)?;
    parse_response(&response, expected)
}

/// Returns a response of kind `expected`, or the error that it reports.
fn parse_response(
    response: &Message,
    expected: SystemCallMessageKind,
) -> Result<SharedMemoryResponse, Error> {
    let status: i32 = response.status;
    if status != 0 {
        let code: ErrorCode = ErrorCode::try_from(status).unwrap_or(ErrorCode::InvalidMessage);
        return Err(Error::new(code, "shared-memory operation failed"));
    }
    let message: SystemCallMessage = SystemCallMessage::try_from_bytes(response.payload)?;
    if message.kind() != expected {
        return Err(Error::new(ErrorCode::InvalidMessage, "unexpected shared-memory response"));
    }
    Ok(SharedMemoryResponse::from_bytes(message.payload))
}
