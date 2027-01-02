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
use ::core::{
    cmp,
    ptr,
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
    // SAFETY: `buffer` is valid for writes of `buffer.len()` bytes.
    unsafe { pread_raw(fd, buffer.as_mut_ptr(), buffer.len(), offset) }
}

///
/// # Description
///
/// Reads data from a file descriptor, at an offset, into the `len` bytes at `buffer`, as
/// [`pread()`] does. The buffer may be uninitialized, as the bytes that a C caller passes to
/// `pread()` may be.
///
/// # Parameters
///
/// - `fd`: File descriptor.
/// - `buffer`: Start of the buffer to read into.
/// - `len`: Length of the buffer, in bytes.
/// - `offset`: Offset to read from.
///
/// # Returns
///
/// See [`pread()`].
///
/// # Safety
///
/// `buffer` must be valid for writes of `len` bytes until the call returns.
///
pub unsafe fn pread_raw(
    fd: RawFileDescriptor,
    buffer: *mut u8,
    len: usize,
    offset: off_t,
) -> Result<c_size_t, Error> {
    ::syslog::trace!("pread(): fd={}, buffer.len={}, offset={}", fd, len, offset);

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
            Some(res) if matches!(res.route, Route::Console | Route::Terminal | Route::Pty) => {
                ::syslog::warn!(
                    "pread(): illegal seek on stdio (fd={fd}, buffer.len={}, offset={offset})",
                    len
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
    let ptr: usize = buffer as usize;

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
                len,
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
                    // SAFETY: `count` is at most `chunk_size`, which `read_chunks()` keeps within
                    // the `len` bytes at `buffer`, which the caller guarantees to be writable.
                    unsafe {
                        ptr::copy_nonoverlapping(
                            response.buffer.as_ptr(),
                            buffer.add(buffer_offset),
                            count,
                        )
                    };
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
                        len,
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
