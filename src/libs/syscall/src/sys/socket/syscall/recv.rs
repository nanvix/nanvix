// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use super::receive::Part;
use crate::{
    sys::socket::message::{
        ReceiveSocketRequest,
        ReceiveSocketResponse,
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
    pm::{
        ProcessIdentifier,
        ThreadIdentifier,
    },
};
use ::sysapi::ffi::c_int;

//==================================================================================================
// Standalone Functions
//==================================================================================================

pub fn recv(sockfd: i32, buffer: &mut [u8], flags: c_int) -> Result<usize, Error> {
    // SAFETY: `buffer` is valid for writes of `buffer.len()` bytes.
    unsafe { recv_raw(sockfd, buffer.as_mut_ptr(), buffer.len(), flags) }
}

///
/// # Description
///
/// Receives data on a connected socket into the `len` bytes at `buffer`, as [`recv()`] does. The
/// buffer may be uninitialized, as the bytes that a C caller passes to `recv()` may be.
///
/// # Parameters
///
/// - `sockfd`: File descriptor of the socket.
/// - `buffer`: Start of the buffer that stores the received data.
/// - `len`: Length of the buffer, in bytes.
/// - `flags`: Type of message reception.
///
/// # Returns
///
/// On success, the number of bytes received is returned. On error, an error is returned.
///
/// # Safety
///
/// `buffer` must be valid for writes of `len` bytes until the call returns.
///
pub unsafe fn recv_raw(
    sockfd: i32,
    buffer: *mut u8,
    len: usize,
    flags: c_int,
) -> Result<usize, Error> {
    let tid: ThreadIdentifier = ::sys::kcall::pm::__kcall_gettid()?;

    // Address networkd by the descriptor it assigned: the caller passes a flat descriptor.
    let sockfd: c_int = crate::fdtable::resolve_socket(sockfd, "recv")?;

    // Check if count is invalid.
    if len == 0 {
        return Err(Error::new(ErrorCode::InvalidArgument, "buffer length is zero"));
    }

    // The payload is delivered out-of-band via a single scatter/gather pull, so cap the request at
    // a single round trip.
    let recv_len: usize = cmp::min(ReceiveSocketResponse::MAX_DATA_SIZE, len);

    // SAFETY: the caller guarantees that `buffer` is valid for writes of `len` bytes.
    let received: Result<(usize, ()), Error> = unsafe {
        super::receive::receive(tid, sockfd, buffer, len, flags, |part, rest, flags, continues| {
            // `receive()` passes a part of the buffer, which is valid for writes of `rest` bytes.
            recv_once(tid, sockfd, part, cmp::min(rest, recv_len), flags, continues)
        })
    };
    received.map(|(count, ())| count)
}

/// Receives once on the networkd socket `sockfd` into the `recv_len` bytes at `buffer`, with
/// `flags`, which do not let networkd wait, while the caller blocks signals, so that no signal
/// interrupts the transfer: `continues` tells whether the receive continues an earlier one with
/// `MSG_WAITALL` (see [`super::receive`]).
///
/// # Safety
///
/// `buffer` must be valid for writes of `recv_len` bytes until the call returns.
unsafe fn recv_once(
    tid: ThreadIdentifier,
    sockfd: c_int,
    buffer: *mut u8,
    recv_len: usize,
    flags: c_int,
    continues: bool,
) -> Result<Part<()>, Error> {
    // Build metadata-only request and send it via IPC message.
    let mut request: Message =
        ReceiveSocketRequest::build(tid, sockfd, recv_len as u32, flags, continues);
    let token: RequestToken = crate::rpc::send_request(&mut request)?;

    // Pull the payload via data chunk transfer directly into the user buffer.
    // SAFETY: the caller guarantees that `buffer` is valid for writes of `recv_len` bytes.
    let bytes_pulled: usize = unsafe {
        ::sys::kcall::ipc::__kcall_pull_tagged_raw(
            ProcessIdentifier::KERNEL,
            ThreadIdentifier::KERNEL,
            buffer,
            recv_len,
            token.identifier(),
        )
    }?;

    // Receive response.
    let response: Message = crate::rpc::recv_response(&token)?;

    // Check whether system call succeeded or not.
    if response.status != 0 {
        // System call failed, parse error code and return it.
        let error_code: ErrorCode = ErrorCode::try_from(response.status)?;
        Err(Error::new(error_code, "failed to receive data on socket"))
    } else {
        // System call succeeded, parse response.
        match SystemCallMessage::try_from_bytes(response.payload) {
            Ok(message) => match message.kind() {
                SystemCallMessageKind::ReceiveSocketResponse => {
                    let response: ReceiveSocketResponse =
                        ReceiveSocketResponse::from_bytes(message.payload);

                    let count: usize = response.count as usize;

                    // Validate the reported count against the requested length to avoid
                    // out-of-bounds behavior on a malformed or buggy response.
                    if count > recv_len {
                        return Err(Error::new(
                            ErrorCode::InvalidMessage,
                            "response count exceeds requested length",
                        ));
                    }

                    // The payload was already delivered into the user buffer by the pull above, so
                    // the metadata count must match the bytes actually pulled.
                    if count != bytes_pulled {
                        return Err(Error::new(
                            ErrorCode::InvalidMessage,
                            "response count does not match bytes pulled",
                        ));
                    }

                    Ok(Part {
                        count,
                        more: response.more(),
                        source: (),
                    })
                },
                _ => Err(Error::new(ErrorCode::InvalidMessage, "unexpected message header")),
            },
            Err(_) => Err(Error::new(ErrorCode::InvalidMessage, "invalid response")),
        }
    }
}
