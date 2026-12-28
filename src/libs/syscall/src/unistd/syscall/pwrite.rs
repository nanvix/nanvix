// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use super::util::{
    write_chunks,
    WriteReply,
};
use crate::{
    safe::RawFileDescriptor,
    unistd::message::{
        PartialWriteRequest,
        PartialWriteResponse,
    },
    SystemCallMessage,
    SystemCallMessageKind,
};
use ::core::{
    cmp,
    mem::MaybeUninit,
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
/// Writes data to a file descriptor.
///
/// # Parameters
///
/// - `fd`: File descriptor.
/// - `buffer`: Buffer to write.
/// - `offset`: Offset to write to.
///
/// # Returns
///
/// Upon successful completion, `pwrite()` returns the number of bytes written. An error after some
/// bytes were written ends the write with their count, or returns the error if no bytes were
/// written.
///
pub fn pwrite(fd: RawFileDescriptor, buffer: &[u8], offset: off_t) -> Result<c_size_t, Error> {
    // SAFETY: `buffer` is valid for reads of `buffer.len()` bytes.
    unsafe { pwrite_raw(fd, buffer.as_ptr(), buffer.len(), offset) }
}

///
/// # Description
///
/// Writes the `len` bytes at `buffer` to a file descriptor, at an offset, as [`pwrite()`] does. The
/// bytes are opaque: they are copied into the payload of the requests as raw memory, and the
/// requests are sent without being read, so the bytes may be uninitialized, such as the padding of
/// a C structure that a caller writes.
///
/// # Parameters
///
/// - `fd`: File descriptor.
/// - `buffer`: Start of the buffer to write.
/// - `len`: Length of the buffer, in bytes.
/// - `offset`: Offset to write to.
///
/// # Returns
///
/// See [`pwrite()`].
///
/// # Safety
///
/// `buffer` must be valid for reads of `len` bytes until the call returns.
///
pub unsafe fn pwrite_raw(
    fd: RawFileDescriptor,
    buffer: *const u8,
    len: usize,
    offset: off_t,
) -> Result<c_size_t, Error> {
    ::syslog::trace!("pwrite(): fd={}, buffer.len={}, offset={}", fd, len, offset);

    // POSIX requires pwrite on a non-seekable fd (pipe/stdio) to return ESPIPE.
    let backend_fd: RawFileDescriptor = {
        use crate::fdtable::{
            resolve_result,
            Route,
        };
        match resolve_result(fd)? {
            // VFS-backed descriptors fall through to the vfsd write path below.
            Some(res) if res.route == Route::Vfs => res.backend_fd,
            // The console (stdin/stdout/stderr) is not seekable.
            Some(res) if matches!(res.route, Route::Console | Route::Terminal | Route::Pty) => {
                ::syslog::warn!(
                    "pwrite(): illegal seek on stdio (fd={fd:?}, buffer={buffer:?}, len={len}, \
                     offset={offset})",
                );
                return Err(Error::new(ErrorCode::IllegalSeek, "illegal seek on stdio"));
            },
            // Sockets and unroutable descriptors are not writable here.
            _ => {
                ::syslog::warn!("pwrite(): bad file descriptor fd={fd}");
                return Err(Error::new(ErrorCode::BadFile, "pwrite: fd is not a VFS fd"));
            },
        }
    };

    let tid: ThreadIdentifier = ::sys::kcall::pm::__kcall_gettid()?;
    let ptr: usize = buffer as usize;

    // Each request carries at most the inline payload of one message. `write_chunks()` sends the
    // next one after every reply that wrote some bytes, until the whole buffer is written.
    let total_written: usize = write_chunks(ptr, len, |buffer_offset, size| {
        let chunk_size: usize = cmp::min(PartialWriteRequest::BUFFER_SIZE, size);

        // Build request and send it. The chunk is copied into the request as raw memory, which is
        // sent without being read, so the chunk may hold uninitialized bytes.
        // SAFETY: `write_chunks()` keeps the chunk within the `len` bytes at `buffer`, which the
        // caller guarantees to be readable.
        let mut request: MaybeUninit<Message> = unsafe {
            PartialWriteRequest::build_raw(
                tid,
                backend_fd,
                offset + buffer_offset as off_t,
                buffer.add(buffer_offset),
                chunk_size,
                crate::VFS_DESTINATION,
                crate::VFS_MESSAGE_TYPE,
            )
        }?;
        // SAFETY: `build_raw()` builds the header of the request as `build()` does, with valid
        // values; only the buffer of the request may hold uninitialized bytes.
        let token: RequestToken = unsafe { crate::rpc::send_request_uninit(&mut request) }?;

        // Receive response.
        let response: Message = crate::rpc::recv_response(&token)?;

        // Check whether the system call succeeded or not.
        if response.status != 0 {
            ::syslog::warn!("pwrite(): failed (fd={}, buffer.len={}, error_code={})", fd, len, {
                response.status
            });

            match ErrorCode::try_from(response.status) {
                // Error code was successfully parsed.
                Ok(error_code) => Err(Error::new(error_code, "pwritev() failed")),
                // Error code was not parsed.
                Err(error) => {
                    ::syslog::warn!("pwrite(): failed to convert error code (error={:?})", error);
                    Err(Error::new(ErrorCode::TryAgain, "pwritev() failed"))
                },
            }
        } else {
            // System call succeeded, parse response.
            let message: SystemCallMessage = SystemCallMessage::try_from_bytes(response.payload)?;
            // Response was successfully parsed.
            match message.kind() {
                // Response was successfully parsed.
                SystemCallMessageKind::PartialWriteResponse => {
                    // Parse response.
                    let message: PartialWriteResponse =
                        PartialWriteResponse::from_bytes(message.payload);

                    // Reject a count that is negative or larger than the request.
                    let count: i32 = message.count;
                    if count < 0 || (count as usize) > chunk_size {
                        ::syslog::warn!(
                            "pwrite(): invalid count (fd={}, count={}, chunk_size={})",
                            fd,
                            count,
                            chunk_size
                        );
                        return Err(Error::new(ErrorCode::InvalidMessage, "invalid write count"));
                    }

                    Ok(WriteReply {
                        count: count as usize,
                        interrupted: false,
                    })
                },
                // Response was not expected.
                header => {
                    ::syslog::warn!(
                        "pwrite(): failed to parse response (fd={}, buffer.len={}, header={:?})",
                        fd,
                        len,
                        header
                    );
                    Err(Error::new(ErrorCode::InvalidMessage, "failed to parse response"))
                },
            }
        }
    })?;

    Ok(total_written as c_size_t)
}
