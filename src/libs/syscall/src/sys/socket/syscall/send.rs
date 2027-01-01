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
use ::alloc::vec::Vec;
use ::core::{
    cmp,
    mem::MaybeUninit,
    slice,
};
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
    sys_uio::iovec,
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
/// was installed with `SA_RESTART` and the socket has no send timeout, which resumes the wait. A
/// stream socket may send fewer bytes than the buffer holds, at most a page, while a datagram
/// socket sends the whole buffer as one datagram, or fails with `MessageTooLong` if it is too large
/// for a single message.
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
    let vector: [iovec; 1] = [iovec {
        iov_base: buffer.cast_mut(),
        iov_len: len,
    }];
    // SAFETY: the caller guarantees that `buffer` is valid for reads of `len` bytes.
    unsafe { send_vector_raw(sockfd, &vector, flags) }
}

///
/// # Description
///
/// Sends the buffers of `vector`, in order, as a single message on a connected socket, as
/// [`send_raw()`] sends their concatenation: `writev()` sends through it. A request carries the
/// bytes that it sends from the first buffer if that buffer holds them all, and gathers them
/// otherwise, at most a page for a stream socket, which may send no more, and the whole message for
/// a datagram socket.
///
/// # Parameters
///
/// - `sockfd`: File descriptor of the socket.
/// - `vector`: Buffers that hold the message to send, in order.
/// - `flags`: Type of message transmission.
///
/// # Returns
///
/// See [`send()`].
///
/// # Safety
///
/// The buffers of `vector` must be valid for reads of their lengths until the call returns.
///
pub unsafe fn send_vector_raw(
    sockfd: c_int,
    vector: &[iovec],
    flags: c_int,
) -> Result<usize, Error> {
    let tid: ThreadIdentifier = ::sys::kcall::pm::__kcall_gettid()?;

    // Address networkd by the descriptor it assigned: the caller passes a flat descriptor.
    let sockfd: c_int = crate::fdtable::resolve_socket(sockfd, "send")?;

    // Check if count is invalid.
    let len: usize = vector
        .iter()
        .fold(0, |len: usize, buffer: &iovec| len.saturating_add(buffer.iov_len));
    if len == 0 {
        return Err(Error::new(ErrorCode::InvalidArgument, "buffer length is zero"));
    }

    // The payload travels out-of-band via a scatter/gather push, so cap the request at one page.
    // A stream socket may transfer fewer bytes than requested, so the caller is expected to
    // resubmit the remainder on a short send. A datagram socket sends a datagram all at once, so
    // networkd refuses one whose payload is not the whole message, which is then sent whole, as
    // `sendto()` sends one, if a single scatter/gather push carries it.
    let length: u32 = u32::try_from(len).unwrap_or(u32::MAX);
    let send_len: usize = cmp::min(SendSocketRequest::MAX_DATA_SIZE, len);
    // SAFETY: `send_len` is at most `len`, and the caller guarantees that the buffers of `vector`
    // are valid for reads of their lengths, which add up to `len`.
    match unsafe { send_prefix(tid, sockfd, vector, send_len, length, flags) } {
        Err(error) if (error.code == ErrorCode::MessageTooLong) && (send_len < len) => {
            if len > SendSocketRequest::MAX_DATAGRAM_SIZE {
                let reason: &str = "datagram is too large for a single message";
                ::syslog::warn!("send(): {reason} (sockfd={sockfd}, len={len})");
                return Err(Error::new(ErrorCode::MessageTooLong, reason));
            }
            // SAFETY: the caller guarantees that the buffers of `vector` are valid for reads of
            // their lengths, which add up to `len`.
            unsafe { send_prefix(tid, sockfd, vector, len, length, flags) }
        },
        result => result,
    }
}

/// Sends the first `count` bytes of the buffers of `vector`, of a message of `length` bytes, on the
/// socket that networkd knows as `sockfd`, on behalf of thread `tid`: from the first buffer if it
/// holds them all, and gathered into a new buffer otherwise.
///
/// # Safety
///
/// The buffers of `vector` must be valid for reads of their lengths, which must add up to at least
/// `count` bytes, until the call returns.
unsafe fn send_prefix(
    tid: ThreadIdentifier,
    sockfd: c_int,
    vector: &[iovec],
    count: usize,
    length: u32,
    flags: c_int,
) -> Result<usize, Error> {
    match vector.first() {
        Some(first) if first.iov_len >= count => {
            // SAFETY: the caller guarantees that the first buffer is valid for reads of its length,
            // which is at least `count` bytes.
            unsafe { send_payload(tid, sockfd, first.iov_base.cast_const(), count, length, flags) }
        },
        _ => {
            // SAFETY: the caller guarantees that the buffers of `vector` are valid for reads of
            // their lengths.
            let gathered: Vec<MaybeUninit<u8>> = unsafe { gather(vector, count) };
            // SAFETY: `gathered` is valid for reads of its length.
            unsafe {
                send_payload(
                    tid,
                    sockfd,
                    gathered.as_ptr().cast::<u8>(),
                    gathered.len(),
                    length,
                    flags,
                )
            }
        },
    }
}

/// Copies the first `count` bytes of the buffers of `vector`, in order, or all of them if they hold
/// fewer, into a new buffer. The bytes are copied, but never read, so they may be uninitialized.
///
/// # Safety
///
/// The buffers of `vector` must be valid for reads of their lengths.
unsafe fn gather(vector: &[iovec], count: usize) -> Vec<MaybeUninit<u8>> {
    let mut gathered: Vec<MaybeUninit<u8>> = Vec::with_capacity(count);
    for buffer in vector {
        let chunk: usize = cmp::min(buffer.iov_len, count.saturating_sub(gathered.len()));
        if chunk == 0 {
            continue;
        }
        // SAFETY: the caller guarantees that the buffer is valid for reads of its length, which is
        // at least `chunk` bytes.
        let bytes: &[MaybeUninit<u8>] = unsafe {
            slice::from_raw_parts(buffer.iov_base.cast_const().cast::<MaybeUninit<u8>>(), chunk)
        };
        gathered.extend_from_slice(bytes);
    }
    gathered
}

/// Sends the first `count` bytes at `buffer` of a message of `length` bytes on the socket that
/// networkd knows as `sockfd`, on behalf of thread `tid`, as [`send_raw()`] does.
///
/// # Safety
///
/// `buffer` must be valid for reads of `count` bytes until the call returns.
unsafe fn send_payload(
    tid: ThreadIdentifier,
    sockfd: c_int,
    buffer: *const u8,
    count: usize,
    length: u32,
    flags: c_int,
) -> Result<usize, Error> {
    // Build metadata-only request, send it via IPC message, followed by the payload via data chunk
    // transfer, and receive the response, unless a caught signal cancels the call before it sent
    // any byte.
    let mut request: Message =
        SendSocketRequest::build(tid, sockfd, count as c_size_t, length, flags);
    let timed_out: &[ErrorCode] = super::cancel::send_timed_out(flags);
    // SAFETY: the caller guarantees that `buffer` is valid for reads of `count` bytes.
    let response: Message = unsafe {
        super::cancel::call_with_raw_payload(tid, sockfd, &mut request, buffer, count, timed_out)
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
