// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use super::{
    cancel::cancel_pipe_operation,
    util::{
        read_chunks,
        ReadReply,
    },
};
use crate::{
    fdtable::Route,
    poll::input_message::{
        ConsoleReadCancel,
        PipeOperation,
    },
    safe::RawFileDescriptor,
    unistd::{
        message::{
            ReadRequest,
            ReadResponse,
        },
        read_backend::ReadBackend,
    },
    SystemCallMessage,
    SystemCallMessageKind,
};
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    ipc::{
        Message,
        MessageType,
        RequestToken,
    },
    pm::{
        ProcessIdentifier,
        ThreadIdentifier,
    },
};
use ::sysapi::{
    sys_types::c_size_t,
    unistd::STDIN_FILENO,
};

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Reads a single chunk from a file descriptor via IKC. Sends a ReadRequest, pulls the chunk data,
/// and receives the ReadResponse.
///
/// # Parameters
///
/// - `tid`: Thread identifier of the calling thread.
/// - `fd`: File descriptor.
/// - `chunk`: Start of the chunk to read into (within the scatter/gather limits).
/// - `len`: Length of the chunk, in bytes.
/// - `backend`: Destination and cancellation policy.
/// - `initial_epoch`: Signal epoch retained across requests in this operation.
///
/// # Returns
///
/// Returns the number of bytes read, whether the backend asked for another request, and whether a
/// signal interrupted the operation. An interruption with no progress returns an error instead.
///
/// # Safety
///
/// `chunk` must be valid for writes of `len` bytes until the call returns.
///
unsafe fn read_chunk(
    tid: ThreadIdentifier,
    fd: RawFileDescriptor,
    chunk: *mut u8,
    len: usize,
    backend: ReadBackend,
    initial_epoch: &mut Option<u32>,
) -> Result<ReadReply, Error> {
    let signal_mask: Option<crate::rpc::SignalMaskGuard> =
        if matches!(backend, ReadBackend::KernelConsole) {
            None
        } else {
            Some(crate::rpc::SignalMaskGuard::block_all_since(initial_epoch)?)
        };

    let (destination, message_type, pull_pid, pull_tid): (
        ProcessIdentifier,
        MessageType,
        ProcessIdentifier,
        ThreadIdentifier,
    ) = match backend {
        ReadBackend::KernelConsole => {
            (crate::HOST_IO, MessageType::Ikc, ProcessIdentifier::KERNEL, ThreadIdentifier::KERNEL)
        },
        ReadBackend::VfsConsole | ReadBackend::Vfs => (
            crate::VFS_DESTINATION,
            crate::VFS_MESSAGE_TYPE,
            crate::VFS_PUSH_PULL_PID,
            crate::VFS_PUSH_PULL_TID,
        ),
    };

    // Send metadata-only ReadRequest via IPC message.
    let mut request: Message =
        ReadRequest::build(tid, fd, len as c_size_t, destination, message_type);
    let token: RequestToken = crate::rpc::send_request(&mut request)?;

    // Pull data via data chunk transfer.
    let mut interrupted: Option<Error> = None;
    // SAFETY: the caller guarantees that `chunk` is valid for writes of `len` bytes.
    let pull_result: Result<usize, Error> = match signal_mask.as_ref() {
        Some(signal_mask) => unsafe {
            ::sys::kcall::ipc::__kcall_pull_tagged_restoring_signals_raw(
                pull_pid,
                pull_tid,
                chunk,
                len,
                token.identifier(),
                signal_mask.previous(),
            )
        },
        None => unsafe {
            ::sys::kcall::ipc::__kcall_pull_tagged_raw(
                pull_pid,
                pull_tid,
                chunk,
                len,
                token.identifier(),
            )
        },
    };
    drop(signal_mask);
    let bytes_pulled: Option<usize> = match pull_result {
        Ok(bytes_pulled) => Some(bytes_pulled),
        Err(error) if error.code == ErrorCode::Interrupted => {
            let cancelled: bool = match backend {
                ReadBackend::KernelConsole => return Err(error),
                ReadBackend::VfsConsole => cancel_console_read(tid, token.identifier())?,
                ReadBackend::Vfs => {
                    cancel_pipe_operation(tid, fd, PipeOperation::Read, token.identifier())?
                        .is_some()
                },
            };
            if cancelled {
                return Err(error);
            }
            interrupted = Some(error);
            None
        },
        Err(error) => return Err(error),
    };

    // Receive response metadata (count, status). Once the bulk transfer completed, always drain the
    // matching response so a caught signal cannot leave stale metadata in this thread's mailbox.
    let response: Message = loop {
        match crate::rpc::recv_response_interruptible(&token) {
            Ok(response) => break response,
            Err(error) if error.code == ErrorCode::Interrupted => {
                interrupted.get_or_insert(error);
            },
            Err(error) => return Err(error),
        }
    };

    // Check whether system call succeeded or not.
    if response.status != 0 {
        if let Some(error) = interrupted {
            return Err(error);
        }
        ::syslog::warn!(
            "read_chunk(): failed (fd={:?}, chunk.len={:?}, error_code={:?})",
            fd,
            len,
            { response.status }
        );

        match ErrorCode::try_from(response.status) {
            Ok(error_code) => return Err(Error::new(error_code, "read() failed")),
            Err(error) => {
                ::syslog::warn!(
                    "read_chunk(): failed (fd={:?}, chunk.len={:?}, error_code={:?})",
                    fd,
                    len,
                    error
                );
                return Err(Error::new(ErrorCode::TryAgain, "read() failed"));
            },
        }
    }

    // Parse response.
    let message: SystemCallMessage = SystemCallMessage::try_from_bytes(response.payload)?;
    match message.kind() {
        SystemCallMessageKind::ReadResponse => {
            let resp: ReadResponse = ReadResponse::from_bytes(message.payload);
            let count: i32 = resp.count;

            // Guard against a negative count that would wrap when cast to usize.
            if count < 0 {
                ::syslog::warn!(
                    "read_chunk(): backend returned negative count (fd={:?}, count={:?})",
                    fd,
                    count
                );
                return Err(Error::new(
                    ErrorCode::InvalidMessage,
                    "read response count is negative",
                ));
            }

            // Sanity-check: the number of bytes reported by the backend should match the bytes
            // actually pulled via the data chunk transfer. When the transfer never completed, a
            // positive count would report bytes that never reached the caller's buffer.
            match bytes_pulled {
                Some(bytes_pulled) if (count as usize) != bytes_pulled => {
                    ::syslog::warn!(
                        "read_chunk(): byte count mismatch (resp.count={:?}, bytes_pulled={:?})",
                        count,
                        bytes_pulled
                    );
                    return Err(Error::new(
                        ErrorCode::InvalidMessage,
                        "read response count does not match bytes pulled",
                    ));
                },
                None if count != 0 => {
                    ::syslog::warn!(
                        "read_chunk(): response reports data without a completed transfer \
                         (resp.count={:?})",
                        count
                    );
                    return Err(Error::new(
                        ErrorCode::InvalidMessage,
                        "read response reports data that was never transferred",
                    ));
                },
                _ => {},
            }

            if count == 0 {
                if let Some(error) = interrupted {
                    return Err(error);
                }
            }

            Ok(ReadReply {
                count: count as usize,
                more: resp.more(),
                interrupted: interrupted.is_some(),
            })
        },
        header => {
            ::syslog::warn!(
                "read_chunk(): failed to parse response (fd={:?}, chunk.len={:?}, header={:?})",
                fd,
                len,
                header
            );
            Err(Error::new(ErrorCode::InvalidMessage, "read() failed"))
        },
    }
}

/// Cancels this thread's parked VFSD console read and drains the acknowledgement.
fn cancel_console_read(
    tid: ThreadIdentifier,
    request_id: ::sys::ipc::RequestIdentifier,
) -> Result<bool, Error> {
    let mut request: Message = ConsoleReadCancel::build_request(tid, request_id);
    let token: RequestToken = crate::rpc::send_request(&mut request)?;

    loop {
        let response: Message = match crate::rpc::recv_response_interruptible(&token) {
            Ok(response) => response,
            Err(error) if error.code == ErrorCode::Interrupted => continue,
            Err(error) => return Err(error),
        };
        let source: ::sys::ipc::MessageSender = response.source;
        if source.pid != ProcessIdentifier::VFSD {
            return Err(Error::new(
                ErrorCode::InvalidMessage,
                "console read cancellation returned an invalid sender",
            ));
        }
        if response.status != 0 {
            return Err(Error::new(
                ErrorCode::try_from(response.status)?,
                "console read cancellation failed",
            ));
        }
        let response: SystemCallMessage = SystemCallMessage::try_from_bytes(response.payload)?;
        let header: SystemCallMessageKind = response.kind();
        if header != SystemCallMessageKind::ConsoleReadCancelResponse {
            return Err(Error::new(
                ErrorCode::InvalidMessage,
                "unexpected console read cancellation response",
            ));
        }
        return Ok(ConsoleReadCancel::cancelled(&response.payload));
    }
}

///
/// # Description
///
/// Reads data from a file descriptor.
///
/// # Parameters
///
/// - `fd`: File descriptor.
/// - `buffer`: Buffer to read into.
///
/// # Returns
///
/// Upon successful completion, `read()` returns the number of bytes read. A regular file is read
/// until the buffer is full or the file ends, and a stream returns the bytes available. A caught
/// signal or an error ends the read with the count already transferred, or returns `Interrupted` or
/// the error if no bytes were transferred.
///
pub fn read(fd: RawFileDescriptor, buffer: &mut [u8]) -> Result<c_size_t, Error> {
    // SAFETY: `buffer` is valid for writes of `buffer.len()` bytes.
    unsafe { read_raw(fd, buffer.as_mut_ptr(), buffer.len()) }
}

///
/// # Description
///
/// Reads data from a file descriptor into the `len` bytes at `buffer`, as [`read()`] does. The
/// buffer may be uninitialized, as the bytes that a C caller passes to `read()` may be.
///
/// # Parameters
///
/// - `fd`: File descriptor.
/// - `buffer`: Start of the buffer to read into.
/// - `len`: Length of the buffer, in bytes.
///
/// # Returns
///
/// See [`read()`].
///
/// # Safety
///
/// `buffer` must be valid for writes of `len` bytes until the call returns.
///
pub unsafe fn read_raw(
    fd: RawFileDescriptor,
    buffer: *mut u8,
    len: usize,
) -> Result<c_size_t, Error> {
    // Skip logging for stdin to avoid spamming the output.
    if fd != STDIN_FILENO {
        ::syslog::trace!("read(): fd={:?}, buffer.len={:?}", fd, len);
    }

    // Route by the descriptor's resolved backend so flat descriptors are dispatched through vfsd's
    // authoritative table.
    use crate::fdtable::{
        resolve_console,
        resolve_result,
        ConsoleLookup,
    };
    // SAFETY: the caller guarantees that `buffer` is valid for writes of `len` bytes, as each call to
    // `read_ipc()` below requires.
    match resolve_console(fd)? {
        // When vfsd owns the console slot, use the flat descriptor so vfsd can apply the shared
        // terminal line discipline. In direct-ELF runs without vfsd, keep the historical direct
        // kernel-console path.
        ConsoleLookup::Console {
            backend_fd: STDIN_FILENO,
            via_vfsd,
        } => {
            if via_vfsd {
                unsafe { read_ipc(fd, buffer, len, ReadBackend::VfsConsole) }
            } else {
                unsafe { read_ipc(STDIN_FILENO, buffer, len, ReadBackend::KernelConsole) }
            }
        },
        ConsoleLookup::Console { .. } | ConsoleLookup::BadFile => {
            ::syslog::warn!("read(): bad file descriptor fd={fd}");
            Err(Error::new(ErrorCode::BadFile, "read: bad file descriptor"))
        },
        ConsoleLookup::Other => match resolve_result(fd)? {
            // VFS-backed descriptors go to vfsd.
            Some(res) if matches!(res.route, Route::Vfs | Route::Terminal | Route::Pty) => unsafe {
                read_ipc(res.backend_fd, buffer, len, ReadBackend::try_from(res.route)?)
            },
            // A socket reads as `recv()` with no flags does, as POSIX specifies, but an empty read
            // returns zero, as it does on other descriptors.
            Some(res) if res.route == Route::Socket => {
                let received: usize = match len {
                    0 => 0,
                    // SAFETY: the caller guarantees that `buffer` is valid for writes of `len` bytes.
                    _ => unsafe { crate::sys::socket::syscall::recv_raw(fd, buffer, len, 0) }?,
                };
                c_size_t::try_from(received)
                    .map_err(|_| Error::new(ErrorCode::ValueOutOfRange, "read: count out of range"))
            },
            // stdout/stderr and unroutable descriptors are not readable here.
            _ => {
                ::syslog::warn!("read(): bad file descriptor fd={fd}");
                Err(Error::new(ErrorCode::BadFile, "read: bad file descriptor"))
            },
        },
    }
}

/// Forwards a `read` request via IPC, splitting the buffer into scatter/gather chunks.
///
/// A regular file is read until the buffer is full or the file ends, while a stream returns the
/// bytes available after a single request (see [`read_chunks`]).
///
/// # Safety
///
/// `buffer` must be valid for writes of `len` bytes until the call returns.
unsafe fn read_ipc(
    fd: RawFileDescriptor,
    buffer: *mut u8,
    len: usize,
    backend: ReadBackend,
) -> Result<c_size_t, Error> {
    let tid: ThreadIdentifier = ::sys::kcall::pm::__kcall_gettid()?;
    let mut initial_epoch: Option<u32> = None;
    let ptr: usize = buffer as usize;

    let total_read: usize = read_chunks(ptr, len, |offset, size| {
        // SAFETY: `read_chunks()` passes chunks that lie within the `len` bytes at `buffer`, which
        // the caller guarantees to be valid for writes.
        let chunk: *mut u8 = unsafe { buffer.add(offset) };
        super::util::retry_while_in_progress(|| unsafe {
            read_chunk(tid, fd, chunk, size, backend, &mut initial_epoch)
        })
    })?;

    Ok(total_read as c_size_t)
}
