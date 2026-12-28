// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Pseudo-terminal pairs.
//!
//! A pair joins a master, which every open of `/dev/ptmx` allocates, to a slave, `/dev/pts/<n>`,
//! where `n` is the index of the pair. The bytes written to the master are the input of the slave:
//! they go through the line discipline of the slave, which echoes them to the master and makes them
//! readable from the slave, cooked as the terminal attributes of the slave say. The bytes written
//! to the slave, and that echo, are its output, which the master reads, with each newline preceded
//! by a carriage return while `OPOST` and `ONLCR` are set. Each pair has its own line discipline,
//! so its terminal attributes and its window size are its own; the terminal-control requests of a
//! master reach those of its slave, as on Linux.
//!
//! # Lifetime
//!
//! The slave of a new pair is locked: opening it fails with `EIO` until `unlockpt()` unlocks it.
//! Each open of the master or of the slave is an open file description, which `dup()` and `fork()`
//! share as for any other file. Closing the master hangs the slave up: the slave leaves `/dev/pts`,
//! a read of it returns the input left and then end-of-file, and a write to it fails with `EIO`.
//! Once every slave that was opened is closed, a read of the master returns the output left and
//! then fails with `EIO`, until the slave is opened again. The master can still write, as on Linux:
//! its input waits for the next slave. A pair, and its index, are reclaimed once its master and
//! every slave are closed.
//!
//! # Flow
//!
//! The input and the output of a slave are bounded queues. A read or a write that cannot complete
//! reports that it would block, and the daemon parks the caller on the wait channel of the queue,
//! which [`PtyEnd::read_channel()`] and [`PtyEnd::write_channel()`] name, as it parks the callers
//! of a pipe on the identity of the pipe. Echo that does not fit in the output is dropped.
//!
//! # Limits
//!
//! The pairs carry data only: a slave is never a controlling terminal. `TIOCSCTTY` fails on it, the
//! characters that `ISIG` enables flush its input but signal no process, and closing the master
//! sends no `SIGHUP`.

//==================================================================================================
// Modules
//==================================================================================================

mod pty_end;
mod pty_pair;

//==================================================================================================
// Imports
//==================================================================================================

use self::pty_pair::PtyPair;
use crate::descriptor::AccessMode;
use ::alloc::{
    collections::BTreeMap,
    sync::{
        Arc,
        Weak,
    },
    vec::Vec,
};
use ::core::sync::atomic::{
    AtomicU64,
    Ordering,
};
use ::fat32::Fat32Error;
use ::spin::Mutex;

//==================================================================================================
// Re-Exports
//==================================================================================================

pub use self::pty_end::{
    PtyEnd,
    PtySide,
};

//==================================================================================================
// Constants
//==================================================================================================

/// Maximum number of pseudo-terminal pairs that exist at once.
///
/// The index of a pair names its slave, and is the minor number of the device of the slave, so it
/// stays below `256`.
pub const PTY_MAX: u32 = 64;

/// Capacity of the input queue of a slave, which holds the pending line and the cooked input.
pub(crate) const INPUT_CAPACITY: usize = 4096;

/// Capacity of the output queue of a slave, which holds the bytes that its master did not read.
pub(crate) const OUTPUT_CAPACITY: usize = 4096;

/// Flag of the wait channels of the pairs, which keeps them apart from the identities of pipes.
///
/// Pipe identities count up from one, and never reach this bit.
const CHANNEL_FLAG: u64 = 1 << 63;

//==================================================================================================
// Global State
//==================================================================================================

/// Pairs by index. A pair is dropped with its last end, which frees its index.
static PAIRS: Mutex<BTreeMap<u32, Weak<PtyPair>>> = Mutex::new(BTreeMap::new());

/// Wait channel of the input of the next pair; the channel of its output is the next one.
///
/// Channels are never reused, so a stale wakeup never reaches the wrong pair.
static NEXT_CHANNEL: AtomicU64 = AtomicU64::new(CHANNEL_FLAG);

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Allocates a pair at the lowest free index, and opens its master with the access `access_mode`.
///
/// The slave of the pair is locked.
///
/// # Errors
///
/// Returns [`Fat32Error::NoSpace`] if [`PTY_MAX`] pairs exist.
pub fn open_master(access_mode: AccessMode) -> Result<PtyEnd, Fat32Error> {
    let pair: Arc<PtyPair> = {
        let mut pairs: spin::MutexGuard<'_, BTreeMap<u32, Weak<PtyPair>>> = PAIRS.lock();
        pairs.retain(|_, pair| pair.strong_count() > 0);
        let index: u32 = (0..PTY_MAX)
            .find(|index| !pairs.contains_key(index))
            .ok_or(Fat32Error::NoSpace)?;
        let channel: u64 = NEXT_CHANNEL.fetch_add(2, Ordering::Relaxed);
        let pair: Arc<PtyPair> = Arc::new(PtyPair::new(index, channel));
        pairs.insert(index, Arc::downgrade(&pair));
        pair
    };
    Ok(PtyEnd::new(pair, PtySide::Master, access_mode))
}

/// Opens the slave of the pair whose index is `index`, with the access `access_mode`.
///
/// # Errors
///
/// - [`Fat32Error::NotFound`] if the pair does not exist or its master is closed.
/// - [`Fat32Error::IoError`] if the slave is locked.
pub fn open_slave(index: u32, access_mode: AccessMode) -> Result<PtyEnd, Fat32Error> {
    let pair: Arc<PtyPair> = lookup(index).ok_or(Fat32Error::NotFound)?;
    pair.attach_slave()?;
    Ok(PtyEnd::new(pair, PtySide::Slave, access_mode))
}

/// Returns whether the slave of the pair whose index is `index` exists: the pair exists and its
/// master is open.
pub fn slave_exists(index: u32) -> bool {
    lookup(index).is_some_and(|pair| pair.master_open())
}

/// Returns the indices of the slaves that exist, in increasing order.
pub fn slave_indices() -> Vec<u32> {
    let pairs: Vec<Arc<PtyPair>> = PAIRS.lock().values().filter_map(Weak::upgrade).collect();
    pairs
        .iter()
        .filter(|pair| pair.master_open())
        .map(|pair| pair.index())
        .collect()
}

/// Returns the other wait channel of the pair that `channel` belongs to, or `None` if `channel` is
/// not the channel of a pair.
///
/// A read or a write on one channel of a pair can change what the other channel waits for (a write
/// to the master echoes to its output), so the daemon revives the callers parked on both.
pub fn peer_channel(channel: u64) -> Option<u64> {
    (channel & CHANNEL_FLAG != 0).then_some(channel ^ 1)
}

/// Returns the pair whose index is `index`, if it exists.
fn lookup(index: u32) -> Option<Arc<PtyPair>> {
    let pair: Option<Arc<PtyPair>> = PAIRS.lock().get(&index).and_then(Weak::upgrade);
    pair
}

//==================================================================================================
// Tests
//==================================================================================================

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests;
