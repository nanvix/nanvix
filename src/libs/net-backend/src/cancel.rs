// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Cancellable waits on sockets.
//!
//! A [`Cancellation`] ends the waits of the calls that use it: they poll a latch of the
//! cancellation along with their socket, which [`Cancellation::cancel`] sets for good, so every
//! wait on the cancellation ends at once, whether it started before or after the cancellation, and
//! the calls fail with `ECANCELED`.
//!
//! The latch is an `eventfd` on Linux, and on Windows, where `WSAPoll()` polls only sockets, a UDP
//! socket bound to the loopback address. No one reads it, so it stays readable once set, and any
//! number of calls can wait on the same cancellation. A cancellation creates its latch when a call
//! first waits on it, so that the sockets whose calls never wait need none. The waits also check
//! the cancellation every second, and whenever a signal interrupts them, so that they end even if
//! its latch could not be set.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    error::NetError,
    platform::{
        close_socket,
        i32_to_raw,
        is_interrupted,
        last_socket_error,
        poll_fd,
        raw_latch,
        raw_poll,
        raw_set_latch,
        socket_failed,
        RawPollFd,
        RawSocket,
        PLATFORM_POLLIN,
    },
};
use ::log::error;
use ::std::sync::{
    Mutex,
    MutexGuard,
    PoisonError,
};
use ::sys::error::{
    errno_to_error_code,
    ErrorCode,
};

//==================================================================================================
// Constants
//==================================================================================================

/// Longest time, in milliseconds, that a wait goes without checking its cancellation, in case the
/// latch of the cancellation could not be set.
const CHECK_INTERVAL: libc::c_int = 1000;

//==================================================================================================
// Cancellation
//==================================================================================================

/// Cancellation of the waits of socket calls (see the [module](self) documentation).
pub struct Cancellation {
    /// State of the cancellation.
    state: Mutex<State>,
}

/// State of a [`Cancellation`].
struct State {
    /// Whether the cancellation was cancelled.
    cancelled: bool,
    /// Latch that the waits poll, once a call waited.
    latch: Option<Latch>,
}

impl Cancellation {
    /// Creates a cancellation that is not cancelled.
    pub const fn new() -> Self {
        Self {
            state: Mutex::new(State {
                cancelled: false,
                latch: None,
            }),
        }
    }

    ///
    /// # Description
    ///
    /// Cancels the calls that use the cancellation, for good: the waits in progress end at once,
    /// and the calls fail with `ECANCELED`, as the calls that start afterwards do. Cancelling
    /// again does nothing.
    ///
    /// # Errors
    ///
    /// Fails if the latch of the cancellation cannot be set. The cancellation holds all the same:
    /// the waits in progress then end within a second, when they check it again.
    ///
    pub fn cancel(&self) -> Result<(), NetError> {
        let mut state: MutexGuard<'_, State> = self.state();
        if state.cancelled {
            return Ok(());
        }
        state.cancelled = true;
        match &state.latch {
            Some(latch) => latch.set(),
            None => Ok(()),
        }
    }

    ///
    /// # Description
    ///
    /// Waits until the socket `sockfd` reports one of the platform poll `events`, or an error or
    /// hang-up, unless the cancellation ends the wait.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::OperationCanceled`]: the cancellation was cancelled.
    /// - Any error of `poll()`, or of the creation of the latch.
    ///
    pub(crate) fn wait(&self, sockfd: i32, events: libc::c_short) -> Result<(), NetError> {
        let latch: RawSocket = self.latch()?;
        let mut fds: [RawPollFd; 2] = [
            poll_fd(i32_to_raw(sockfd), events),
            poll_fd(latch, PLATFORM_POLLIN),
        ];
        while poll(&mut fds, CHECK_INTERVAL)? == 0 {
            self.check()?;
        }
        if fds[1].revents != 0 {
            return Err(cancelled());
        }
        Ok(())
    }

    ///
    /// # Description
    ///
    /// Checks that the cancellation was not cancelled, before a call that can wait on it goes on.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::OperationCanceled`]: the cancellation was cancelled.
    ///
    pub(crate) fn check(&self) -> Result<(), NetError> {
        if self.state().cancelled {
            return Err(cancelled());
        }
        Ok(())
    }

    /// Returns the latch of the cancellation, which stays open as long as the cancellation, and
    /// creates it if no call waited yet. Fails with `ECANCELED` if the cancellation was cancelled.
    fn latch(&self) -> Result<RawSocket, NetError> {
        let mut state: MutexGuard<'_, State> = self.state();
        if state.cancelled {
            return Err(cancelled());
        }
        let latch: &Latch = match &mut state.latch {
            Some(latch) => latch,
            latch => latch.insert(Latch::new()?),
        };
        Ok(latch.0)
    }

    /// Locks the state of the cancellation.
    fn state(&self) -> MutexGuard<'_, State> {
        // Every update leaves the state consistent before it can panic.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Default for Cancellation {
    fn default() -> Self {
        Self::new()
    }
}

//==================================================================================================
// Latch
//==================================================================================================

/// Host object that polls as readable once it is set, for good.
struct Latch(RawSocket);

impl Latch {
    /// Creates a latch that is not set.
    fn new() -> Result<Self, NetError> {
        let latch: RawSocket = raw_latch();
        if socket_failed(latch) {
            let errno: i32 = last_socket_error();
            error!("Latch::new(): failed with errno={errno:?}");
            return Err(NetError::Errno(errno_to_error_code(errno)));
        }
        Ok(Self(latch))
    }

    /// Sets the latch.
    fn set(&self) -> Result<(), NetError> {
        // SAFETY: the latch is open until it is dropped.
        match unsafe { raw_set_latch(self.0) } {
            0 => Ok(()),
            _ => {
                let errno: i32 = last_socket_error();
                error!("Latch::set(): failed with errno={errno:?}");
                Err(NetError::Errno(errno_to_error_code(errno)))
            },
        }
    }
}

impl Drop for Latch {
    fn drop(&mut self) {
        // SAFETY: the latch is open, and no wait uses it anymore, since they borrow its
        // cancellation.
        if unsafe { close_socket(self.0) } != 0 {
            error!("Latch::drop(): failed to close the latch (errno={:?})", last_socket_error());
        }
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Polls `fds` for at most `timeout` milliseconds, or indefinitely if `timeout` is negative, and
/// returns how many of them reported events: none if a signal interrupted the wait, as on a
/// timeout, so that the caller checks its cancellation before it waits again.
fn poll(fds: &mut [RawPollFd], timeout: libc::c_int) -> Result<libc::c_int, NetError> {
    match raw_poll(fds, timeout) {
        -1 if is_interrupted(last_socket_error()) => Ok(0),
        -1 => {
            let errno: i32 = last_socket_error();
            error!("poll(): failed with errno={errno:?}");
            Err(NetError::Errno(errno_to_error_code(errno)))
        },
        ready => Ok(ready),
    }
}

/// Returns the error of a cancelled call.
fn cancelled() -> NetError {
    NetError::Errno(ErrorCode::OperationCanceled)
}

//==================================================================================================
// Tests
//==================================================================================================

#[cfg(test)]
mod test;
