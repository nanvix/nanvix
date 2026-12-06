// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use super::{
    cancel::cancel_pipe_operation,
    util::sg_chunk_size,
};
use crate::{
    poll::input_message::PipeOperation,
    safe::RawFileDescriptor,
    unistd::message::{
        WriteRequest,
        WriteResponse,
    },
    SystemCallMessage,
    SystemCallMessageKind,
};
use ::core::time::Duration;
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
    unistd::{
        STDERR_FILENO,
        STDOUT_FILENO,
    },
};

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Maximum time a VFS write waits for its server-side bulk pull.
const BULK_PUSH_TIMEOUT: Duration = Duration::from_secs(1);

/// Maximum number of times a write request that vfsd dropped is submitted again.
///
/// vfsd waits a bounded time for the payload of a write request, and drops the request without a
/// response when that pull times out: the caller was preempted for longer than that wait between
/// sending the request and registering its push, or the request waited behind other work in vfsd
/// for longer than [`BULK_PUSH_TIMEOUT`]. Either way, the push of the caller times out. Each
/// dropped attempt costs the caller [`BULK_PUSH_TIMEOUT`] and vfsd a pull timeout, so a write that
/// vfsd keeps dropping fails with [`ErrorCode::OperationTimedOut`] after four attempts, about four
/// seconds.
const MAX_DROPPED_WRITE_RETRIES: usize = 3;

/// Backend routing and interruption policy for one write operation.
#[derive(Clone, Copy)]
struct WriteBackend {
    destination: ProcessIdentifier,
    message_type: MessageType,
    push_pid: ProcessIdentifier,
    push_tid: ThreadIdentifier,
    cancel_pipe_on_interrupt: bool,
    /// Whether a push that times out means that vfsd dropped the request without accepting any
    /// byte, so that the request may be submitted again.
    resubmit_dropped: bool,
}

///
/// # Description
///
/// Sends a write request for `chunk` and pushes the chunk as its payload.
///
/// # Parameters
///
/// - `tid`: Thread identifier of the calling thread.
/// - `fd`: File descriptor.
/// - `chunk`: Byte slice to write.
/// - `backend`: Destination and cancellation policy.
/// - `initial_epoch`: Signal epoch retained across requests in this operation.
///
/// # Returns
///
/// Returns the token of the request and the outcome of the push. A caught signal delivered since
/// the operation began fails the call with `Interrupted` before any request is sent.
///
fn submit_chunk(
    tid: ThreadIdentifier,
    fd: RawFileDescriptor,
    chunk: &[u8],
    backend: WriteBackend,
    initial_epoch: &mut Option<u32>,
) -> Result<(RequestToken, Result<(), Error>), Error> {
    let signal_mask: Option<crate::rpc::SignalMaskGuard> =
        if backend.push_pid == ProcessIdentifier::KERNEL {
            None
        } else {
            Some(crate::rpc::SignalMaskGuard::block_all_since(initial_epoch)?)
        };

    // Build metadata-only request and send it via IPC message.
    let empty_buf: [u8; WriteRequest::BUFFER_SIZE] = [0u8; WriteRequest::BUFFER_SIZE];
    let mut request: Message = WriteRequest::build(
        tid,
        fd,
        chunk.len() as c_size_t,
        empty_buf,
        backend.destination,
        backend.message_type,
    );
    let token: RequestToken = crate::rpc::send_request(&mut request)?;

    // Push actual data via data chunk transfer.
    let push_result: Result<(), Error> = match signal_mask.as_ref() {
        Some(signal_mask) => ::sys::kcall::ipc::__kcall_push_tagged_restoring_signals_timed(
            backend.push_pid,
            backend.push_tid,
            chunk,
            token.identifier(),
            signal_mask.previous(),
            BULK_PUSH_TIMEOUT,
        ),
        None => ::sys::kcall::ipc::__kcall_push_tagged(
            backend.push_pid,
            backend.push_tid,
            chunk,
            token.identifier(),
        ),
    };
    drop(signal_mask);
    Ok((token, push_result))
}

///
/// # Description
///
/// Writes a single scatter/gather chunk to a file descriptor via IKC. Sends a WriteRequest,
/// pushes the chunk data, and receives the WriteResponse. A request that vfsd dropped without
/// accepting any byte is submitted again, at most [`MAX_DROPPED_WRITE_RETRIES`] times.
///
/// # Parameters
///
/// - `tid`: Thread identifier of the calling thread.
/// - `fd`: File descriptor.
/// - `chunk`: Byte slice to write.
/// - `backend`: Destination and cancellation policy.
/// - `initial_epoch`: Signal epoch retained across requests in this operation.
///
/// # Returns
///
/// Returns the number of bytes written and whether a signal interrupted the operation. An
/// interruption with no progress returns an error instead.
///
fn write_chunk(
    tid: ThreadIdentifier,
    fd: RawFileDescriptor,
    chunk: &[u8],
    backend: WriteBackend,
    initial_epoch: &mut Option<u32>,
) -> Result<(c_size_t, bool), Error> {
    let mut retries: usize = 0;
    let (token, push_result): (RequestToken, Result<(), Error>) = loop {
        let (token, push_result): (RequestToken, Result<(), Error>) =
            submit_chunk(tid, fd, chunk, backend, initial_epoch)?;
        match push_result {
            // The push timed out, so no pull took the payload: the kernel withdraws a push whose
            // wait expires, and a pull matches only a push whose owner still waits. Every write
            // handler of vfsd takes the payload through such a pull, before it touches the
            // descriptor, and drops the request without a response when the pull times out. The
            // pull is tagged with the identifier of this request, and the next attempt pushes with
            // a new one, so vfsd never accepts any byte of this attempt, and submitting the request
            // again cannot duplicate bytes. The next attempt blocks signals again, so a caught
            // signal delivered meanwhile ends the operation instead, as it does between chunks.
            // Non-blocking descriptors are no exception: the dropped attempt never reached the
            // descriptor, and vfsd answers the next one with `TryAgain`, without parking it, if it
            // would block. Only the wait for vfsd to serve the request repeats.
            Err(error)
                if error.code == ErrorCode::OperationTimedOut && backend.resubmit_dropped =>
            {
                if retries == MAX_DROPPED_WRITE_RETRIES {
                    // As before a resubmission, a caught signal delivered while the attempt waited
                    // ends the operation with `Interrupted` instead.
                    drop(crate::rpc::SignalMaskGuard::block_all_since(initial_epoch)?);
                    ::syslog::warn!(
                        "write_chunk(): vfsd dropped every attempt (fd={fd}, attempts={})",
                        retries + 1
                    );
                    return Err(error);
                }
                retries += 1;
                ::syslog::warn!(
                    "write_chunk(): vfsd dropped the request, submitting it again (fd={fd}, \
                     request_id={}, retry={retries})",
                    token.identifier().raw()
                );
            },
            push_result => break (token, push_result),
        }
    };
    match push_result {
        Ok(()) => {},
        Err(error) if error.code == ErrorCode::Interrupted && backend.cancel_pipe_on_interrupt => {
            if let Some(transferred) =
                cancel_pipe_operation(tid, fd, PipeOperation::Write, token.identifier())?
            {
                return cancelled_write_result(transferred, chunk.len(), error);
            }
            return Err(error);
        },
        Err(error) => return Err(error),
    }

    let receive_result: Result<Message, Error> = if backend.cancel_pipe_on_interrupt {
        crate::rpc::recv_response_interruptible_since(&token, initial_epoch)
    } else {
        crate::rpc::recv_response_interruptible(&token)
    };
    let mut interrupted: Option<Error> = None;
    let response: Message = match receive_result {
        Ok(response) => response,
        Err(error) if error.code == ErrorCode::Interrupted => {
            if backend.cancel_pipe_on_interrupt {
                if let Some(transferred) =
                    cancel_pipe_operation(tid, fd, PipeOperation::Write, token.identifier())?
                {
                    return cancelled_write_result(transferred, chunk.len(), error);
                }
            }
            interrupted = Some(error);
            // The bulk push completed and no pipe write remains parked. Drain its response,
            // retaining the interruption so the outer loop does not start another request.
            crate::rpc::recv_response(&token)?
        },
        Err(error) => return Err(error),
    };

    // Check whether system call succeeded or not.
    if response.status != 0 {
        if let Some(error) = interrupted {
            return Err(error);
        }
        ::syslog::warn!(
            "write_chunk(): failed (fd={:?}, chunk.len={:?}, error_code={:?})",
            fd,
            chunk.len(),
            { response.status }
        );

        match ErrorCode::try_from(response.status) {
            Ok(error_code) => return Err(Error::new(error_code, "write() failed")),
            Err(error) => {
                ::syslog::warn!("write_chunk(): failed to convert error code (error={:?})", error);
                return Err(Error::new(ErrorCode::TryAgain, "write() failed"));
            },
        }
    }

    // Parse response.
    let message: SystemCallMessage = SystemCallMessage::try_from_bytes(response.payload)?;
    match message.kind() {
        SystemCallMessageKind::WriteResponse => {
            let response: WriteResponse = WriteResponse::from_bytes(message.payload);
            let count: i32 = response.count;

            if count < 0 {
                ::syslog::warn!(
                    "write_chunk(): backend returned negative count (fd={:?}, count={:?})",
                    fd,
                    count
                );
                return Err(Error::new(
                    ErrorCode::InvalidMessage,
                    "write response count is negative",
                ));
            }

            if (count as usize) > chunk.len() {
                ::syslog::warn!(
                    "write_chunk(): backend returned oversized count (fd={:?}, count={:?}, \
                     chunk.len={:?})",
                    fd,
                    count,
                    chunk.len()
                );
                return Err(Error::new(
                    ErrorCode::InvalidMessage,
                    "write response count exceeds requested chunk length",
                ));
            }

            if count == 0 {
                if let Some(error) = interrupted {
                    return Err(error);
                }
            }
            Ok((count as c_size_t, interrupted.is_some()))
        },
        header => {
            ::syslog::warn!(
                "write_chunk(): failed to parse response (fd={:?}, chunk.len={:?}, header={:?})",
                fd,
                chunk.len(),
                header
            );
            Err(Error::new(ErrorCode::InvalidMessage, "failed to parse response"))
        },
    }
}

/// Reports the bytes accepted before cancellation, rejecting invalid acknowledgement counts.
fn cancelled_write_result(
    transferred: u32,
    requested: usize,
    interruption: Error,
) -> Result<(c_size_t, bool), Error> {
    if transferred as usize > requested {
        ::syslog::warn!(
            "cancelled_write_result(): oversized count (transferred={transferred}, \
             requested={requested})"
        );
        return Err(Error::new(
            ErrorCode::InvalidMessage,
            "cancelled write count exceeds requested chunk length",
        ));
    }
    if transferred == 0 {
        Err(interruption)
    } else {
        Ok((transferred as c_size_t, true))
    }
}

///
/// # Description
///
/// Writes data to a file descriptor.
///
/// # Parameters
///
/// - `fd`: File descriptor.
/// - `buffer`: Buffer to write.
///
/// # Returns
///
/// Upon successful completion, the `write()` system call returns the number of bytes written.
/// A caught signal ends the write with the count already accepted, or `Interrupted` if no bytes
/// were accepted. A request that vfsd dropped without accepting any byte is submitted again, a
/// bounded number of times, before the write fails with `OperationTimedOut`. Otherwise, it returns
/// an error.
///
pub fn write(fd: RawFileDescriptor, buffer: &[u8]) -> Result<c_size_t, Error> {
    // Skip logging for stdout and stderr to avoid spamming the output.
    if fd != STDOUT_FILENO && fd != STDERR_FILENO {
        ::syslog::trace!("write(): fd={:?}, buffer.len={:?}", fd, buffer.len());
    }

    // Route by the descriptor's resolved backend so flat descriptors are dispatched through vfsd's
    // authoritative table.
    use crate::fdtable::{
        resolve_result,
        Route,
    };
    match resolve_result(fd)? {
        // stdout/stderr writes flow directly to the kernel over IKC.
        Some(res)
            if res.route == Route::Console
                && (res.backend_fd == STDOUT_FILENO || res.backend_fd == STDERR_FILENO) =>
        {
            if !buffer.is_empty() {
                notify_terminal_write();
            }
            write_ipc(
                res.backend_fd,
                buffer,
                WriteBackend {
                    destination: crate::HOST_IO,
                    message_type: MessageType::Ikc,
                    push_pid: ProcessIdentifier::KERNEL,
                    push_tid: ThreadIdentifier::KERNEL,
                    cancel_pipe_on_interrupt: false,
                    resubmit_dropped: false,
                },
            )
        },
        // VFS-backed descriptors go to vfsd.
        Some(res) if matches!(res.route, Route::Vfs | Route::Terminal) => write_ipc(
            res.backend_fd,
            buffer,
            WriteBackend {
                destination: crate::VFS_DESTINATION,
                message_type: crate::VFS_MESSAGE_TYPE,
                push_pid: crate::VFS_PUSH_PULL_PID,
                push_tid: crate::VFS_PUSH_PULL_TID,
                cancel_pipe_on_interrupt: true,
                resubmit_dropped: true,
            },
        ),
        // stdin, sockets, and unroutable descriptors are not writable here.
        _ => {
            ::syslog::warn!("write(): bad file descriptor fd={fd}");
            Err(Error::new(ErrorCode::BadFile, "write: fd is not a VFS fd"))
        },
    }
}

/// Notifies the process manager daemon that the calling process wrote to the console.
///
/// Console output bypasses vfsd and flows directly to the kernel, so this self-report is the only
/// path that lets job control raise `SIGTTOU` for background stdout/stderr writes.
fn notify_terminal_write() {
    let caller: ProcessIdentifier = match ::sys::kcall::pm::getpid() {
        Ok(pid) => pid,
        Err(error) => {
            ::syslog::warn!(
                "write(): failed to get caller pid for terminal access (error={:?})",
                error
            );
            return;
        },
    };

    // Single-binary test workloads run as pid 1, which aliases `PROCD` but has no separate process
    // manager daemon to receive this fire-and-forget message. The fixed daemon pid range is not a
    // job-control subject, so skip those writers.
    if i32::from(caller) <= ProcessIdentifier::VFSD_RAW {
        return;
    }

    match ::proc::terminal_access_request(caller, caller, true) {
        Ok(message) => {
            if let Err(error) = ::sys::kcall::ipc::__kcall_send(&message) {
                ::syslog::warn!(
                    "write(): failed to notify terminal write (pid={:?}, error={:?})",
                    caller,
                    error
                );
            }
        },
        Err(error) => {
            ::syslog::warn!(
                "write(): failed to build terminal-write notification (error={:?})",
                error
            );
        },
    }
}

/// Forwards a write request via IPC, splitting the buffer into scatter/gather chunks.
fn write_ipc(
    fd: RawFileDescriptor,
    buffer: &[u8],
    backend: WriteBackend,
) -> Result<c_size_t, Error> {
    let tid: ThreadIdentifier = ::sys::kcall::pm::__kcall_gettid()?;

    let mut total_written: c_size_t = 0;
    let mut offset: usize = 0;
    let mut initial_epoch: Option<u32> = None;

    while offset < buffer.len() {
        let chunk_size: usize =
            sg_chunk_size(buffer[offset..].as_ptr() as usize, buffer.len() - offset);
        let chunk: &[u8] = &buffer[offset..offset + chunk_size];

        let (written, interrupted): (c_size_t, bool) =
            match super::util::retry_while_in_progress(|| {
                write_chunk(tid, fd, chunk, backend, &mut initial_epoch)
            }) {
                Ok(result) => result,
                Err(error) if error.code == ErrorCode::Interrupted && total_written > 0 => break,
                Err(error) => return Err(error),
            };
        total_written += written;
        offset += written as usize;

        // Without a signal, short backend replies still need another request: hostfs caps writes
        // at MAX_INLINE_WRITE_DATA. Stop on interruption or lack of forward progress instead.
        if interrupted || written == 0 {
            break;
        }
    }

    Ok(total_written)
}
