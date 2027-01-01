// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use ::core::{
    mem::MaybeUninit,
    time::Duration,
};
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    ipc::{
        Message,
        MessageReceiver,
        RequestGuard,
        RequestToken,
    },
    pm::{
        ProcessIdentifier,
        SigSet,
        SIG_SETMASK,
    },
    time::SystemTime,
};

//==================================================================================================
// Structures
//==================================================================================================

/// Keeps the signals that the calling thread could catch blocked until it is dropped, for example
/// until a tagged bulk rendezvous is registered in the kernel, or while the thread holds a lock that
/// `fork()` takes.
pub(crate) struct SignalMaskGuard {
    previous: SigSet,
    epoch: u32,
}

impl SignalMaskGuard {
    /// Blocks all catchable signals and retains the previous mask for atomic restoration.
    pub(crate) fn block_all() -> Result<Self, Error> {
        let blocked: SigSet = !0;
        let mut previous: SigSet = 0;
        let epoch: u32 =
            ::sys::kcall::pm::__kcall_sigcheckpoint(Some(&blocked), Some(&mut previous))?;
        Ok(Self { previous, epoch })
    }

    /// Blocks signals and rejects another blocking step after a caught handler in this operation.
    pub(crate) fn block_all_since(initial_epoch: &mut Option<u32>) -> Result<Self, Error> {
        let guard: Self = Self::block_all()?;
        if initial_epoch.is_some_and(|initial| initial != guard.epoch) {
            let reason: &str = "caught signal during I/O";
            ::syslog::debug!("block_all_since(): {reason}");
            return Err(Error::new(ErrorCode::Interrupted, reason));
        }
        *initial_epoch = Some(guard.epoch);
        Ok(guard)
    }

    /// Returns the signal mask that the kernel should restore after registration.
    pub(crate) const fn previous(&self) -> SigSet {
        self.previous
    }

    /// Returns the epoch of caught signals when the signals were blocked.
    pub(crate) const fn epoch(&self) -> u32 {
        self.epoch
    }
}

impl Drop for SignalMaskGuard {
    fn drop(&mut self) {
        // SAFETY: the saved mask remains valid for the duration of the kernel call.
        let result: Result<(), Error> = unsafe {
            ::sys::kcall::pm::__kcall_sigprocmask(
                SIG_SETMASK,
                &self.previous,
                core::ptr::null_mut(),
            )
        };
        if let Err(error) = result {
            ::syslog::error!("SignalMaskGuard::drop(): failed to restore mask (error={error:?})");
        }
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Begins a correlated request for the calling thread.
pub(crate) fn begin_request(responder: ProcessIdentifier) -> Result<RequestToken, Error> {
    let tid = ::sys::kcall::pm::__kcall_gettid()?;
    RequestToken::allocate(tid, responder)
}

/// Sends one message as a new correlated request.
pub(crate) fn send_request(request: &mut Message) -> Result<RequestToken, Error> {
    let responder: ProcessIdentifier = request.destination.pid;
    let token: RequestToken = begin_request(responder)?;
    send_request_with_token(&token, request)?;
    Ok(token)
}

/// Sends one message as a new correlated request, as [`send_request`] does, without reading it as a
/// [`Message`] value, so that its payload may hold uninitialized bytes.
///
/// # Safety
///
/// The header of `request` (its type, source, destination and status) must be initialized with
/// valid values, as in a [`Message`]: only its payload may hold uninitialized bytes.
pub(crate) unsafe fn send_request_uninit(
    request: &mut MaybeUninit<Message>,
) -> Result<RequestToken, Error> {
    // SAFETY: the caller guarantees that the header of the message, which holds its destination, is
    // initialized, and the destination is read through a raw pointer, as it may be unaligned.
    let destination: MessageReceiver =
        unsafe { (&raw const (*request.as_ptr()).destination).read_unaligned() };
    let token: RequestToken = begin_request(destination.pid)?;
    token.identifier().write_to_uninit(request);
    // SAFETY: the caller guarantees that the header of the message holds valid values, and writing
    // the request identifier changed its payload only.
    unsafe { ::sys::kcall::ipc::__kcall_send_uninit(request) }?;
    Ok(token)
}

/// Sends all messages as parts of one new correlated request.
pub(crate) fn send_requests(requests: &mut [Message]) -> Result<RequestToken, Error> {
    let responder: ProcessIdentifier = requests
        .first()
        .ok_or_else(|| Error::new(ErrorCode::InvalidArgument, "request list is empty"))?
        .destination
        .pid;
    if requests.iter().any(|request| {
        let destination = request.destination;
        destination.pid != responder
    }) {
        return Err(Error::new(
            ErrorCode::InvalidArgument,
            "multipart request has inconsistent destinations",
        ));
    }
    let token: RequestToken = begin_request(responder)?;
    for request in requests {
        send_request_with_token(&token, request)?;
    }
    Ok(token)
}

/// Sends one message with an existing request token.
pub(crate) fn send_request_with_token(
    token: &RequestToken,
    request: &mut Message,
) -> Result<(), Error> {
    token.identifier().write_to(request);
    ::sys::kcall::ipc::__kcall_send(request)
}

/// Receives the next response that matches `token`, which no signal interrupts.
///
/// It is for responses that come without waiting for an event: answers to requests that the daemon
/// handles at once, or that follow a completed transfer or a cancellation. Calls that can wait for
/// an event wait in a way that a caught signal interrupts, and cancel the call: pipe and console
/// I/O, `waitpid()`, `sem_wait()`, `mq_send()`, `mq_receive()`, and socket calls, receives too.
pub(crate) fn recv_response(token: &RequestToken) -> Result<Message, Error> {
    loop {
        match recv_response_interruptible(token) {
            Err(error) if error.code == ErrorCode::Interrupted => continue,
            result => return result,
        }
    }
}

/// Attempts to receive the next matching response, preserving `EINTR` for explicit arbitration.
pub(crate) fn recv_response_interruptible(token: &RequestToken) -> Result<Message, Error> {
    recv_response_with(token, |guard| ::sys::kcall::ipc::__kcall_recv_guarded(guard, None))
}

/// Checks the operation's epoch before each receive and atomically restores signals while waiting.
pub(crate) fn recv_response_interruptible_since(
    token: &RequestToken,
    initial_epoch: &mut Option<u32>,
) -> Result<Message, Error> {
    recv_response_restoring_signals(token, None, initial_epoch, false)
}

/// Does what [`recv_response_interruptible_since`] does, but the first receive restores the mask
/// that `signal_mask` saved, without checking the epoch first: a signal delivered since
/// `signal_mask` blocked signals, for example while the request was sent, interrupts that receive.
/// A handler installed with `SA_RESTART` does not restart a receive that it interrupts, which fails
/// with [`ErrorCode::RestartRequested`] once the handler returned instead, so that the caller decides
/// whether to wait again.
pub(crate) fn recv_response_reporting_restart_after(
    token: &RequestToken,
    signal_mask: SignalMaskGuard,
    initial_epoch: &mut Option<u32>,
) -> Result<Message, Error> {
    recv_response_restoring_signals(token, Some(signal_mask), initial_epoch, true)
}

/// Receives correlated responses, restoring signals atomically while waiting. The first receive
/// restores the mask of `signal_mask`, if given; every other receive checks the epoch first. The
/// receives report the restarts that handlers installed with `SA_RESTART` request, if
/// `reports_restart`, instead of restarting.
fn recv_response_restoring_signals(
    token: &RequestToken,
    mut signal_mask: Option<SignalMaskGuard>,
    initial_epoch: &mut Option<u32>,
    reports_restart: bool,
) -> Result<Message, Error> {
    recv_response_with(token, |guard| {
        let signal_mask: SignalMaskGuard = match signal_mask.take() {
            Some(signal_mask) => signal_mask,
            None => SignalMaskGuard::block_all_since(initial_epoch)?,
        };
        let mask: Option<SigSet> = Some(signal_mask.previous());
        if reports_restart {
            ::sys::kcall::ipc::__kcall_recv_guarded_reporting_restart(guard, mask)
        } else {
            ::sys::kcall::ipc::__kcall_recv_guarded(guard, mask)
        }
    })
}

/// Waits in a tagged pull from the VFS daemon for the transfer that completes the request of
/// `token`, which the daemon may keep waiting, and returns the number of bytes that it transferred
/// into the `len` bytes at `buffer`, which may be uninitialized.
///
/// `signal_mask` keeps the signals that the thread could catch blocked since the request was sent,
/// if it still does. The pull restores the mask once the kernel registers it, so that a signal that
/// arrives meanwhile still ends the wait, and the kernel bounds the pull until the real-time clock
/// reaches `deadline`, if any. If a caught signal or the deadline ends the wait, `cancel` withdraws
/// the request and reports whether the daemon withdrew it, in which case the wait fails. Otherwise
/// the daemon completed the request, or completes it once the thread pulls again, and the transfer
/// is taken.
///
/// A signal handler installed with `SA_RESTART` restarts the pull from the kernel, which keeps
/// `deadline`.
///
/// # Safety
///
/// `buffer` must be valid for writes of `len` bytes until the call returns.
pub(crate) unsafe fn wait_parked(
    token: &RequestToken,
    buffer: *mut u8,
    len: usize,
    mut signal_mask: Option<SignalMaskGuard>,
    initial_epoch: &mut Option<u32>,
    deadline: Option<SystemTime>,
    cancel: impl FnOnce() -> Result<bool, Error>,
) -> Result<usize, Error> {
    let outcome: Result<usize, Error> = loop {
        let result: Result<usize, Error> = match signal_mask.take() {
            Some(mask) => Ok(mask),
            None => SignalMaskGuard::block_all_since(initial_epoch),
        }
        .and_then(|mask| {
            let timeout: Option<Duration> = deadline.map(time_left).transpose()?;
            // SAFETY: the caller guarantees that `buffer` is valid for writes of `len` bytes.
            unsafe {
                ::sys::kcall::ipc::__kcall_pull_tagged_restoring_signals_timed_raw(
                    crate::VFS_PUSH_PULL_PID,
                    crate::VFS_PUSH_PULL_TID,
                    buffer,
                    len,
                    token.identifier(),
                    mask.previous(),
                    timeout,
                )
            }
        });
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
    let error: Error = match outcome {
        Ok(count) => return Ok(count),
        Err(error) => error,
    };
    if cancel()? {
        return Err(error);
    }
    // The daemon completed the request, or completes it once the thread pulls.
    loop {
        // SAFETY: the caller guarantees that `buffer` is valid for writes of `len` bytes.
        match unsafe {
            ::sys::kcall::ipc::__kcall_pull_tagged_raw(
                crate::VFS_PUSH_PULL_PID,
                crate::VFS_PUSH_PULL_TID,
                buffer,
                len,
                token.identifier(),
            )
        } {
            Err(error) if error.code == ErrorCode::Interrupted => continue,
            result => return result,
        }
    }
}

/// Returns the time left until the real-time clock reaches `deadline`, or zero if it has.
pub(crate) fn time_left(deadline: SystemTime) -> Result<Duration, Error> {
    let mut now: SystemTime = SystemTime::default();
    ::sys::kcall::pm::__kcall_gettime(&mut now)?;
    Ok(deadline.checked_sub(&now).unwrap_or(Duration::ZERO))
}

/// Receives correlated responses with the selected waiting policy.
fn recv_response_with(
    token: &RequestToken,
    receive: impl FnMut(RequestGuard) -> Result<Message, Error>,
) -> Result<Message, Error> {
    token.receive_response_with(
        receive,
        |identifier| {
            ::syslog::warn!(
                "recv_response(): dropping stale response (expected_request_id={}, request_id={})",
                token.identifier().raw(),
                identifier.raw()
            );
        },
        |identifier, expected, actual| {
            ::syslog::warn!(
                "recv_response(): dropping response from unexpected source (request_id={}, \
                 expected_source={:?}, source={:?})",
                identifier.raw(),
                expected,
                actual
            );
        },
    )
}
