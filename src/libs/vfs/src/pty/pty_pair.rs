// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! State that the ends of a pseudo-terminal pair share.

//==================================================================================================
// Imports
//==================================================================================================

use super::{
    INPUT_CAPACITY,
    OUTPUT_CAPACITY,
};
use crate::{
    line_discipline::{
        ConsoleReadOutcome,
        LineDiscipline,
        TerminalSignal,
    },
    pipe::{
        PipeReadOutcome,
        PipeWriteOutcome,
    },
};
use ::alloc::{
    collections::{
        vec_deque::Drain,
        VecDeque,
    },
    vec::Vec,
};
use ::fat32::Fat32Error;
use ::spin::Mutex;
use ::sysapi::{
    ffi::c_short,
    poll::{
        poll_errors::POLLHUP,
        poll_flags::{
            POLLIN,
            POLLOUT,
            POLLRDNORM,
            POLLWRNORM,
        },
    },
    sys_ioctl::Winsize,
    termios::{
        ONLCR,
        OPOST,
    },
};

//==================================================================================================
// Constants
//==================================================================================================

/// Events that report a read that does not block.
pub(super) const READ_EVENTS: c_short = POLLIN | POLLRDNORM;

/// Events that report a write that does not block.
pub(super) const WRITE_EVENTS: c_short = POLLOUT | POLLWRNORM;

//==================================================================================================
// Structures
//==================================================================================================

/// A pseudo-terminal pair.
pub(crate) struct PtyPair {
    /// Index of the pair, which names its slave `/dev/pts/<index>`.
    index: u32,
    /// Wait channel of the input of the slave; that of its output is the next one.
    channel: u64,
    /// State that the ends of the pair share.
    state: Mutex<PairState>,
}

/// State that the ends of a pseudo-terminal pair share.
pub(crate) struct PairState {
    /// Line discipline of the slave: its terminal attributes, its window size, and its input.
    discipline: LineDiscipline,
    /// Output of the slave, which the master reads.
    output: VecDeque<u8>,
    /// Whether the master is open.
    master_open: bool,
    /// Number of open file descriptions of the slave.
    slaves: u32,
    /// Whether every slave that was opened has been closed since.
    slaves_closed: bool,
    /// Whether the slave cannot be opened.
    locked: bool,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl PtyPair {
    /// Creates a pair whose master is open, and whose slave is locked.
    pub(crate) fn new(index: u32, channel: u64) -> Self {
        Self {
            index,
            channel,
            state: Mutex::new(PairState::new()),
        }
    }

    /// Returns the index of the pair.
    pub(crate) fn index(&self) -> u32 {
        self.index
    }

    /// Returns the wait channel of the input of the slave.
    pub(crate) fn input_channel(&self) -> u64 {
        self.channel
    }

    /// Returns the wait channel of the output of the slave.
    pub(crate) fn output_channel(&self) -> u64 {
        self.channel | 1
    }

    /// Returns whether the master is open.
    pub(crate) fn master_open(&self) -> bool {
        self.state.lock().master_open
    }

    /// Locks the state of the pair.
    pub(crate) fn state(&self) -> spin::MutexGuard<'_, PairState> {
        self.state.lock()
    }

    /// Records that a slave is opened.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::NotFound`] if the master is closed.
    /// - [`Fat32Error::IoError`] if the slave is locked.
    pub(crate) fn attach_slave(&self) -> Result<(), Fat32Error> {
        let mut state: spin::MutexGuard<'_, PairState> = self.state.lock();
        if !state.master_open {
            return Err(Fat32Error::NotFound);
        }
        if state.locked {
            return Err(Fat32Error::IoError);
        }
        state.slaves += 1;
        state.slaves_closed = false;
        Ok(())
    }
}

impl PairState {
    /// Creates the state of a new pair: the master is open, the slave is locked, and the terminal
    /// has the attributes of the console and an empty window size, as on Linux.
    fn new() -> Self {
        let mut discipline: LineDiscipline = LineDiscipline::default();
        discipline.winsize = Winsize::default();
        // The echo goes through the output processing of the slave, as on Linux.
        discipline.set_unprocessed_echo(true);
        Self {
            discipline,
            output: VecDeque::new(),
            master_open: true,
            slaves: 0,
            slaves_closed: false,
            locked: true,
        }
    }

    /// Returns the line discipline of the slave.
    pub(crate) fn discipline(&mut self) -> &mut LineDiscipline {
        &mut self.discipline
    }

    /// Locks (`true`) or unlocks (`false`) the slave against opening.
    pub(crate) fn set_locked(&mut self, locked: bool) {
        self.locked = locked;
    }

    /// Copies the output that a read of the master returns, without consuming it.
    ///
    /// # Errors
    ///
    /// Returns [`Fat32Error::IoError`] if no output is left and every slave that was opened has
    /// been closed.
    pub(crate) fn master_peek(&self, buf: &mut [u8]) -> Result<PipeReadOutcome, Fat32Error> {
        if buf.is_empty() {
            return Ok(PipeReadOutcome::Read(0));
        }
        if self.output.is_empty() {
            return if self.slaves_closed {
                Err(Fat32Error::IoError)
            } else {
                Ok(PipeReadOutcome::WouldBlock)
            };
        }
        let n: usize = buf.len().min(self.output.len());
        for (dst, src) in buf.iter_mut().zip(self.output.iter().take(n)) {
            *dst = *src;
        }
        Ok(PipeReadOutcome::Read(n))
    }

    /// Consumes up to `count` bytes of output, and returns how many it consumed.
    pub(crate) fn master_consume(&mut self, count: usize) -> usize {
        let n: usize = count.min(self.output.len());
        let _dropped: Drain<'_, u8> = self.output.drain(..n);
        n
    }

    /// Feeds the input that the master writes to the line discipline of the slave, and queues its
    /// echo as output of the slave. Echo that does not fit in the output is dropped. While no slave
    /// is open, the input waits for the next one, as on Linux.
    pub(crate) fn master_write(&mut self, buf: &[u8]) -> PipeWriteOutcome {
        if buf.is_empty() {
            return PipeWriteOutcome::Wrote(0);
        }
        let (consumed, echo): (usize, Vec<u8>) =
            self.discipline.push_input_bounded(buf, INPUT_CAPACITY);
        // A slave is never a controlling terminal, so its signal characters signal no process.
        let _signals: Vec<TerminalSignal> = self.discipline.take_signals();
        let _echoed: usize = self.queue_output(&echo);
        match consumed {
            0 => PipeWriteOutcome::WouldBlock,
            consumed => PipeWriteOutcome::Wrote(consumed),
        }
    }

    /// Copies the input that a read of the slave returns, without consuming it.
    pub(crate) fn slave_peek(&self, buf: &mut [u8]) -> PipeReadOutcome {
        match self.discipline.peek(buf) {
            ConsoleReadOutcome::Read(n) => PipeReadOutcome::Read(n),
            ConsoleReadOutcome::Eof => PipeReadOutcome::Eof,
            ConsoleReadOutcome::WouldBlock => PipeReadOutcome::WouldBlock,
        }
    }

    /// Consumes up to `count` bytes of input, or the end-of-file that the input reported if `count`
    /// is zero, and returns how many bytes it consumed.
    pub(crate) fn slave_consume(&mut self, count: usize) -> usize {
        self.discipline.consume(count)
    }

    /// Queues the output that the slave writes, for the master to read.
    ///
    /// # Errors
    ///
    /// Returns [`Fat32Error::IoError`] if the master is closed.
    pub(crate) fn slave_write(&mut self, buf: &[u8]) -> Result<PipeWriteOutcome, Fat32Error> {
        if buf.is_empty() {
            return Ok(PipeWriteOutcome::Wrote(0));
        }
        if !self.master_open {
            return Err(Fat32Error::IoError);
        }
        Ok(match self.queue_output(buf) {
            0 => PipeWriteOutcome::WouldBlock,
            consumed => PipeWriteOutcome::Wrote(consumed),
        })
    }

    /// Queues as output of the slave the bytes of `buf` that fit, with each newline preceded by a
    /// carriage return while `OPOST` and `ONLCR` are set, and returns how many it queued.
    fn queue_output(&mut self, buf: &[u8]) -> usize {
        let crlf: bool = self.maps_newlines();
        let mut consumed: usize = 0;
        for &byte in buf {
            let expanded: bool = crlf && byte == b'\n';
            let needed: usize = if expanded { 2 } else { 1 };
            if self.output.len() + needed > OUTPUT_CAPACITY {
                break;
            }
            if expanded {
                self.output.push_back(b'\r');
            }
            self.output.push_back(byte);
            consumed += 1;
        }
        consumed
    }

    /// Returns whether a carriage return precedes each newline of output (`OPOST` and `ONLCR`).
    fn maps_newlines(&self) -> bool {
        let flags: u32 = self.discipline.termios.c_oflag;
        flags & OPOST != 0 && flags & ONLCR != 0
    }

    /// Returns the events that complete at once on the master.
    pub(crate) fn master_poll(&self, events: c_short) -> c_short {
        let mut revents: c_short = 0;
        if !self.output.is_empty() {
            revents |= events & READ_EVENTS;
        }
        if self.slaves_closed {
            revents |= POLLHUP;
        }
        if self.discipline.queued() < INPUT_CAPACITY {
            revents |= events & WRITE_EVENTS;
        }
        revents
    }

    /// Returns the events that complete at once on the slave.
    pub(crate) fn slave_poll(&self, events: c_short) -> c_short {
        let mut revents: c_short = 0;
        // Ready when a read returns a byte or end-of-file at once. Reads, like polls, honor `VMIN`
        // only when it and `VTIME` are zero, so one queued byte is enough in raw mode.
        if matches!(self.slave_peek(&mut [0; 1]), PipeReadOutcome::Read(1) | PipeReadOutcome::Eof) {
            revents |= events & READ_EVENTS;
        }
        // A write progresses whatever its first byte, so a newline that a carriage return precedes
        // must fit too.
        let room: usize = if self.maps_newlines() { 2 } else { 1 };
        if !self.master_open {
            revents |= POLLHUP;
        } else if self.output.len() + room <= OUTPUT_CAPACITY {
            revents |= events & WRITE_EVENTS;
        }
        revents
    }

    /// Records that the master is closed, which hangs the slave up.
    pub(crate) fn close_master(&mut self) {
        self.master_open = false;
        // A read of the slave returns the input left, then end-of-file.
        self.discipline.push_eof();
        // No master reads the output anymore.
        self.output = VecDeque::new();
    }

    /// Records that a slave is closed.
    pub(crate) fn close_slave(&mut self) {
        self.slaves = self.slaves.saturating_sub(1);
        if self.slaves == 0 {
            self.slaves_closed = true;
        }
    }
}
