// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use super::util::{
    read_chunks,
    ReadReply,
};
use crate::{
    safe::RawFileDescriptor,
    unistd::message::{
        PartialReadRequest,
        PartialReadResponse,
    },
    SystemCallMessage,
    SystemCallMessageKind,
};
use ::core::cmp;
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
use ::sysapi::sys_types::{
    c_size_t,
    off_t,
};

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Reads data from a file descriptor.
///
/// # Parameters
///
/// - `fd`: File descriptor.
/// - `buffer`: Buffer to read.
/// - `offset`: Offset to read from.
///
/// # Returns
///
/// Upon successful completion, `pread()` returns the number of bytes read. An error after some
/// bytes were read ends the read with their count, or returns the error if no bytes were read.
///
pub fn pread(fd: RawFileDescriptor, buffer: &mut [u8], offset: off_t) -> Result<c_size_t, Error> {
    ::syslog::trace!("pread(): fd={}, buffer.len={}, offset={}", fd, buffer.len(), offset);

    // POSIX requires pread on a non-seekable fd (pipe/stdio) to return ESPIPE.
    let backend_fd: RawFileDescriptor = {
        use crate::fdtable::{
            resolve_result,
            Route,
        };
        match resolve_result(fd)? {
            // VFS-backed descriptors fall through to the vfsd read path below.
            Some(res) if res.route == Route::Vfs => res.backend_fd,
            // The console (stdin/stdout/stderr) is not seekable.
            Some(res) if matches!(res.route, Route::Console | Route::Terminal) => {
                ::syslog::warn!(
                    "pread(): illegal seek on stdio (fd={fd}, buffer.len={}, offset={offset})",
                    buffer.len()
                );
                return Err(Error::new(ErrorCode::IllegalSeek, "illegal seek on stdio"));
            },
            // Sockets and unroutable descriptors are not readable here.
            _ => {
                ::syslog::warn!("pread(): bad file descriptor fd={fd}");
                return Err(Error::new(ErrorCode::BadFile, "pread: fd is not a VFS fd"));
            },
        }
    };

    let tid: ThreadIdentifier = ::sys::kcall::pm::__kcall_gettid()?;
    let ptr: usize = buffer.as_ptr() as usize;
    let len: usize = buffer.len();

    // Each request carries at most the inline payload of one message. A reply that fills its
    // request may be followed by more data, so `read_chunks()` sends the next request only then.
    let total_read: usize = read_chunks(ptr, len, |buffer_offset, size| {
        let chunk_size: usize = cmp::min(PartialReadResponse::BUFFER_SIZE, size);

        // Build request and send it.
        let mut request: Message = PartialReadRequest::build(
            tid,
            backend_fd,
            chunk_size as c_size_t,
            offset + buffer_offset as off_t,
            crate::VFS_DESTINATION,
            crate::VFS_MESSAGE_TYPE,
        );
        let token: RequestToken = crate::rpc::send_request(&mut request)?;

        // Receive response.
        let response: Message = crate::rpc::recv_response(&token)?;

        // Check whether system call succeeded or not.
        if response.status != 0 {
            ::syslog::warn!(
                "pread(): failed (fd={}, buffer.len={}, offset={}, error_code={})",
                fd,
                buffer.len(),
                offset,
                { response.status }
            );

            match ErrorCode::try_from(response.status) {
                // System call failed, return error.
                Ok(error_code) => Err(Error::new(error_code, "pread() failed")),
                // System call failed, return unknown error.
                Err(error) => {
                    ::syslog::warn!("pread(): failed to convert error code (error={:?})", error);
                    Err(Error::new(ErrorCode::TryAgain, "pread() failed"))
                },
            }
        } else {
            // System call succeeded, parse response.
            let message: SystemCallMessage = SystemCallMessage::try_from_bytes(response.payload)?;
            // Response was successfully parsed.
            match message.kind() {
                // Response was successfully parsed.
                SystemCallMessageKind::PartialReadResponse => {
                    // Parse response.
                    let response: PartialReadResponse =
                        PartialReadResponse::from_bytes(message.payload);

                    // Reject a count that is negative or larger than the request.
                    let count: i32 = response.count;
                    if count < 0 || (count as usize) > chunk_size {
                        ::syslog::warn!(
                            "pread(): invalid count (fd={}, count={}, chunk_size={})",
                            fd,
                            count,
                            chunk_size
                        );
                        return Err(Error::new(ErrorCode::InvalidMessage, "invalid read count"));
                    }

                    // Copy the bytes read to the user buffer. A reply that fills its request may be
                    // followed by more data.
                    let count: usize = count as usize;
                    buffer[buffer_offset..buffer_offset + count]
                        .copy_from_slice(&response.buffer[..count]);
                    Ok(ReadReply {
                        count,
                        more: count == chunk_size,
                        interrupted: false,
                    })
                },
                header => {
                    ::syslog::warn!(
                        "pread(): failed to parse response (fd={}, buffer.len={}, offset={}, \
                         header={:?})",
                        fd,
                        buffer.len(),
                        offset,
                        header
                    );
                    Err(Error::new(ErrorCode::TryAgain, "pread() failed"))
                },
            }
        }
    })?;

    Ok(total_read as c_size_t)
}
