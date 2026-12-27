// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Receives that wait in two phases.
//!
//! A receive does not wait in networkd: if a signal interrupted the caller there, the host receive
//! would still take the data that arrives next, which no one would get. It receives without
//! waiting (`MSG_DONTWAIT`) instead, which networkd answers at once, and if no data is queued, it
//! waits until the socket is readable, with a poll that networkd answers only then, and that the
//! caller cancels if a signal interrupts it (see [`super::cancel::call`]), and receives again.
//! Signals stay blocked from each receive until the wait that follows restores them atomically: a
//! signal thus interrupts only a wait, which consumes nothing, and `SA_RESTART` lets it go on,
//! unless the socket has a receive timeout (`SO_RCVTIMEO`), as on Linux.
//!
//! A receive with `MSG_WAITALL` learns from networkd whether a receive that waits would go on (see
//! [`ReceiveSocketResponse::more`](crate::sys::socket::message::ReceiveSocketResponse::more)), and
//! then goes on until its buffer is full, over as many transfers as that takes: it waits until the
//! socket is readable, or has urgent data, and receives the rest into the rest of its buffer, with
//! receives that continue the first one. A signal that interrupts such a wait makes it return the
//! bytes that it got, as POSIX allows.
//!
//! The receive timeout of the socket (`SO_RCVTIMEO`) bounds all the waits of a receive together,
//! as on Linux: networkd reads it when the receive first waits, and tells the receive what is left
//! of it once each wait ends, which the next wait carries. So bytes that arrive before each wait
//! times out cannot keep a receive waiting past its timeout, nor can a change of the timeout.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    poll::socket_message::{
        PollSocketRequest,
        PollSocketResponse,
        WaitBudget,
    },
    rpc::SignalMaskGuard,
    SystemCallMessage,
    SystemCallMessageKind,
};
use ::core::time::Duration;
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    ipc::Message,
    pm::ThreadIdentifier,
};
use ::sysapi::{
    ffi::{
        c_int,
        c_short,
    },
    netinet_in::message_flags::{
        MSG_DONTWAIT,
        MSG_OOB,
    },
    poll::{
        poll_errors::POLLNVAL,
        poll_flags::{
            POLLIN,
            POLLPRI,
        },
    },
};

//==================================================================================================
// Structures
//==================================================================================================

/// What a receive that did not wait got.
pub(super) struct Part<A> {
    /// Number of bytes received.
    pub(super) count: usize,
    /// Whether the caller may receive more (see the [module](self) documentation).
    pub(super) more: bool,
    /// Where the bytes came from.
    pub(super) source: A,
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Receives into the `len` bytes at `buffer` from the networkd socket `sockfd`, as a receive with
/// `flags` does (see the [module](self) documentation), with `once`, which receives without
/// waiting, with signals blocked, up to one transfer into the given part of the buffer, with the
/// given flags, and tells whether it continues an earlier receive. As on Linux, a receive with
/// `MSG_OOB` does not wait, nor does one with `MSG_DONTWAIT`. Returns the number of bytes received
/// and the source of the first ones: an error after some bytes arrived returns them, as on the
/// host, and a receive that got none fails with `EINTR` if a caught signal interrupted its wait.
///
/// # Safety
///
/// `buffer` must be valid for writes of `len` bytes until the call returns.
pub(super) unsafe fn receive<A>(
    tid: ThreadIdentifier,
    sockfd: c_int,
    buffer: *mut u8,
    len: usize,
    flags: c_int,
    mut once: impl FnMut(*mut u8, usize, c_int, bool) -> Result<Part<A>, Error>,
) -> Result<(usize, A), Error> {
    let waits: bool = flags & (MSG_OOB | MSG_DONTWAIT) == 0;
    // What the receive may still wait, which networkd tracks over its waits.
    let mut budget: WaitBudget = WaitBudget::Initial;
    let mut signals: SignalMaskGuard = SignalMaskGuard::block_all()?;
    let first: Part<A> = loop {
        match once(buffer, len, flags | MSG_DONTWAIT, false) {
            Err(error) if error.code == ErrorCode::TryAgain && waits => {
                wait_until(tid, sockfd, POLLIN, signals, &mut budget)?;
                signals = SignalMaskGuard::block_all()?;
            },
            part => break part?,
        }
    };
    let mut received: usize = first.count;
    let mut more: bool = first.more && waits;
    while more && received < len {
        // Urgent data also ends the wait, since it may bring the urgent mark.
        if wait_until(tid, sockfd, POLLIN | POLLPRI, signals, &mut budget).is_err() {
            break;
        }
        signals = match SignalMaskGuard::block_all() {
            Ok(signals) => signals,
            Err(_) => break,
        };
        // SAFETY: `received` is less than `len`, and the caller guarantees that `buffer` is valid
        // for writes of `len` bytes.
        let rest: *mut u8 = unsafe { buffer.add(received) };
        match once(rest, len - received, flags | MSG_DONTWAIT, true) {
            Ok(part) => {
                received += part.count;
                more = part.more;
            },
            Err(error) if error.code == ErrorCode::TryAgain => {},
            Err(_) => break,
        }
    }
    Ok((received, first.source))
}

/// Waits until the networkd socket `sockfd` reports one of `events`, an error, or a hang-up, with
/// the signals that `signals` blocked, unless a caught signal interrupts the wait, which then fails
/// with `EINTR`, or goes on if the handler of the signal was installed with `SA_RESTART` and the
/// socket has no receive timeout (see [`super::cancel::call`]). The wait fails with `EBADF` if the
/// guest closes the socket meanwhile, and with `EAGAIN` if the receive used up its `budget`, which
/// the wait then updates with what the receive may still wait.
fn wait_until(
    tid: ThreadIdentifier,
    sockfd: c_int,
    events: c_short,
    signals: SignalMaskGuard,
    budget: &mut WaitBudget,
) -> Result<(), Error> {
    // A receive that used up its budget does not wait again: a poll reports a readable socket at
    // once, even then, so datagrams that keep arriving, which the receives discard if the ingress
    // policy filters them, could keep the receive from ever timing out.
    if *budget == WaitBudget::Left(Some(Duration::ZERO)) {
        return Err(Error::new(ErrorCode::TryAgain, "receive timed out"));
    }
    let mut request: Message = PollSocketRequest::build_waiting(tid, sockfd, events, *budget);
    let response: Message =
        super::cancel::call(tid, sockfd, &mut request, Some(signals), &[ErrorCode::TryAgain])?;
    if response.status != 0 {
        let error_code: ErrorCode = ErrorCode::try_from(response.status)?;
        return Err(Error::new(error_code, "failed to wait for the socket"));
    }
    let message: SystemCallMessage = SystemCallMessage::try_from_bytes(response.payload)?;
    if message.kind() != SystemCallMessageKind::PollSocketResponse {
        return Err(Error::new(ErrorCode::InvalidMessage, "unexpected poll response"));
    }
    let response: PollSocketResponse = PollSocketResponse::from_bytes(message.payload);
    // The descriptor may name another socket by now.
    if response.revents() & POLLNVAL != 0 {
        return Err(Error::new(ErrorCode::BadFile, "socket closed during the wait"));
    }
    *budget = WaitBudget::Left(response.left());
    Ok(())
}
