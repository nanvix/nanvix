// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Correlation state of forwarded hostfs operations.
//!
//! vfsd forwards each hostfs operation under a fresh [`OperationId`] and tracks it in an
//! [`OperationTable`] until the reply of hostfsd arrives. The table bounds that state and recovers
//! it when replies do not arrive:
//!
//! - When a caller stops waiting (process exit, exec, or cancellation), its operation leaves a
//!   tombstone. The tombstone keeps the identifier reserved, so that a late reply cannot complete
//!   another operation, and records the cleanup that the reply still needs (the descriptor that a
//!   successful open returns must be closed remotely). It expires after a fixed window and is then
//!   reclaimed when capacity is needed.
//! - A watchdog declares the backend lost when callers wait for a whole period without any reply.
//!   The waiting operations are handed back to be failed, their identifiers are quarantined as
//!   tombstones, and new operations are refused until the table is revived.
//!
//! Active operations and tombstones share a fixed capacity.

use crate::{
    OperationId,
    OperationIdAllocator,
};
use ::alloc::{
    collections::BTreeMap,
    vec::Vec,
};
use ::core::time::Duration;
use ::sys::time::SystemTime;

/// Cleanup that a reply still needs after its caller stopped waiting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LateReply {
    /// The reply is dropped.
    Discard,
    /// The reply answers an open, and a descriptor that it returns must be closed remotely.
    CloseOpened,
    /// The reply answers an offset-sensitive operation on this remote descriptor. Later
    /// offset-sensitive operations on the descriptor wait until the reply arrives or the
    /// tombstone expires.
    Io(i32),
}

/// An operation tracked by an [`OperationTable`].
pub trait TrackedOperation {
    /// Returns the cleanup that a late reply would need, or `None` if the backend already replied
    /// (for example, to a completed read that waits for its caller).
    fn late_reply(&self) -> Option<LateReply>;
}

/// Reason why an [`OperationTable`] refuses a new operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The backend was declared lost, and the table was not revived since.
    Lost,
    /// Active operations and tombstones fill the table.
    Full,
}

/// Verdict at the end of a watchdog period.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Watchdog {
    /// No caller waits, so the watchdog is now disarmed.
    Idle,
    /// The backend replied, or a caller started to wait, during the period. The watchdog stays
    /// armed for another period.
    Rearm,
    /// Callers waited for the whole period without any reply, so the backend is lost.
    Stalled,
}

/// Identifier of an operation whose caller stopped waiting.
struct Tombstone {
    /// Cleanup that the late reply needs.
    late_reply: LateReply,
    /// Instant after which the identifier may be reclaimed.
    expires: SystemTime,
}

/// Operations forwarded to the backend, tombstones, and backend liveness.
pub struct OperationTable<T> {
    /// Operations tracked under their identifiers.
    active: BTreeMap<OperationId, T>,
    /// Identifiers whose late replies may still arrive.
    tombstones: BTreeMap<OperationId, Tombstone>,
    /// Allocator of operation identifiers.
    allocator: OperationIdAllocator,
    /// Maximum number of active operations and tombstones.
    capacity: usize,
    /// Lifetime of a tombstone.
    window: Duration,
    /// Whether the backend was declared lost.
    lost: bool,
    /// Counter of backend replies and of starts of a wait.
    progress: u64,
    /// Value of `progress` when the current watchdog period started, if the watchdog is armed.
    watchdog: Option<u64>,
}

impl<T: TrackedOperation> OperationTable<T> {
    /// Creates an empty table holding at most `capacity` active operations and tombstones, whose
    /// tombstones expire after `window`.
    pub fn new(capacity: usize, window: Duration) -> Self {
        Self {
            active: BTreeMap::new(),
            tombstones: BTreeMap::new(),
            allocator: OperationIdAllocator::new(),
            capacity,
            window,
            lost: false,
            progress: 0,
            watchdog: None,
        }
    }

    /// Checks whether a new operation may be forwarded.
    ///
    /// When the table is full, expired tombstones are reclaimed first. `clock` returns the current
    /// instant and is called only in that case.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Lost`] while the backend is lost, and [`Refusal::Full`] if no capacity is
    /// left.
    pub fn admit(&mut self, clock: impl FnOnce() -> SystemTime) -> Result<(), Refusal> {
        if self.lost {
            return Err(Refusal::Lost);
        }
        if self.is_full() && !self.tombstones.is_empty() {
            let now: SystemTime = clock();
            self.tombstones
                .retain(|_, tombstone| tombstone.expires > now);
        }
        if self.is_full() {
            return Err(Refusal::Full);
        }
        Ok(())
    }

    /// Allocates an identifier that no active operation or tombstone uses.
    pub fn allocate(&mut self) -> OperationId {
        self.allocator
            .alloc(|id| self.active.contains_key(id) || self.tombstones.contains_key(id))
    }

    /// Tracks a forwarded operation under `id`.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Full`] if no capacity is left.
    pub fn insert(&mut self, id: OperationId, op: T) -> Result<(), Refusal> {
        if self.is_full() {
            return Err(Refusal::Full);
        }
        self.track(id, op);
        Ok(())
    }

    /// Tracks again an operation that was removed to be completed, but still waits for its caller.
    ///
    /// Unlike [`insert`](Self::insert), this never fails: the operation held its slot until it was
    /// removed.
    pub fn restore(&mut self, id: OperationId, op: T) {
        self.track(id, op);
    }

    /// Returns the operation tracked under `id`.
    pub fn get_mut(&mut self, id: OperationId) -> Option<&mut T> {
        self.active.get_mut(&id)
    }

    /// Stops tracking the operation under `id`, typically because its reply arrived.
    pub fn remove(&mut self, id: OperationId) -> Option<T> {
        self.active.remove(&id)
    }

    /// Returns the tracked operations and their identifiers.
    pub fn operations(&self) -> impl Iterator<Item = (&OperationId, &T)> {
        self.active.iter()
    }

    /// Stops tracking the operation under `id` because its caller stopped waiting.
    ///
    /// If the reply is still due, the identifier becomes a tombstone that expires after the window
    /// of the table, counted from `now`.
    pub fn abandon(&mut self, id: OperationId, now: SystemTime) -> Option<T> {
        let op: T = self.active.remove(&id)?;
        if let Some(late_reply) = op.late_reply() {
            self.bury(id, late_reply, now);
        }
        Some(op)
    }

    /// Consumes the tombstone of `id` when its late reply arrives, and returns the cleanup that the
    /// reply needs.
    pub fn take_tombstone(&mut self, id: OperationId) -> Option<LateReply> {
        self.tombstones
            .remove(&id)
            .map(|tombstone| tombstone.late_reply)
    }

    /// Returns whether an unexpired tombstone waits for an offset-sensitive reply on `remote_fd`.
    ///
    /// `clock` returns the current instant and is called only if such a tombstone exists.
    pub fn has_io_tombstone(&self, remote_fd: i32, clock: impl FnOnce() -> SystemTime) -> bool {
        let mut io_tombstones = self
            .tombstones
            .values()
            .filter(|tombstone| tombstone.late_reply == LateReply::Io(remote_fd))
            .peekable();
        if io_tombstones.peek().is_none() {
            return false;
        }
        let now: SystemTime = clock();
        io_tombstones.any(|tombstone| tombstone.expires > now)
    }

    /// Records a reply from the backend.
    pub fn note_reply(&mut self) {
        self.progress = self.progress.wrapping_add(1);
    }

    /// Starts a watchdog period if a caller waits and the watchdog is disarmed.
    ///
    /// Returns `true` if a period started; the owner must then call
    /// [`check_watchdog`](Self::check_watchdog) once the period has elapsed.
    pub fn arm_watchdog(&mut self) -> bool {
        if self.watchdog.is_some() || !self.has_waiters() {
            return false;
        }
        self.watchdog = Some(self.progress);
        true
    }

    /// Ends a watchdog period.
    ///
    /// The backend is stalled if callers waited during the whole period and it sent no reply. On
    /// [`Watchdog::Rearm`], the owner must check the watchdog again after another period.
    pub fn check_watchdog(&mut self) -> Watchdog {
        let Some(start) = self.watchdog.take() else {
            return Watchdog::Idle;
        };
        if !self.has_waiters() {
            return Watchdog::Idle;
        }
        if self.progress != start {
            self.watchdog = Some(self.progress);
            return Watchdog::Rearm;
        }
        Watchdog::Stalled
    }

    /// Declares the backend lost and abandons the operations that wait for a reply, as
    /// [`abandon_waiting`](Self::abandon_waiting) does.
    ///
    /// New operations are refused until [`revive`](Self::revive).
    pub fn fail_all(&mut self, now: SystemTime) -> Vec<(OperationId, T)> {
        self.lost = true;
        self.abandon_waiting(now)
    }

    /// Abandons the operations that wait for a reply and disarms the watchdog, for example because
    /// no watchdog period can guard them.
    ///
    /// Returns those operations, so that their callers can be failed. Their identifiers stay
    /// quarantined as tombstones that expire after the window of the table, counted from `now`.
    /// Operations that already got their reply stay tracked.
    pub fn abandon_waiting(&mut self, now: SystemTime) -> Vec<(OperationId, T)> {
        self.watchdog = None;
        let waiting: Vec<OperationId> = self
            .active
            .iter()
            .filter_map(|(id, op)| op.late_reply().map(|_| *id))
            .collect();
        let mut abandoned: Vec<(OperationId, T)> = Vec::with_capacity(waiting.len());
        for id in waiting {
            if let Some(op) = self.abandon(id, now) {
                abandoned.push((id, op));
            }
        }
        abandoned
    }

    /// Accepts new operations again after the backend was declared lost.
    ///
    /// Quarantined identifiers stay reserved until their tombstones expire. Returns whether the
    /// backend was lost.
    pub fn revive(&mut self) -> bool {
        ::core::mem::replace(&mut self.lost, false)
    }

    /// Returns whether the backend was declared lost and the table was not revived since.
    pub fn is_lost(&self) -> bool {
        self.lost
    }

    /// Returns whether active operations and tombstones fill the table.
    fn is_full(&self) -> bool {
        self.active.len() + self.tombstones.len() >= self.capacity
    }

    /// Returns whether a tracked operation waits for a reply.
    fn has_waiters(&self) -> bool {
        self.active.values().any(|op| op.late_reply().is_some())
    }

    /// Tracks an operation, counting the start of a wait as progress for the watchdog.
    fn track(&mut self, id: OperationId, op: T) {
        if op.late_reply().is_some() && !self.has_waiters() {
            self.progress = self.progress.wrapping_add(1);
        }
        self.active.insert(id, op);
    }

    /// Turns `id` into a tombstone that expires after the window of the table, counted from `now`.
    fn bury(&mut self, id: OperationId, late_reply: LateReply, now: SystemTime) {
        let expires: SystemTime = now.checked_add_duration(&self.window).unwrap_or(now);
        self.tombstones.insert(
            id,
            Tombstone {
                late_reply,
                expires,
            },
        );
    }
}

#[cfg(test)]
mod tests;
