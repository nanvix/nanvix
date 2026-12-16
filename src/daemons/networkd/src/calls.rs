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
    /// Outcome of the call.
    outcome: Mutex<Outcome>,
}

impl CallState {
    /// Creates the state of a call that is about to run.
    fn new() -> Arc<Self> {
        Arc::new(Self {
            cancellation: Arc::new(Cancellation::new()),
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
    /// starts finds it, and cancels it before it waits.
    pub(crate) fn admit(&self, key: CallKey) {
        // A thread does not reuse the identifier of a request that is still in flight.
        if self.calls().insert(key, CallState::new()).is_some() {
            ::log::warn!("admit(): replaced a call in flight (key={key:?})");
        }
    }

    /// Takes the call `key` that [`CallTable::admit`] recorded, or records it now. The call leaves
    /// the table when the returned guard is dropped.
    pub(crate) fn claim(self: &Arc<Self>, key: CallKey) -> Call {
        let state: Arc<CallState> =
            Arc::clone(self.calls().entry(key).or_insert_with(CallState::new));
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
