// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//!
//! # Signal Queue
//!
//! The signal queue of a process holds the process-directed pending instances of its signals that
//! carry information: the origin of the signal, its value, and its sender. It holds at most
//! [`SIGQUEUE_MAX`] instances, whatever their senders, each allocated separately so that every
//! allocation stays small. Each instance has a sequence number, which orders it among the queued
//! instances and the notifications of the POSIX timers of the process, so that the instances of a
//! signal are delivered in the order in which they were generated.
//!
//! The notifications of the POSIX timers are not queued here: each timer keeps at most one in its
//! own record, as Linux preallocates the queued signal of a timer, so they take no room from the
//! signals that processes send, and keep their information. The kernel memory per process stays
//! bounded by [`SIGQUEUE_MAX`] queued instances and `TIMER_MAX` timers. A notification that awaits
//! delivery when its timer is deleted is queued here, to stay pending. If the queue is full, it
//! coalesces with the other pending instances of its signal instead, as POSIX leaves the pending
//! signals of a deleted timer unspecified.
//!

//==================================================================================================
// Modules
//==================================================================================================

#[cfg(feature = "test")]
mod test;

//==================================================================================================
// Imports
//==================================================================================================

use ::alloc::boxed::Box;
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    pm::{
        SigInfo,
        SigSet,
        SIGQUEUE_MAX,
        SIG_MAX,
    },
};

//==================================================================================================
// Exports
//==================================================================================================

#[cfg(feature = "test")]
pub(crate) use test::test;

//==================================================================================================
// Structures
//==================================================================================================

/// A queued instance of a signal.
#[derive(Debug)]
struct QueuedSignal {
    /// Information about the instance, its signal number included.
    info: SigInfo,
    /// Sequence number of the instance.
    sequence: u64,
}

///
/// # Description
///
/// Queue of the process-directed pending instances of the signals of a process that carry
/// information.
///
#[derive(Debug)]
pub struct SignalQueue {
    /// Queued instances.
    slots: [Option<Box<QueuedSignal>>; SIGQUEUE_MAX],
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Allocates a value of the signal queue on the kernel heap, failing with [`ErrorCode::TryAgain`]
/// if the kernel heap is out of memory.
fn try_allocate<T>(value: T) -> Result<Box<T>, Error> {
    crate::mm::try_box(value).map_err(|error| {
        warn!("failed to allocate a queued signal (error={error:?})");
        Error::new(ErrorCode::TryAgain, "failed to allocate a queued signal")
    })
}

/// Reports whether a queued instance is an instance of a signal.
fn is_of(queued: &QueuedSignal, signum: usize) -> bool {
    queued.info.signo as usize == signum
}

//==================================================================================================
// Implementations
//==================================================================================================

impl SignalQueue {
    ///
    /// # Description
    ///
    /// Allocates an empty signal queue.
    ///
    /// # Returns
    ///
    /// Upon success, the queue is returned. Upon failure, an error is returned instead.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::TryAgain`] if the kernel heap is out of memory.
    ///
    pub fn new() -> Result<Box<Self>, Error> {
        try_allocate(Self {
            slots: ::core::array::from_fn(|_| None),
        })
    }

    ///
    /// # Description
    ///
    /// Queues an instance of a signal.
    ///
    /// # Parameters
    ///
    /// - `info`: Information about the instance, its signal number included.
    /// - `sequence`: Sequence number of the instance.
    ///
    /// # Returns
    ///
    /// Upon success, empty is returned. Upon failure, an error is returned instead.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::TryAgain`] if the queue holds [`SIGQUEUE_MAX`] instances, or if the kernel
    ///   heap is out of memory.
    ///
    pub fn push(&mut self, info: SigInfo, sequence: u64) -> Result<(), Error> {
        let Some(slot) = self.slots.iter_mut().find(|slot| slot.is_none()) else {
            let reason: &str = "signal queue is full";
            warn!("{reason} (signo={})", info.signo);
            return Err(Error::new(ErrorCode::TryAgain, reason));
        };
        *slot = Some(try_allocate(QueuedSignal { info, sequence })?);
        Ok(())
    }

    ///
    /// # Description
    ///
    /// Returns the sequence number of the oldest queued instance of a signal.
    ///
    /// # Parameters
    ///
    /// - `signum`: Signal number (1-based).
    ///
    /// # Returns
    ///
    /// The sequence number, or [`None`] if no instance of the signal is queued.
    ///
    pub fn oldest(&self, signum: usize) -> Option<u64> {
        self.instances(signum).map(|queued| queued.sequence).min()
    }

    ///
    /// # Description
    ///
    /// Takes the oldest queued instance of a signal.
    ///
    /// # Parameters
    ///
    /// - `signum`: Signal number (1-based).
    ///
    /// # Returns
    ///
    /// The information about the instance, or [`None`] if no instance of the signal is queued.
    ///
    pub fn take(&mut self, signum: usize) -> Option<SigInfo> {
        self.slots
            .iter_mut()
            .filter(|slot| slot.as_deref().is_some_and(|queued| is_of(queued, signum)))
            .min_by_key(|slot| slot.as_deref().map(|queued| queued.sequence))?
            .take()
            .map(|queued| queued.info)
    }

    ///
    /// # Description
    ///
    /// Discards the queued instances of a signal.
    ///
    /// # Parameters
    ///
    /// - `signum`: Signal number (1-based).
    ///
    pub fn discard(&mut self, signum: usize) {
        for slot in self.slots.iter_mut() {
            if slot.as_deref().is_some_and(|queued| is_of(queued, signum)) {
                *slot = None;
            }
        }
    }

    ///
    /// # Description
    ///
    /// Returns the signals that have queued instances.
    ///
    /// # Returns
    ///
    /// The set of signals.
    ///
    pub fn signals(&self) -> SigSet {
        self.slots
            .iter()
            .flatten()
            .filter(|queued| (1..=SIG_MAX).contains(&(queued.info.signo as usize)))
            .fold(0, |signals, queued| signals | (1u64 << (queued.info.signo - 1)))
    }

    /// Iterates over the queued instances of a signal.
    fn instances(&self, signum: usize) -> impl Iterator<Item = &QueuedSignal> {
        self.slots
            .iter()
            .flatten()
            .map(|queued| &**queued)
            .filter(move |queued| is_of(queued, signum))
    }
}
