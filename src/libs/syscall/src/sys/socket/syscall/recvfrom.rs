// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use super::receive::Part;
use crate::{
    sys::socket::{
        message::{
            ReceiveFromSocketRequest,
            ReceiveFromSocketResponse,
        },
        SocketAddr,
        SocketAddress,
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

///
/// # Description
///
/// Receives a datagram on a socket and reports the source address.
///
/// # Parameters
///
/// - `sockfd`: File descriptor of the socket.
/// - `buffer`: Buffer that stores the received message.
/// - `flags`: Type of message reception.
///
/// # Returns
///
/// On success, a tuple with the number of bytes received and the source address is returned. On
/// error, an error is returned.
///
pub fn recvfrom(
    sockfd: c_int,
    buffer: &mut [u8],
    flags: c_int,
) -> Result<(usize, SocketAddr), Error> {
    // SAFETY: `buffer` is valid for writes of `buffer.len()` bytes.
    unsafe { recvfrom_raw(sockfd, buffer.as_mut_ptr(), buffer.len(), flags) }
}

///
/// # Description
///
/// Receives a datagram on a socket into the `len` bytes at `buffer`, and reports the source
/// address, as [`recvfrom()`] does. The buffer may be uninitialized, as the bytes that a C caller
/// passes to `recvfrom()` may be.
///
/// # Parameters
///
/// - `sockfd`: File descriptor of the socket.
/// - `buffer`: Start of the buffer that stores the received message.
/// - `len`: Length of the buffer, in bytes.
/// - `flags`: Type of message reception.
///
/// # Returns
///
/// On success, a tuple with the number of bytes received and the source address is returned. On
/// error, an error is returned.
///
/// # Safety
///
/// `buffer` must be valid for writes of `len` bytes until the call returns.
///
pub unsafe fn recvfrom_raw(
    sockfd: c_int,
    buffer: *mut u8,
    len: usize,
    flags: c_int,
) -> Result<(usize, SocketAddr), Error> {
    let tid: ThreadIdentifier = ::sys::kcall::pm::__kcall_gettid()?;

    // Address networkd by the descriptor it assigned: the caller passes a flat descriptor.
    let sockfd: c_int = crate::fdtable::resolve_socket(sockfd, "recvfrom")?;

    // Check if count is invalid.
    if len == 0 {
        return Err(Error::new(ErrorCode::InvalidArgument, "buffer length is zero"));
    }

    // A datagram cannot be reassembled across transfers, so cap the request at a single
    // scatter/gather pull.
    let recv_len: usize = cmp::min(ReceiveFromSocketResponse::MAX_DATA_SIZE, len);

    // SAFETY: the caller guarantees that `buffer` is valid for writes of `len` bytes.
    let (count, source): (usize, SocketAddress) = unsafe {
        super::receive::receive(tid, sockfd, buffer, len, flags, |part, rest, flags, continues| {
            // `receive()` passes a part of the buffer, which is valid for writes of `rest` bytes.
            recvfrom_once(tid, sockfd, part, cmp::min(rest, recv_len), flags, continues)
        })
    }?;
    // Convert source address.
    let sockaddr: SocketAddr = SocketAddr::try_from(&source)?;
    Ok((count, sockaddr))
}

/// Receives once on the networkd socket `sockfd` into the `recv_len` bytes at `buffer`, with
/// `flags`, which do not let networkd wait, while the caller blocks signals, so that no signal
/// interrupts the transfer: `continues` tells whether the receive continues an earlier one with
/// `MSG_WAITALL` (see [`super::receive`]).
///
/// # Safety
///
/// `buffer` must be valid for writes of `recv_len` bytes until the call returns.
unsafe fn recvfrom_once(
    tid: ThreadIdentifier,
    sockfd: c_int,
    buffer: *mut u8,
    recv_len: usize,
    flags: c_int,
    continues: bool,
) -> Result<Part<SocketAddress>, Error> {
    // Build metadata-only request and send it via IPC message.
    let mut request: Message =
        ReceiveFromSocketRequest::build(tid, sockfd, recv_len as u32, flags, continues);
    let token: RequestToken = crate::rpc::send_request(&mut request)?;

    // Pull the datagram payload via data chunk transfer.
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
                SystemCallMessageKind::ReceiveFromSocketResponse => {
                    let response: ReceiveFromSocketResponse =
                        ReceiveFromSocketResponse::from_bytes(message.payload);

                    let count: usize = response.count as usize;

                    // Validate the reported count against the requested length to avoid
                    // out-of-bounds slicing on a malformed or buggy response.
                    if count > recv_len {
                        return Err(Error::new(
                            ErrorCode::InvalidMessage,
                            "response count exceeds requested length",
                        ));
                    }

                    // The bulk data was already delivered into the user buffer by the pull above,
                    // so the metadata count must match the bytes actually pulled.
                    if count != bytes_pulled {
                        return Err(Error::new(
                            ErrorCode::InvalidMessage,
                            "response count does not match bytes pulled",
                        ));
                    }

                    Ok(Part {
                        count,
                        more: response.more(),
                        source: response.address()?,
                    })
                },
                _ => Err(Error::new(ErrorCode::InvalidMessage, "unexpected message header")),
            },
            Err(_) => Err(Error::new(ErrorCode::InvalidMessage, "invalid response")),
        }
    }
}
