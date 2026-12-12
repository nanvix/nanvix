// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    message::{
        MessagePartitioner,
        SystemCallLongMessage,
        SystemCallMessagePart,
    },
    sys::statvfs::message::{
        FileSystemStatAtRequest,
        FileSystemStatRequest,
        FileSystemStatResponse,
    },
    SystemCallMessage,
    SystemCallMessageKind,
};
use ::alloc::{
    borrow::Cow,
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
    pm::ThreadIdentifier,
};
use ::sysapi::{
    fcntl::atflags::AT_FDCWD,
    sys_statvfs::FileSystemStatistics,
};

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Gets the statistics of the file system that holds a file.
///
/// # Parameters
///
/// - `path`: Path of the file.
///
/// # Returns
///
/// Upon successful completion, the statistics of the file system are returned. Upon failure, an
/// error is returned instead.
pub fn statvfs(path: &str) -> Result<FileSystemStatistics, Error> {
    ::syslog::trace!("statvfs(): path={:?}", path);

    let path: Cow<'_, str> = crate::path::expand_path(path);
    let request: FileSystemStatAtRequest =
        FileSystemStatAtRequest::new(AT_FDCWD, path.to_string())?;
    let tid: ThreadIdentifier = ::sys::kcall::pm::__kcall_gettid()?;
    let mut requests: Vec<Message> =
        request.into_parts(tid, crate::VFS_DESTINATION, crate::VFS_MESSAGE_TYPE)?;
    let token: RequestToken = crate::rpc::send_requests(&mut requests)?;

    receive_statistics(&token)
}

/// Gets the statistics of the file system that holds the file that a descriptor is open on.
///
/// # Parameters
///
/// - `fd`: File descriptor.
///
/// # Returns
///
/// Upon successful completion, the statistics of the file system are returned. Upon failure, an
/// error is returned instead.
pub fn fstatvfs(fd: i32) -> Result<FileSystemStatistics, Error> {
    ::syslog::trace!("fstatvfs(): fd={:?}", fd);

    // As for `fstat()`, vfsd answers for every descriptor of its table from the slot that it owns.
    let fd: i32 = crate::fdtable::resolve_stat(fd, "fstatvfs")?;
    let tid: ThreadIdentifier = ::sys::kcall::pm::__kcall_gettid()?;
    let mut request: Message =
        FileSystemStatRequest::build(tid, fd, crate::VFS_DESTINATION, crate::VFS_MESSAGE_TYPE);
    let token: RequestToken = crate::rpc::send_request(&mut request)?;

    receive_statistics(&token)
}
/// Receives the response of a request for file-system statistics.
fn receive_statistics(token: &RequestToken) -> Result<FileSystemStatistics, Error> {
    let capacity: usize = FileSystemStatistics::SIZE.div_ceil(SystemCallMessagePart::PAYLOAD_SIZE);
    let mut assembler: SystemCallLongMessage = SystemCallLongMessage::new(capacity)?;

    loop {
        let response: Message = crate::rpc::recv_response(token)?;
        if response.status != 0 {
            let error_code: ErrorCode = ErrorCode::try_from(response.status)?;
            ::syslog::trace!("receive_statistics(): failed (error={:?})", error_code);
            return Err(Error::new(error_code, "failed to get file-system statistics"));
        }

        let message: SystemCallMessage = SystemCallMessage::try_from_bytes(response.payload)?;
        let kind: SystemCallMessageKind = message.kind();
        if kind != SystemCallMessageKind::FileSystemStatResponsePart {
            ::syslog::warn!("receive_statistics(): unexpected message (kind={:?})", kind);
            return Err(Error::new(ErrorCode::InvalidMessage, "unexpected message kind"));
        }
        assembler.add_part(SystemCallMessagePart::from_bytes(message.payload))?;
        if assembler.is_complete() {
            let parts: Vec<SystemCallMessagePart> = assembler.take_parts();
            return Ok(FileSystemStatResponse::from_parts(&parts)?.stats);
        }
    }
}
