// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Calls in flight that their guest thread can cancel.
//!
//! A guest thread that a caught signal interrupts while it waits for the answer to a call that can
//! wait, such as an `accept()`, cancels the call with a `SocketCancelRequest`, which names it by the
//! request identifier that the thread gave it. The [`CallTable`] records such calls, from their
//! admission, before they run, until they return, and each of them waits with a cancellation of its
//! own (see [`SocketTable::pin_with`]).
//!
//! The cancellation is exact: it reports that it cancelled the call only if the call had not
//! committed to its result yet (see [`net_backend::cancel`]), nor finished. The call then consumed
//! nothing, and it is not answered, since its caller returns `EINTR`. Otherwise, the call returns
//! its result promptly and answers as usual, and the caller drains that answer: a send that the
//! cancellation stopped after its first bytes, which committed it, answers with their count. A call
//! that the cancellation reaches before it starts does not reach its socket at all, so that it
//! cannot act on a socket that took the descriptor of the one that the caller closed after the
//! cancellation: a `connect()` then makes no connection, as if the signal had come before the call.
//!
//! A cancellation may apply only if a timeout of the socket bounds the call, as when a handler
//! installed with `SA_RESTART` interrupts the call, which goes on otherwise, as on Linux. Each call
//! captures the timeout that bounds it once, when it is admitted, and waits with that timeout, so
//! that a later change of the options of its socket changes neither its wait nor how a signal
//! interrupts it.
//!
//! [`SocketTable::pin_with`]: net_backend::table::SocketTable::pin_with

//==================================================================================================
// Imports
//==================================================================================================

use ::net_backend::cancel::Cancellation;
use ::std::{
    collections::HashMap,
    sync::{
        Arc,
        Mutex,
        MutexGuard,
        PoisonError,
    },
    time::Duration,
};
use ::sys::{
    ipc::{
        MessageSender,
        RequestIdentifier,
    },
    pm::{
        ProcessIdentifier,
        ThreadIdentifier,
    },
};

//==================================================================================================
// CallTable
//==================================================================================================

/// Names a call: the process and thread that sent it, and the request identifier that the thread
/// gave it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct CallKey(i32, i32, u32);

impl CallKey {
    /// Names the call `request_id` that `source` sent.
    pub(crate) fn new(source: MessageSender, request_id: RequestIdentifier) -> Self {
        let pid: ProcessIdentifier = source.pid;
        let tid: ThreadIdentifier = source.tid;
        Self(i32::from(pid), i32::from(tid), request_id.raw())
    }
}

/// Outcome of a call, as far as its cancellation is concerned.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Outcome {
    /// The call is running, or about to run.
    Running,
    /// The call finished and is answered.
    Finished,
    /// A cancellation came before the call committed to its result: it is not answered.
    Cancelled,
}

/// State of a call in the table.
struct CallState {
    /// Cancellation with which the call waits.
    cancellation: Arc<Cancellation>,
    /// Timeout of the socket that bounds the call, if any.
    timeout: Option<Duration>,
    /// Outcome of the call.
    outcome: Mutex<Outcome>,
}

impl CallState {
    /// Creates the state of a call that is about to run, which `timeout` bounds, if any.
    fn new(timeout: Option<Duration>) -> Arc<Self> {
        Arc::new(Self {
            cancellation: Arc::new(Cancellation::new()),
            timeout,
            outcome: Mutex::new(Outcome::Running),
        })
    }

    /// Locks the outcome of the call.
    fn outcome(&self) -> MutexGuard<'_, Outcome> {
        // Every update leaves the outcome consistent before it can panic.
        self.outcome.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Calls in flight that their guest thread can cancel (see the [module](self) documentation).
#[derive(Default)]
pub(crate) struct CallTable {
    /// Calls by name.
    calls: Mutex<HashMap<CallKey, Arc<CallState>>>,
}

impl CallTable {
    /// Records the call `key` before it runs, so that a cancellation that comes before the call
    /// starts finds it, and cancels it before it waits. `timeout` bounds the call, if any.
    pub(crate) fn admit(&self, key: CallKey, timeout: Option<Duration>) {
        // A thread does not reuse the identifier of a request that is still in flight.
        if self.calls().insert(key, CallState::new(timeout)).is_some() {
            ::log::warn!("admit(): replaced a call in flight (key={key:?})");
        }
    }

    /// Takes the call `key` that [`CallTable::admit`] recorded, or records it now, with the timeout
    /// that `timeout` returns. The call leaves the table when the returned guard is dropped.
    pub(crate) fn claim(
        self: &Arc<Self>,
        key: CallKey,
        timeout: impl FnOnce() -> Option<Duration>,
    ) -> Call {
        let admitted: Option<Arc<CallState>> = self.calls().get(&key).cloned();
        let state: Arc<CallState> = match admitted {
            Some(state) => state,
            None => {
                let state: Arc<CallState> = CallState::new(timeout());
                Arc::clone(self.calls().entry(key).or_insert(state))
            },
        };
        Call {
            table: Arc::clone(self),
            key,
            state,
        }
    }

    /// Cancels the call `key`, whose waits end at once, and returns whether the cancellation came
    /// before the call committed to its result, in which case the call is not answered. Otherwise,
    /// the call completed, or is not in the table, and its answer comes or came as usual.
    pub(crate) fn cancel(&self, key: CallKey) -> bool {
        let Some(state) = self.calls().get(&key).cloned() else {
            return false;
        };
        let mut outcome: MutexGuard<'_, Outcome> = state.outcome();
        if *outcome != Outcome::Running {
            return false;
        }
        let cancelled: bool = state.cancellation.cancel_before_commit();
        if cancelled {
            *outcome = Outcome::Cancelled;
        }
        cancelled
    }

    /// Does what [`CallTable::cancel`] does, but, if `if_timed`, only if a timeout of its socket
    /// bounds the call (see the [module](self) documentation). Otherwise, the call goes on.
    pub(crate) fn cancel_with(&self, key: CallKey, if_timed: bool) -> bool {
        let untimed = |state: &Arc<CallState>| state.timeout.is_none();
        if if_timed && self.calls().get(&key).is_some_and(untimed) {
            return false;
        }
        self.cancel(key)
    }

    /// Locks the calls.
    fn calls(&self) -> MutexGuard<'_, HashMap<CallKey, Arc<CallState>>> {
        // Every update leaves the table consistent before it can panic.
        self.calls.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

//==================================================================================================
// Call
//==================================================================================================

/// A call in flight, which leaves its table when it is dropped.
pub(crate) struct Call {
    /// Table that holds the call.
    table: Arc<CallTable>,
    /// Name of the call.
    key: CallKey,
    /// State of the call.
    state: Arc<CallState>,
}

impl Call {
    /// Returns the cancellation with which the call waits.
    pub(crate) fn cancellation(&self) -> Arc<Cancellation> {
        Arc::clone(&self.state.cancellation)
    }

    /// Returns the timeout of the socket that bounds the call, as the call captured it, if any.
    pub(crate) fn timeout(&self) -> Option<Duration> {
        self.state.timeout
    }

    /// Bounds the waits of the call with the timeout that it captured, if any, from now on.
    pub(crate) fn time_out(&self) {
        self.state.cancellation.set_timeout(self.state.timeout);
    }

    /// Finishes the call, once it has its result, and returns whether to answer it: not if a
    /// cancellation came before the call committed to its result, since its caller then returns
    /// `EINTR` without waiting for the answer. A later cancellation does not change that.
    pub(crate) fn finish(&self) -> bool {
        let mut outcome: MutexGuard<'_, Outcome> = self.state.outcome();
        if *outcome == Outcome::Cancelled {
            return false;
        }
        *outcome = Outcome::Finished;
        true
    }
}

impl Drop for Call {
    fn drop(&mut self) {
        let mut calls: MutexGuard<'_, HashMap<CallKey, Arc<CallState>>> = self.table.calls();
        // Leave alone a later call that reused the name.
        if calls
            .get(&self.key)
            .is_some_and(|state| Arc::ptr_eq(state, &self.state))
        {
            calls.remove(&self.key);
        }
    }
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(test)]
mod tests;
