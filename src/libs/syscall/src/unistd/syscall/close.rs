// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    unistd::message::{
        CloseRequest,
        CloseResponse,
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

//==================================================================================================
// Enumerations
//==================================================================================================

/// Who closes a descriptor, which tells how [`close_with()`] ends the asynchronous I/O requests on
/// it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Closer {
    /// The program, through [`close()`], which waits for the request that the worker runs on the
    /// descriptor without interruption.
    Program,
    /// The program, through `close()` of the C library, which is a cancellation point: a
    /// cancellation request that the calling thread must act upon ends the wait for the request
    /// that the worker runs on the descriptor, which then stays open.
    CancellableProgram,
    /// The C library, which holds the descriptor for its own use (see [`close_internal()`]).
    Library,
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

pub fn close(fd: i32) -> Result<(), Error> {
    close_with(fd, Closer::Program)
}

/// Closes the descriptor `fd`, which the C library holds for its own use, as [`close()`] does, but
/// without ending the asynchronous I/O requests on its number, which no request names, nor giving up
/// the record locks of the process on its file, as the program closes no descriptor of the file.
/// The C library closes with it the duplicates of the descriptors of requests.
pub(crate) fn close_internal(fd: i32) -> Result<(), Error> {
    close_with(fd, Closer::Library)
}

/// Closes the descriptor `fd` for `closer`, after it ends the asynchronous I/O requests on it once,
/// unless the C library holds it for its own use: a request that another thread queues on the
/// descriptor meanwhile completes through its duplicate of the descriptor.
fn close_with(fd: i32, closer: Closer) -> Result<(), Error> {
    use crate::{
        close_route::{
            close_target,
            CloseTarget,
        },
        fdtable::resolve_result,
    };
    let result: Result<(), Error> = match resolve_result(fd)? {
        Some(res) => {
            // End the asynchronous I/O requests on the descriptor first: cancel the queued ones, and
            // wait for the one that runs.
            if closer != Closer::Library {
                crate::aio::end_requests(fd, closer == Closer::CancellableProgram)?;
            }
            let flags: u32 = if closer == Closer::Library {
                CloseRequest::KEEP_RECORD_LOCKS
            } else {
                0
            };
            let target: CloseTarget = close_target(fd, res);
            close_ipc(
                target.fd,
                flags,
                target.destination,
                target.message_type,
                target.tolerate_missing_backend,
            )
        },
        // Unknown fd: no handler available.
        None => {
            ::syslog::warn!("close(): bad file descriptor fd={fd}");
            Err(Error::new(ErrorCode::BadFile, "bad file descriptor"))
        },
    };
    // Drop any cached resolution once the descriptor is gone, so a number later reused by a
    // different backend is never answered from a stale entry. Only a successful close frees the
    // descriptor; a failed close leaves it open, so its resolution stays valid.
    if result.is_ok() {
        crate::fdtable::invalidate(fd);
    }
    result
}
/// Forwards a `close` request with `flags` (see [`CloseRequest::flags`]) via IPC to the given
/// destination.
///
/// When `tolerate_missing_backend` is set, a failure to deliver the request (no such backend
/// process) is reported as success rather than an error. This is used for console descriptors,
/// which own no local resource: when no guest vfsd is available there is no flat-table slot to
/// release, so closing one is a no-op. The backend's own response is always honored, so a genuine
/// error returned by a reachable backend still propagates.
fn close_ipc(
    fd: i32,
    flags: u32,
    destination: ProcessIdentifier,
    message_type: MessageType,
    tolerate_missing_backend: bool,
) -> Result<(), Error> {
    let tid: ThreadIdentifier = match ::sys::kcall::pm::__kcall_gettid() {
        Ok(tid) => tid,
        Err(error) => {
            return if tolerate_missing_backend {
                Ok(())
            } else {
                Err(error)
            }
        },
    };

    // Build request and send it.
    let mut request: Message =
        CloseRequest::build_with_flags(tid, fd, flags, destination, message_type);
    let token: RequestToken = match crate::rpc::send_request(&mut request) {
        Ok(token) => token,
        Err(error) => {
            return if tolerate_missing_backend {
                Ok(())
            } else {
                Err(error)
            };
        },
    };

    // Receive response.
    let response: Message = crate::rpc::recv_response(&token)?;

    // Check whether system call succeeded or not.
    if response.status != 0 {
        let error_code: ErrorCode = ErrorCode::try_from(response.status)?;
        ::syslog::warn!("close(): failed (error={})", error_code);
        Err(Error::new(error_code, "close() failed"))
    } else {
        match SystemCallMessage::try_from_bytes(response.payload) {
            Ok(message) => match message.kind() {
                SystemCallMessageKind::CloseResponse => {
                    let _: CloseResponse = CloseResponse::from_bytes(message.payload);
                    Ok(())
                },
                _ => Err(Error::new(ErrorCode::InvalidMessage, "unexpected message header")),
            },
            _ => Err(Error::new(ErrorCode::InvalidMessage, "invalid message")),
        }
    }
}
pub mod bindings {
    use crate::errno::__errno_location;
    use ::sys::error::Error;
    use ::sysapi::ffi::c_int;
    use ::syslog::trace_syscall;

    ///
    /// # Description
    ///
    /// Closes the file descriptor `fd`. This is a cancellation point, at which a canceled caller
    /// leaves `fd` open: the call acts upon a cancellation request only before it asks the owner of
    /// `fd` to close it, and then waits for the answer without interruption.
    ///
    /// # Parameters
    ///
    /// - `fd`: File descriptor to close.
    ///
    /// # Returns
    ///
    /// On success, `0` is returned. On failure, `-1` is returned and `errno` is set to indicate the
    /// error.
    ///
    #[unsafe(no_mangle)]
    #[trace_syscall]
    pub extern "C" fn close(fd: c_int) -> c_int {
        crate::pthread::testcancel();
        // A cancellation request also ends the wait for the asynchronous I/O request on `fd`, whose
        // requests `close()` ends once, so that those that other threads queue meanwhile complete.
        let result: Result<(), Error> = super::close_with(fd, super::Closer::CancellableProgram);
        match crate::pthread::testcancel_if_interrupted(result) {
            Ok(()) => 0,
            Err(error) => {
                ::syslog::warn!("close(): failed ({:?})", error);
                unsafe {
                    *__errno_location() = error.code.get();
                }
                -1
            },
        }
    }
}
