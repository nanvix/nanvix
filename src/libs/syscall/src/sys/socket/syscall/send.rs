// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    sys::socket::message::{
        SendSocketRequest,
        SendSocketResponse,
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
    ipc::Message,
    pm::ThreadIdentifier,
};
use ::sysapi::{
    ffi::c_int,
    sys_types::c_size_t,
};

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Sends data on a connected socket.
///
/// # Parameters
///
/// - `sockfd`: File descriptor of the socket.
/// - `buffer`: Buffer that holds the message to send.
/// - `flags`: Type of message transmission.
///
/// # Returns
///
/// On success, the number of bytes sent is returned. On error, an error is returned. A caught
/// signal that interrupts the wait for room makes the call fail with `Interrupted` if it sent
/// nothing, and return the number of bytes that it sent otherwise, unless the handler of the signal
/// was installed with `SA_RESTART` and the socket has no send timeout, which resumes the wait.
///
pub fn send(sockfd: c_int, buffer: &[u8], flags: c_int) -> Result<usize, Error> {
    // SAFETY: `buffer` is valid for reads of `buffer.len()` bytes.
    unsafe { send_raw(sockfd, buffer.as_ptr(), buffer.len(), flags) }
}

///
/// # Description
///
/// Sends the `len` bytes at `buffer` on a connected socket, as [`send()`] does. The bytes are
/// copied, but never read, so they may be uninitialized, such as the padding of a C structure that
/// a caller sends.
///
/// # Parameters
///
/// - `sockfd`: File descriptor of the socket.
/// - `buffer`: Start of the buffer that holds the message to send.
/// - `len`: Length of the buffer, in bytes.
/// - `flags`: Type of message transmission.
///
/// # Returns
///
/// See [`send()`].
///
/// # Safety
///
/// `buffer` must be valid for reads of `len` bytes until the call returns.
///
pub unsafe fn send_raw(
    sockfd: c_int,
    buffer: *const u8,
    len: usize,
    flags: c_int,
) -> Result<usize, Error> {
    let tid: ThreadIdentifier = ::sys::kcall::pm::__kcall_gettid()?;

    // Address networkd by the descriptor it assigned: the caller passes a flat descriptor.
    let sockfd: c_int = crate::fdtable::resolve_socket(sockfd, "send")?;

    // Check if count is invalid.
    if len == 0 {
        return Err(Error::new(ErrorCode::InvalidArgument, "buffer length is zero"));
    }

    // The payload travels out-of-band via a scatter/gather push, so cap the request at one page.
    // A stream socket may transfer fewer bytes than requested, so the caller is expected to
    // resubmit the remainder on a short send.
    let send_len: usize = cmp::min(SendSocketRequest::MAX_DATA_SIZE, len);

    // Build metadata-only request, send it via IPC message, followed by the payload via data chunk
    // transfer, and receive the response, unless a caught signal cancels the call before it sent
    // any byte.
    let mut request: Message = SendSocketRequest::build(tid, sockfd, send_len as c_size_t, flags);
    let timed_out: &[ErrorCode] = super::cancel::send_timed_out(flags);
    // SAFETY: `send_len` is at most `len`, and the caller guarantees that `buffer` is valid for
    // reads of `len` bytes.
    let response: Message = unsafe {
        super::cancel::call_with_raw_payload(tid, sockfd, &mut request, buffer, send_len, timed_out)
    }?;

    // Check whether system call succeeded or not.
    if response.status != 0 {
        // System call failed, parse error code and return it.
        let error_code: ErrorCode = ErrorCode::try_from(response.status)?;
        Err(Error::new(error_code, "failed to send data through socket"))
    } else {
        // System call succeeded, parse response.
        match SystemCallMessage::try_from_bytes(response.payload) {
            Ok(message) => match message.kind() {
                SystemCallMessageKind::SendSocketResponse => {
                    let response: SendSocketResponse =
                        SendSocketResponse::from_bytes(message.payload);
                    Ok(response.count as usize)
                },
                _ => Err(Error::new(ErrorCode::InvalidMessage, "unexpected message header")),
            },
            Err(_) => Err(Error::new(ErrorCode::InvalidMessage, "invalid response")),
        }
    }
}
