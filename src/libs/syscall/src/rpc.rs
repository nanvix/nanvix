// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use ::core::mem::MaybeUninit;
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    ipc::{
        Message,
        MessageReceiver,
        RequestToken,
    },
    pm::{
        ProcessIdentifier,
        SigSet,
        SIG_SETMASK,
    },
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

/// Receives the next response that matches `token`.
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
    recv_response_with(token, ::sys::kcall::ipc::__kcall_recv)
}

/// Checks the operation's epoch before each receive and atomically restores signals while waiting.
pub(crate) fn recv_response_interruptible_since(
    token: &RequestToken,
    initial_epoch: &mut Option<u32>,
) -> Result<Message, Error> {
    recv_response_restoring_signals(token, None, initial_epoch)
}

/// Does what [`recv_response_interruptible_since`] does, but the first receive restores the mask
/// that `signal_mask` saved, without checking the epoch first: a signal delivered since
/// `signal_mask` blocked signals, for example while the request was sent, interrupts that receive,
/// which restarts if the handler of the signal was installed with `SA_RESTART`.
pub(crate) fn recv_response_interruptible_after(
    token: &RequestToken,
    signal_mask: SignalMaskGuard,
    initial_epoch: &mut Option<u32>,
) -> Result<Message, Error> {
    recv_response_restoring_signals(token, Some(signal_mask), initial_epoch)
}

/// Receives correlated responses, restoring signals atomically while waiting. The first receive
/// restores the mask of `signal_mask`, if given; every other receive checks the epoch first.
fn recv_response_restoring_signals(
    token: &RequestToken,
    mut signal_mask: Option<SignalMaskGuard>,
    initial_epoch: &mut Option<u32>,
) -> Result<Message, Error> {
    recv_response_with(token, || {
        let signal_mask: SignalMaskGuard = match signal_mask.take() {
            Some(signal_mask) => signal_mask,
            None => SignalMaskGuard::block_all_since(initial_epoch)?,
        };
        ::sys::kcall::ipc::__kcall_recv_restoring_signals(signal_mask.previous())
    })
}

/// Receives correlated responses with the selected waiting policy.
fn recv_response_with(
    token: &RequestToken,
    receive: impl FnMut() -> Result<Message, Error>,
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
