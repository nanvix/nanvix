// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! End of a pseudo-terminal pair.

//==================================================================================================
// Imports
//==================================================================================================

use super::pty_pair::{
    PairState,
    PtyPair,
    READ_EVENTS,
    WRITE_EVENTS,
};
use crate::{
    descriptor::AccessMode,
    line_discipline::LineDiscipline,
    pipe::{
        PipeReadOutcome,
        PipeWriteOutcome,
    },
};
use ::alloc::sync::Arc;
use ::fat32::Fat32Error;
use ::sysapi::ffi::c_short;

//==================================================================================================
// Enumerations
//==================================================================================================

/// Side of a pseudo-terminal pair.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PtySide {
    /// The master, which `/dev/ptmx` opens.
    Master,
    /// The slave, `/dev/pts/<n>`.
    Slave,
}

//==================================================================================================
// Structures
//==================================================================================================

/// An open file description of the master or of the slave of a pseudo-terminal pair.
///
/// Dropping the end records that the description is closed, which may hang its pair up (see
/// [`crate::pty`]).
pub struct PtyEnd {
    /// Pair that the end belongs to.
    pair: Arc<PtyPair>,
    /// Side of the pair that the end opens.
    side: PtySide,
    /// Access permitted by this open file description.
    access_mode: AccessMode,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl PtyEnd {
    /// Creates an end of `pair`, whose state already counts it.
    pub(crate) fn new(pair: Arc<PtyPair>, side: PtySide, access_mode: AccessMode) -> Self {
        Self {
            pair,
            side,
            access_mode,
        }
    }

    /// Returns the side of the pair that the end opens.
    pub fn side(&self) -> PtySide {
        self.side
    }

    /// Returns the index of the pair, which names its slave `/dev/pts/<index>`.
    pub fn index(&self) -> u32 {
        self.pair.index()
    }

    /// Returns whether reads are permitted.
    pub fn readable(&self) -> bool {
        self.access_mode.readable()
    }

    /// Returns whether writes are permitted.
    pub fn writable(&self) -> bool {
        self.access_mode.writable()
    }

    /// Returns the wait channel of the queue that a read of the end takes from: the output of the
    /// slave for the master, and its input for the slave.
    pub fn read_channel(&self) -> u64 {
        match self.side {
            PtySide::Master => self.pair.output_channel(),
            PtySide::Slave => self.pair.input_channel(),
        }
    }

    /// Returns the wait channel of the queue that a write to the end adds to: the input of the
    /// slave for the master, and its output for the slave.
    pub fn write_channel(&self) -> u64 {
        match self.side {
            PtySide::Master => self.pair.input_channel(),
            PtySide::Slave => self.pair.output_channel(),
        }
    }

    /// Copies the bytes that a read of the end returns, without consuming them.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::InvalidFd`] if the end is not open for reading.
    /// - [`Fat32Error::IoError`] if the end is the master, no output is left, and every slave that
    ///   was opened has been closed.
    pub fn peek(&self, buf: &mut [u8]) -> Result<PipeReadOutcome, Fat32Error> {
        if !self.readable() {
            return Err(Fat32Error::InvalidFd);
        }
        let state: spin::MutexGuard<'_, PairState> = self.pair.state();
        match self.side {
            PtySide::Master => state.master_peek(buf),
            PtySide::Slave => Ok(state.slave_peek(buf)),
        }
    }

    /// Consumes up to `count` bytes that [`PtyEnd::peek()`] reported, or the end-of-file that it
    /// reported on the slave if `count` is zero, and returns how many bytes it consumed.
    ///
    /// # Errors
    ///
    /// Returns [`Fat32Error::InvalidFd`] if the end is not open for reading.
    pub fn consume(&self, count: usize) -> Result<usize, Fat32Error> {
        if !self.readable() {
            return Err(Fat32Error::InvalidFd);
        }
        let mut state: spin::MutexGuard<'_, PairState> = self.pair.state();
        Ok(match self.side {
            PtySide::Master => state.master_consume(count),
            PtySide::Slave => state.slave_consume(count),
        })
    }

    /// Writes to the end the bytes that fit, and reports that it would block if none fits.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::InvalidFd`] if the end is not open for writing.
    /// - [`Fat32Error::IoError`] if the end is a slave and the master is closed.
    pub fn write(&self, buf: &[u8]) -> Result<PipeWriteOutcome, Fat32Error> {
        if !self.writable() {
            return Err(Fat32Error::InvalidFd);
        }
        let mut state: spin::MutexGuard<'_, PairState> = self.pair.state();
        match self.side {
            PtySide::Master => Ok(state.master_write(buf)),
            PtySide::Slave => state.slave_write(buf),
        }
    }

    /// Returns the events that complete at once on the end.
    ///
    /// A read event requires an end open for reading, and a write event one open for writing.
    pub fn poll(&self, events: c_short) -> c_short {
        let mut requested: c_short = events;
        if !self.readable() {
            requested &= !READ_EVENTS;
        }
        if !self.writable() {
            requested &= !WRITE_EVENTS;
        }
        let state: spin::MutexGuard<'_, PairState> = self.pair.state();
        match self.side {
            PtySide::Master => state.master_poll(requested),
            PtySide::Slave => state.slave_poll(requested),
        }
    }

    /// Calls `operation` on the line discipline of the slave, and returns what it returns.
    pub fn with_discipline<R>(&self, operation: impl FnOnce(&mut LineDiscipline) -> R) -> R {
        operation(self.pair.state().discipline())
    }

    /// Locks (`true`) or unlocks (`false`) the slave of the pair against opening.
    pub fn set_locked(&self, locked: bool) {
        self.pair.state().set_locked(locked);
    }
}

impl Drop for PtyEnd {
    /// Records that the open file description is closed.
    ///
    /// Only the state of the pair changes here: reviving the callers parked on its channels is the
    /// daemon's responsibility.
    fn drop(&mut self) {
        let mut state: spin::MutexGuard<'_, PairState> = self.pair.state();
        match self.side {
            PtySide::Master => state.close_master(),
            PtySide::Slave => state.close_slave(),
        }
    }
}
