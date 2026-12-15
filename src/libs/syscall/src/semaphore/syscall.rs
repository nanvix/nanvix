// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Client side of the named semaphores, which the VFS daemon keeps.
//!
//! `sem_open()` allocates the `sem_t` of a named semaphore and offers its address to the daemon,
//! which keys the semaphore by that address in the process. If the process has the semaphore open
//! already, the daemon answers with the address of the earlier `sem_t`, and the new one is freed.
//! `sem_close()` frees the `sem_t` once the process releases its last reference. A named `sem_t`
//! only holds the mark of a named semaphore in its `lock`, which no operation writes once a
//! semaphore is initialized, so the library tells the kinds of semaphores apart without a lock.
//!
//! The daemon copies the records of a parent to its child only once the kernel duplicated the
//! parent, so `fork()` keeps the other threads from opening or closing named semaphores until the
//! daemon acknowledged the copy (see [`HandlesGuard`]).
//!
//! `sem_wait()` is parked in the daemon like a blocking pipe read. The daemon grants the semaphore,
//! or fails the wait, with an empty transfer followed by its response, so the waiting thread blocks
//! in a tagged pull, which the kernel bounds with the deadline of `sem_timedwait()` and interrupts
//! on signals. An interrupted or timed-out wait is cancelled, unless the daemon answered it first.

//==================================================================================================
// Imports
//==================================================================================================

use super::message::{
    semaphore_name,
    SemaphoreOpenRequest,
    SemaphoreRequest,
    SemaphoreResponse,
    SemaphoreUnlinkRequest,
};
use crate::{
    message::MessagePartitioner,
    rpc::SignalMaskGuard,
    SystemCallMessage,
    SystemCallMessageKind,
};
use ::alloc::{
    boxed::Box,
    string::ToString,
    vec::Vec,
};
use ::core::{
    ptr,
    sync::atomic::{
        AtomicBool,
        Ordering,
    },
    time::Duration,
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
    time::SystemTime,
};
use ::sysapi::{
    fcntl::file_creation_flags::{
        O_CREAT,
        O_EXCL,
    },
    ffi::{
        c_int,
        c_uint,
    },
    sys_types::sem_t,
};

//==================================================================================================
// Global Variables
//==================================================================================================

/// Lock on the named semaphores that the process has open. See [`HandlesGuard`].
static HANDLES: AtomicBool = AtomicBool::new(false);

//==================================================================================================
// Structures
//==================================================================================================

/// Holds the lock on the named semaphores that the process has open.
///
/// `sem_open()` and `sem_close()` hold it while they change a `sem_t` and its record in the daemon.
/// `fork()` holds it from before the kernel duplicates the process until the daemon acknowledged
/// the copy of the records, so that the child has a `sem_t` for each record that it inherits.
///
/// `sem_open()` and `sem_close()` block the signals that they could catch while they hold the lock,
/// since a handler may call `fork()`, which would wait for the lock forever. `fork()` restores the
/// signal mask of its caller while it waits for the acknowledgement, so a handler that runs then
/// must not call `sem_open()` or `sem_close()`, which are not async-signal-safe anyway.
pub(crate) struct HandlesGuard;

//==================================================================================================
// Implementations
//==================================================================================================

impl HandlesGuard {
    /// Takes the lock, yielding the processor meanwhile.
    pub(crate) fn lock() -> Self {
        while HANDLES
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            if let Err(_error) = ::sys::kcall::sched::__kcall_sched_yield() {
                ::syslog::warn!("lock(): failed to yield ({_error:?})");
            }
        }
        Self
    }
}

impl Drop for HandlesGuard {
    fn drop(&mut self) {
        HANDLES.store(false, Ordering::Release);
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Returns whether `sem` is a named semaphore.
///
/// # Safety
///
/// `sem` must point to a valid `sem_t`.
pub unsafe fn is_named(sem: *const sem_t) -> bool {
    // Other threads may use an unnamed semaphore meanwhile, so read the mark without forming a
    // reference to the semaphore.
    unsafe { ptr::addr_of!((*sem).lock).read() == sem_t::NAMED }
}

/// Opens the named semaphore `name`, creating it with the value `value` if `oflag` has `O_CREAT`.
/// `O_EXCL` with `O_CREAT` fails if the semaphore exists. Other flags are ignored, and so is
/// `value` if the semaphore exists.
pub fn sem_open(name: &str, oflag: c_int, value: c_uint) -> Result<*mut sem_t, Error> {
    let name: &str = semaphore_name(name)?;
    let oflag: c_int = oflag & (O_CREAT | O_EXCL);
    let value: c_uint = if (oflag & O_CREAT) != 0 { value } else { 0 };

    let _signals: SignalMaskGuard = SignalMaskGuard::block_all()?;
    let _handles: HandlesGuard = HandlesGuard::lock();
    let storage: *mut sem_t = Box::into_raw(Box::new(sem_t::named()));
    let request: SemaphoreOpenRequest = SemaphoreOpenRequest {
        oflag,
        value,
        address: storage as usize as u64,
        name: name.to_string(),
    };
    let result: Result<u64, Error> = ::sys::kcall::pm::__kcall_gettid().and_then(|tid| {
        let mut requests: Vec<Message> =
            request.into_parts(tid, crate::VFS_DESTINATION, crate::VFS_MESSAGE_TYPE)?;
        let token: RequestToken = crate::rpc::send_requests(&mut requests)?;
        let response: Message = crate::rpc::recv_response(&token)?;
        parse_response(&response, SystemCallMessageKind::SemaphoreOpenResponse)
    });

    match result {
        Ok(address) if address == storage as usize as u64 => Ok(storage),
        result => {
            // SAFETY: the daemon did not take the storage, so nothing else refers to it.
            drop(unsafe { Box::from_raw(storage) });
            result.map(|address| address as usize as *mut sem_t)
        },
    }
}

/// Closes the named semaphore `sem`.
///
/// # Safety
///
/// `sem` must point to a valid `sem_t`, which the caller no longer uses if it is closed.
pub unsafe fn sem_close(sem: *mut sem_t) -> Result<(), Error> {
    if !unsafe { is_named(sem) } {
        return Err(Error::new(ErrorCode::InvalidArgument, "not a named semaphore"));
    }
    let _signals: SignalMaskGuard = SignalMaskGuard::block_all()?;
    let _handles: HandlesGuard = HandlesGuard::lock();
    let released: u64 = call(
        SystemCallMessageKind::SemaphoreCloseRequest,
        sem,
        SystemCallMessageKind::SemaphoreCloseResponse,
    )?;
    if released != 0 {
        // SAFETY: `sem_open()` allocated the semaphore, and the process no longer has it open.
        drop(unsafe { Box::from_raw(sem) });
    }
    Ok(())
}

/// Removes the name of the named semaphore `name`.
pub fn sem_unlink(name: &str) -> Result<(), Error> {
    let request: SemaphoreUnlinkRequest = SemaphoreUnlinkRequest {
        name: semaphore_name(name)?.to_string(),
    };
    let tid: ThreadIdentifier = ::sys::kcall::pm::__kcall_gettid()?;
    let mut requests: Vec<Message> =
        request.into_parts(tid, crate::VFS_DESTINATION, crate::VFS_MESSAGE_TYPE)?;
    let token: RequestToken = crate::rpc::send_requests(&mut requests)?;
    let response: Message = crate::rpc::recv_response(&token)?;
    parse_response(&response, SystemCallMessageKind::SemaphoreUnlinkResponse).map(|_| ())
}

/// Posts the named semaphore `sem`.
pub fn sem_post(sem: *const sem_t) -> Result<(), Error> {
    let kind: SystemCallMessageKind = SystemCallMessageKind::SemaphorePostRequest;
    call(kind, sem, SystemCallMessageKind::SemaphorePostResponse).map(|_| ())
}

/// Waits for the named semaphore `sem` and decrements it, until the real-time clock reaches
/// `deadline`, if any.
///
/// A signal handler installed with `SA_RESTART` restarts the wait from the kernel with the timeout
/// that was left when the wait started, so a restarted wait may last past `deadline`.
///
/// # Errors
///
/// - [`ErrorCode::Interrupted`]: A caught signal interrupted the wait.
/// - [`ErrorCode::OperationTimedOut`]: The wait timed out.
pub fn sem_wait(sem: *const sem_t, deadline: Option<SystemTime>) -> Result<(), Error> {
    let tid: ThreadIdentifier = ::sys::kcall::pm::__kcall_gettid()?;

    // Keep the signals that the thread could catch blocked until the kernel registers the pull that
    // waits for the grant, so that a signal that arrives meanwhile still interrupts the wait.
    let mut initial_epoch: Option<u32> = None;
    let mut signal_mask: Option<SignalMaskGuard> =
        Some(SignalMaskGuard::block_all_since(&mut initial_epoch)?);
    let kind: SystemCallMessageKind = SystemCallMessageKind::SemaphoreWaitRequest;
    let mut request: Message =
        SemaphoreRequest::build(tid, kind, sem as usize as u64, RequestIdentifier::NONE);
    let token: RequestToken = crate::rpc::send_request(&mut request)?;

    let outcome: Result<usize, Error> = loop {
        let result: Result<usize, Error> = match signal_mask.take() {
            Some(mask) => Ok(mask),
            None => SignalMaskGuard::block_all_since(&mut initial_epoch),
        }
        .and_then(|mask| pull_grant(&token, mask, deadline));
        match result {
            // The wait times out once the real-time clock reaches the deadline, which the kernel
            // clock may precede.
            Err(error)
                if error.code == ErrorCode::OperationTimedOut
                    && deadline
                        .map(time_left)
                        .transpose()
                        .is_ok_and(|left| left.is_some_and(|left| !left.is_zero())) =>
            {
                continue
            },
            result => break result,
        }
    };

    if let Err(error) = outcome {
        if cancel_wait(tid, token.identifier())? {
            return Err(error);
        }
        // The daemon answered the wait before the cancellation, so the transfer is ready.
        let mut grant: [u8; 1] = [0];
        loop {
            match ::sys::kcall::ipc::__kcall_pull_tagged(
                crate::VFS_PUSH_PULL_PID,
                crate::VFS_PUSH_PULL_TID,
                &mut grant,
                token.identifier(),
            ) {
                Err(error) if error.code == ErrorCode::Interrupted => continue,
                result => break result,
            }
        }?;
    }

    let response: Message = crate::rpc::recv_response(&token)?;
    parse_response(&response, SystemCallMessageKind::SemaphoreWaitResponse).map(|_| ())
}

/// Waits in the kernel for the transfer that answers the wait request of `token`, until
/// `deadline`, restoring the signal mask that `mask` saved.
fn pull_grant(
    token: &RequestToken,
    mask: SignalMaskGuard,
    deadline: Option<SystemTime>,
) -> Result<usize, Error> {
    let timeout: Option<Duration> = deadline.map(time_left).transpose()?;
    let mut grant: [u8; 1] = [0];
    ::sys::kcall::ipc::__kcall_pull_tagged_restoring_signals_timed(
        crate::VFS_PUSH_PULL_PID,
        crate::VFS_PUSH_PULL_TID,
        &mut grant,
        token.identifier(),
        mask.previous(),
        timeout,
    )
}

/// Returns the time left until the real-time clock reaches `deadline`, or zero if it has.
fn time_left(deadline: SystemTime) -> Result<Duration, Error> {
    let mut now: SystemTime = SystemTime::default();
    ::sys::kcall::pm::__kcall_gettime(&mut now)?;
    Ok(deadline.checked_sub(&now).unwrap_or(Duration::ZERO))
}

/// Cancels the wait request `target`, and returns whether the daemon still had it queued.
fn cancel_wait(tid: ThreadIdentifier, target: RequestIdentifier) -> Result<bool, Error> {
    let kind: SystemCallMessageKind = SystemCallMessageKind::SemaphoreWaitCancelRequest;
    let mut request: Message = SemaphoreRequest::build(tid, kind, 0, target);
    let token: RequestToken = crate::rpc::send_request(&mut request)?;
    let response: Message = crate::rpc::recv_response(&token)?;
    Ok(parse_response(&response, SystemCallMessageKind::SemaphoreWaitCancelResponse)? != 0)
}

/// Sends a request of kind `kind` on the named semaphore `sem`, and returns the value that its
/// response, of kind `expected`, carries.
fn call(
    kind: SystemCallMessageKind,
    sem: *const sem_t,
    expected: SystemCallMessageKind,
) -> Result<u64, Error> {
    let tid: ThreadIdentifier = ::sys::kcall::pm::__kcall_gettid()?;
    let mut request: Message =
        SemaphoreRequest::build(tid, kind, sem as usize as u64, RequestIdentifier::NONE);
    let token: RequestToken = crate::rpc::send_request(&mut request)?;
    let response: Message = crate::rpc::recv_response(&token)?;
    parse_response(&response, expected)
}

/// Returns the value that a response of kind `expected` carries, or the error that it reports.
fn parse_response(response: &Message, expected: SystemCallMessageKind) -> Result<u64, Error> {
    let status: i32 = response.status;
    if status != 0 {
        let code: ErrorCode = ErrorCode::try_from(status).unwrap_or(ErrorCode::InvalidMessage);
        return Err(Error::new(code, "named semaphore operation failed"));
    }
    let message: SystemCallMessage = SystemCallMessage::try_from_bytes(response.payload)?;
    if message.kind() != expected {
        return Err(Error::new(ErrorCode::InvalidMessage, "unexpected named semaphore response"));
    }
    Ok(SemaphoreResponse::from_bytes(message.payload).value())
}

/// Decrements the named semaphore `sem` if its value is positive.
///
/// # Errors
///
/// - [`ErrorCode::TryAgain`]: The value of the semaphore is zero.
pub fn sem_trywait(sem: *const sem_t) -> Result<(), Error> {
    let kind: SystemCallMessageKind = SystemCallMessageKind::SemaphoreTryWaitRequest;
    call(kind, sem, SystemCallMessageKind::SemaphoreTryWaitResponse).map(|_| ())
}

/// Returns the value of the named semaphore `sem`.
pub fn sem_getvalue(sem: *const sem_t) -> Result<c_int, Error> {
    let kind: SystemCallMessageKind = SystemCallMessageKind::SemaphoreGetValueRequest;
    let value: u64 = call(kind, sem, SystemCallMessageKind::SemaphoreGetValueResponse)?;
    c_int::try_from(value)
        .map_err(|_| Error::new(ErrorCode::InvalidMessage, "semaphore value is out of range"))
}
