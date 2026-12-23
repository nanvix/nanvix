// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Client side of the record locks of `fcntl()` and of `lockf()`, which the VFS daemon keeps.
//!
//! The daemon locks the file of a descriptor of its table, so a request names the descriptor by its
//! number. The daemon takes the range of a lock from the start of the file or from the offset of the
//! descriptor; a range from the end of the file is turned into one from its start, with the size
//! that `fstat()` reports. A request of `F_SETLKW` that may wait for its lock (see
//! [`RecordLockRequest::waits()`]) is parked in the daemon as a blocking `flock()` is: the daemon
//! grants the lock, or fails the request, with an empty transfer followed by its response, so the
//! thread blocks in a tagged pull, which the kernel interrupts on signals and restarts under
//! `SA_RESTART`. An interrupted request is cancelled, unless the daemon answered it first. The
//! daemon answers the other requests at once.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    fcntl::message::{
        RecordLockRequest,
        RecordLockResponse,
    },
    rpc::SignalMaskGuard,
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
        RequestIdentifier,
        RequestToken,
    },
    pm::ThreadIdentifier,
};
use ::sysapi::{
    fcntl::{
        file_control_request::{
            F_GETLK,
            F_SETLK,
            F_SETLKW,
        },
        file_lock_type::{
            F_UNLCK,
            F_WRLCK,
        },
        flock,
    },
    ffi::{
        c_int,
        c_short,
    },
    sys_stat::stat,
    sys_types::off_t,
    unistd::{
        file_seek::{
            SEEK_CUR,
            SEEK_END,
            SEEK_SET,
        },
        lockf_command::{
            F_LOCK,
            F_TEST,
            F_TLOCK,
            F_ULOCK,
        },
    },
};

//==================================================================================================
// Constants
//==================================================================================================

/// Origin of the ranges that start from the start of the file.
// `SEEK_SET` is zero, which a `c_short` holds.
const FROM_START: c_short = SEEK_SET as c_short;

/// Origin of the ranges that start from the offset of the descriptor.
// `SEEK_CUR` is one, which a `c_short` holds.
const FROM_OFFSET: c_short = SEEK_CUR as c_short;

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Applies the record lock command `command` (`F_GETLK`, `F_SETLK`, or `F_SETLKW`) with `lock` to
/// the file of descriptor `fd`. For `F_GETLK`, `lock` gets the lock of another process that
/// conflicts with it and starts first, or the type `F_UNLCK` if there is none.
///
/// # Errors
///
/// - [`ErrorCode::BadFile`]: `fd` is not an open descriptor, or the lock is a read lock and `fd` is
///   not open for reading, or a write lock and `fd` is not open for writing.
/// - [`ErrorCode::InvalidArgument`]: The command, the type of the lock, or the origin of its range
///   is invalid, or the range starts before the start of the file.
/// - [`ErrorCode::ValueOverflow`]: The range starts or ends past the largest offset.
/// - [`ErrorCode::TryAgain`]: The lock conflicts with the lock of another process, and the command
///   is `F_SETLK`.
/// - [`ErrorCode::Deadlock`]: Waiting for the lock would deadlock.
/// - [`ErrorCode::Interrupted`]: A caught signal interrupted the wait for the lock.
/// - [`ErrorCode::LockNotAvailable`]: The system holds as many locks as it may, or the thread waits
///   for too many requests already.
/// - [`ErrorCode::OperationNotSupported`]: The file of `fd` cannot be locked.
pub fn record_lock(fd: c_int, command: c_int, lock: &mut flock) -> Result<(), Error> {
    if !matches!(command, F_GETLK | F_SETLK | F_SETLKW) {
        return Err(Error::new(ErrorCode::InvalidArgument, "invalid record lock command"));
    }
    let request: flock = from_start_or_offset(fd, lock)?;
    let tid: ThreadIdentifier = ::sys::kcall::pm::__kcall_gettid()?;
    let kind: SystemCallMessageKind = SystemCallMessageKind::RecordLockRequest;
    let none: RequestIdentifier = RequestIdentifier::NONE;
    let response: Message = if !RecordLockRequest::waits(command, request.l_type) {
        let mut message: Message = RecordLockRequest::build(tid, kind, fd, command, &request, none);
        let token: RequestToken = crate::rpc::send_request(&mut message)?;
        crate::rpc::recv_response(&token)?
    } else {
        // Keep the signals that the thread could catch blocked until the kernel registers the pull
        // that waits for the grant, so that a signal that arrives meanwhile still interrupts the
        // wait.
        let mut initial_epoch: Option<u32> = None;
        let signal_mask: SignalMaskGuard = SignalMaskGuard::block_all_since(&mut initial_epoch)?;
        let mut message: Message = RecordLockRequest::build(tid, kind, fd, command, &request, none);
        let token: RequestToken = crate::rpc::send_request(&mut message)?;
        let mut grant: [u8; 1] = [0];
        let cancel = || cancel_lock(tid, token.identifier());
        // SAFETY: `grant` is valid for writes of its length.
        unsafe {
            crate::rpc::wait_parked(
                &token,
                grant.as_mut_ptr(),
                grant.len(),
                Some(signal_mask),
                &mut initial_epoch,
                None,
                cancel,
            )
        }?;
        crate::rpc::recv_response(&token)?
    };
    let reported: flock =
        parse_response(&response, SystemCallMessageKind::RecordLockResponse)?.lock();
    if command == F_GETLK {
        // POSIX leaves the request as it was but its type if no lock conflicts with it.
        match reported.l_type {
            F_UNLCK => lock.l_type = F_UNLCK,
            _ => *lock = reported,
        }
    }
    Ok(())
}

/// Applies the `lockf()` command `command` (`F_LOCK`, `F_TLOCK`, `F_ULOCK`, or `F_TEST`) to `len`
/// bytes of the file of descriptor `fd` from its offset, as a write lock of `fcntl()`: a positive
/// length counts the bytes from the offset on, a negative one the bytes before it, and zero all the
/// bytes to the end of the file, however far it grows.
///
/// # Errors
///
/// - [`ErrorCode::PermissionDenied`]: The command is `F_TEST`, and another process locks a byte of
///   the range.
/// - [`ErrorCode::InvalidArgument`]: The command is invalid.
/// - Any error of [`record_lock()`].
pub fn lockf(fd: c_int, command: c_int, len: off_t) -> Result<(), Error> {
    let mut lock: flock = flock {
        l_type: F_WRLCK,
        l_whence: FROM_OFFSET,
        l_start: 0,
        l_len: len,
        l_pid: 0,
    };
    match command {
        F_LOCK => record_lock(fd, F_SETLKW, &mut lock),
        F_TLOCK => record_lock(fd, F_SETLK, &mut lock),
        F_ULOCK => {
            lock.l_type = F_UNLCK;
            record_lock(fd, F_SETLK, &mut lock)
        },
        // A write lock conflicts with every lock of another process.
        F_TEST => match record_lock(fd, F_GETLK, &mut lock) {
            Ok(()) if lock.l_type == F_UNLCK => Ok(()),
            Ok(()) => Err(Error::new(ErrorCode::PermissionDenied, "section is locked")),
            Err(error) => Err(error),
        },
        _ => Err(Error::new(ErrorCode::InvalidArgument, "invalid lockf() command")),
    }
}

/// Returns `lock` with its range from the start of the file if it starts from the end of the file,
/// whose size `fstat()` reports, and as it is otherwise.
///
/// # Errors
///
/// - [`ErrorCode::ValueOverflow`]: The range starts past the largest offset.
/// - Any error of `fstat()`.
fn from_start_or_offset(fd: c_int, lock: &flock) -> Result<flock, Error> {
    if c_int::from(lock.l_whence) != SEEK_END {
        return Ok(*lock);
    }
    let mut status: stat = stat::default();
    crate::sys::stat::fstat(fd, &mut status)?;
    let start: off_t = status
        .st_size
        .checked_add(lock.l_start)
        .ok_or_else(|| Error::new(ErrorCode::ValueOverflow, "range starts past the last offset"))?;
    Ok(flock {
        l_whence: FROM_START,
        l_start: start,
        ..*lock
    })
}

/// Cancels the request `target`, and returns whether the daemon still had it waiting.
fn cancel_lock(tid: ThreadIdentifier, target: RequestIdentifier) -> Result<bool, Error> {
    let kind: SystemCallMessageKind = SystemCallMessageKind::RecordLockCancelRequest;
    let mut request: Message =
        RecordLockRequest::build(tid, kind, -1, F_SETLKW, &flock::default(), target);
    let token: RequestToken = crate::rpc::send_request(&mut request)?;
    let response: Message = crate::rpc::recv_response(&token)?;
    Ok(parse_response(&response, SystemCallMessageKind::RecordLockCancelResponse)?.waited())
}

/// Returns the response of kind `expected` that `response` carries, or the error that it reports.
fn parse_response(
    response: &Message,
    expected: SystemCallMessageKind,
) -> Result<RecordLockResponse, Error> {
    let status: i32 = response.status;
    if status != 0 {
        let code: ErrorCode = ErrorCode::try_from(status).unwrap_or(ErrorCode::InvalidMessage);
        return Err(Error::new(code, "record lock failed"));
    }
    let message: SystemCallMessage = SystemCallMessage::try_from_bytes(response.payload)?;
    if message.kind() != expected {
        return Err(Error::new(ErrorCode::InvalidMessage, "unexpected record lock response"));
    }
    Ok(RecordLockResponse::from_bytes(message.payload))
}
