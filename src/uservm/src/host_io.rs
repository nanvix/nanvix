// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//!
//! Host I/O state of a User VM, which a snapshot cannot capture.
//!
//! A snapshot saves the memory and the vCPU state of the guest, but not the state that the host
//! keeps for it: the files that the hostfs worker holds open, the requests that the host serves,
//! the messages in transit between the guest and the host, and the sockets of the network daemon.
//! A guest restored from a snapshot taken while any of them is live would use descriptors that the
//! restoring host does not have, or wait for replies that never come. The I/O handler of the VM
//! records this state in a [`HostIo`], and the VMM takes no snapshot while any of it is live (see
//! [`HostIo::check_snapshot`]): it reports the snapshot busy, so that the guest requests it again
//! once the state settled, or, once the rest settled, refuses it while the guest holds a host file
//! or socket open. Messages that the host sends to the guest of its own accord, such as signals,
//! wait while a snapshot is checked and taken (see [`HostIo::delivery`]).
//!
//! The console-input subscription of `vfsd` is host state too, which the snapshot keeps instead:
//! `vfsd` takes it once, at its startup, so the host of a VM restored from a snapshot that follows
//! it notifies `vfsd` of console input without a new one (see
//! [`HostIo::restore_console_subscription`]).
//!

//==================================================================================================
// Imports
//==================================================================================================

use crate::counters::MessageCounters;
use ::anyhow::Result;
use ::log::{
    debug,
    error,
    trace,
};
use ::networkd::NetworkDaemon;
use ::std::sync::{
    Arc,
    OnceLock,
    Weak,
    atomic::{
        AtomicBool,
        AtomicUsize,
        Ordering,
    },
};
use ::tokio::sync::{
    Notify,
    OwnedRwLockReadGuard,
    OwnedRwLockWriteGuard,
    RwLock,
};

//==================================================================================================
// Structures
//==================================================================================================

///
/// # Description
///
/// Host I/O state of a User VM, which the I/O handler of the VM records, and which the VMM checks
/// before it takes a snapshot. Clones share the state.
///
#[derive(Clone)]
pub struct HostIo {
    /// State that the clones share.
    state: Arc<State>,
}

/// State of a [`HostIo`].
struct State {
    /// Counters of the messages that the host sends to the guest, and that the guest receives.
    counters: MessageCounters,
    /// Messages that the guest sent to the host.
    guest_messages: AtomicUsize,
    /// Messages of the guest that the I/O handler handled.
    handled_messages: AtomicUsize,
    /// Requests that wait in the I/O handler for the data that the guest sends after them.
    waiting_requests: AtomicUsize,
    /// hostfs requests that the host serves.
    hostfs_requests: Arc<AtomicUsize>,
    /// Whether the hostfs worker holds the first parts of a request, and waits for the others.
    hostfs_partial: AtomicBool,
    /// Files and directories that the hostfs worker holds open for the guest.
    hostfs_descriptors: AtomicUsize,
    /// Network calls that the host serves.
    network_calls: Arc<AtomicUsize>,
    /// Network daemon of the VM, whose endpoints are host sockets.
    network: OnceLock<Weak<NetworkDaemon>>,
    /// Whether the exec supervisor of a session image takes the commands of the host.
    session: AtomicBool,
    /// Lock that the host holds for reading while it delivers a message to the guest, and that a
    /// snapshot holds for writing from its check until it is taken.
    deliveries: Arc<RwLock<()>>,
    /// Whether `vfsd` took the console-input subscription of the guest, which a snapshot keeps.
    console_subscribed: AtomicBool,
    /// Notified once a snapshot restored the console-input subscription of `vfsd`.
    console_restored: Notify,
}

///
/// # Description
///
/// A request of the guest that the host serves. The host ends it, by dropping it, once it recorded
/// the effects of the request and counted its reply as in transit to the guest, but before the
/// guest can see the reply, or once it dropped the request: a snapshot that follows the reply then
/// finds the reply or its effects, but never the request.
///
pub struct HostRequest {
    /// Requests of the same kind that the host serves.
    requests: Arc<AtomicUsize>,
}

///
/// # Description
///
/// A snapshot that [`HostIo::check_snapshot`] allowed, which holds back the messages for the guest
/// until it is dropped, once the snapshot is taken.
///
#[derive(Debug)]
pub struct SnapshotGuard {
    /// Write lock of the deliveries of messages to the guest.
    _deliveries: OwnedRwLockWriteGuard<()>,
    /// Whether `vfsd` took the console-input subscription of the guest.
    console_subscribed: bool,
}

///
/// # Description
///
/// Outcome of [`HostIo::check_snapshot`] when it does not refuse the snapshot.
///
#[derive(Debug)]
pub enum SnapshotCheck {
    /// No host I/O of the guest is live: the snapshot may be taken, while the guard holds back the
    /// messages for the guest.
    Ready(SnapshotGuard),
    /// Host I/O of the guest that settles by itself, or once the guest runs on, is live, which the
    /// reason names, with the host files and sockets that the guest holds open, if any: messages of
    /// the guest that the host did not handle yet, replies in transit to the guest, or requests of
    /// the guest that wait for it, or that the host serves. The guest may request the snapshot
    /// again.
    Busy(String),
}

//==================================================================================================
// Implementations
//==================================================================================================

impl HostIo {
    ///
    /// # Description
    ///
    /// Creates the host I/O state of a VM that has no host I/O yet.
    ///
    /// # Parameters
    ///
    /// - `counters`: Counters of the messages that the host sends to the guest, and that the guest
    ///   receives.
    ///
    pub fn new(counters: MessageCounters) -> Self {
        Self {
            state: Arc::new(State {
                counters,
                guest_messages: AtomicUsize::new(0),
                handled_messages: AtomicUsize::new(0),
                waiting_requests: AtomicUsize::new(0),
                hostfs_requests: Arc::new(AtomicUsize::new(0)),
                hostfs_partial: AtomicBool::new(false),
                hostfs_descriptors: AtomicUsize::new(0),
                network_calls: Arc::new(AtomicUsize::new(0)),
                network: OnceLock::new(),
                session: AtomicBool::new(false),
                deliveries: Arc::new(RwLock::new(())),
                console_subscribed: AtomicBool::new(false),
                console_restored: Notify::new(),
            }),
        }
    }

    /// Waits until the host may deliver a message to the guest, which happens once no snapshot is
    /// being checked or taken. The memory thread delivers a message while it holds the returned
    /// permit, so that no snapshot captures the announcement of a message that it does not capture.
    pub async fn delivery(&self) -> OwnedRwLockReadGuard<()> {
        self.state.deliveries.clone().read_owned().await
    }

    /// Counts a message that the guest sends to the host. The vCPU counts each message before it
    /// forwards it to the I/O handler.
    pub fn count_guest_message(&self) {
        self.state.guest_messages.fetch_add(1, Ordering::SeqCst);
    }

    /// Records that `vfsd` took the console-input subscription of the guest, which a snapshot
    /// keeps (see [`SnapshotGuard::console_subscribed`]). The I/O handler records it as it hands
    /// the subscription to the console input broker.
    pub fn subscribe_console(&self) {
        self.state.console_subscribed.store(true, Ordering::SeqCst);
    }

    /// Restores the console-input subscription that `vfsd` took before the snapshot from which the
    /// VM was restored, which `vfsd` does not take again. The console input broker then notifies
    /// `vfsd` of input, as it did before the snapshot (see
    /// [`HostIo::console_subscription_restored`]).
    pub fn restore_console_subscription(&self) {
        self.subscribe_console();
        self.state.console_restored.notify_one();
    }

    /// Waits until a snapshot restored the console-input subscription of `vfsd` (see
    /// [`HostIo::restore_console_subscription`]).
    pub async fn console_subscription_restored(&self) {
        self.state.console_restored.notified().await;
    }

    ///
    /// # Description
    ///
    /// Records that the I/O handler handled the first messages of the guest.
    ///
    /// # Parameters
    ///
    /// - `handled`: Number of messages of the guest that the I/O handler handled.
    /// - `waiting`: Number of these messages that are requests waiting for the data that the guest
    ///   sends after them.
    ///
    pub fn set_handled(&self, handled: usize, waiting: usize) {
        // A snapshot that sees the messages handled sees the requests that they left waiting.
        self.state.waiting_requests.store(waiting, Ordering::SeqCst);
        self.state.handled_messages.store(handled, Ordering::SeqCst);
    }

    /// Starts a hostfs request, which the host serves until the returned request is dropped.
    pub fn hostfs_request(&self) -> HostRequest {
        HostRequest::start(&self.state.hostfs_requests)
    }

    ///
    /// # Description
    ///
    /// Records the state of the hostfs worker after a request. The worker records it before it
    /// replies to the request, so that the guest never sees a descriptor that is not counted.
    ///
    /// # Parameters
    ///
    /// - `descriptors`: Number of files and directories that the worker holds open for the guest.
    /// - `partial`: Whether the worker holds the first parts of a request, and waits for the others.
    ///
    pub fn set_hostfs(&self, descriptors: usize, partial: bool) {
        self.state
            .hostfs_descriptors
            .store(descriptors, Ordering::SeqCst);
        self.state.hostfs_partial.store(partial, Ordering::SeqCst);
    }

    /// Starts a network call, which the host serves until the returned request is dropped.
    pub fn network_call(&self) -> HostRequest {
        HostRequest::start(&self.state.network_calls)
    }

    /// Watches the endpoints of `network_daemon`, the network daemon of the VM, which are host
    /// sockets.
    pub fn watch_network(&self, network_daemon: &Arc<NetworkDaemon>) {
        if self
            .state
            .network
            .set(Arc::downgrade(network_daemon))
            .is_err()
        {
            error!("watch_network(): the network daemon of the VM is already watched");
        }
    }

    /// Returns whether the host serves a network call of the guest.
    pub fn network_busy(&self) -> bool {
        self.state.network_calls.load(Ordering::SeqCst) > 0
    }

    /// Records that the exec supervisor of a session image takes the commands of the host, which
    /// the host that restores a snapshot of the guest could not send it.
    pub fn open_session(&self) {
        self.state.session.store(true, Ordering::SeqCst);
    }

    ///
    /// # Description
    ///
    /// Checks that a snapshot can capture the state of the guest, which the vCPU no longer runs.
    ///
    /// The check first holds back the messages that the host sends to the guest, until the snapshot
    /// is taken: a message that the host sends of its own accord, such as a signal, would otherwise
    /// reach the guest after the check, and the snapshot would capture its announcement without the
    /// message.
    ///
    /// Most live host I/O settles by itself, or once the guest runs on: the I/O handler handles the
    /// messages that the guest sent before it requested the snapshot, which may still be on their
    /// way to it, and the host completes the requests that it serves, while the guest receives a
    /// reply in transit only as it reads it, and sends the data of a request that waits for it. The
    /// check does not wait for such I/O, as the vCPU is stopped meanwhile, but reports the snapshot
    /// busy, so that the guest requests it again later. Only the guest can close the host files and
    /// sockets that it holds open, which it keeps across any retry, so the check refuses the
    /// snapshot while any is open, once no other host I/O, which may close it, is live.
    ///
    /// # Returns
    ///
    /// On success, returns [`SnapshotCheck::Ready`] with a guard that holds back the messages for
    /// the guest until it is dropped, once the snapshot is taken, when no host I/O of the guest is
    /// live, and [`SnapshotCheck::Busy`] when host I/O that settles is.
    ///
    /// # Errors
    ///
    /// Fails with an error that names the live host I/O of the guest while it holds a host file or
    /// socket open, and no other host I/O is live, or while an exec session is open.
    ///
    pub async fn check_snapshot(&self) -> Result<SnapshotCheck> {
        let deliveries: OwnedRwLockWriteGuard<()> =
            self.state.deliveries.clone().write_owned().await;
        let state: &State = &self.state;
        let unhandled: usize = state
            .guest_messages
            .load(Ordering::SeqCst)
            .saturating_sub(state.handled_messages.load(Ordering::SeqCst));

        // A request records its effects, which are the descriptors and endpoints that it opens or
        // closes and its reply, before it ends. So read the requests first: one that ends after
        // they are read has its effects read below.
        let mut live: Vec<(&str, usize)> = vec![
            ("unhandled messages from the guest", unhandled),
            ("requests waiting for their data", state.waiting_requests.load(Ordering::SeqCst)),
            (
                "hostfs requests in progress",
                state.hostfs_requests.load(Ordering::SeqCst)
                    + usize::from(state.hostfs_partial.load(Ordering::SeqCst)),
            ),
            ("network calls in progress", state.network_calls.load(Ordering::SeqCst)),
            (
                "messages in transit to the guest",
                state
                    .counters
                    .get_io_handler_messages_sent()
                    .saturating_sub(state.counters.get_vmm_thread_messages_received()),
            ),
        ];
        let settling: bool = live.iter().any(|(_, count)| *count > 0);
        let descriptors: usize = state.hostfs_descriptors.load(Ordering::SeqCst);
        let endpoints: usize = state
            .network
            .get()
            .and_then(Weak::upgrade)
            .map_or(0, |network_daemon| network_daemon.endpoint_count());
        let sessions: usize = usize::from(state.session.load(Ordering::SeqCst));
        live.extend([
            ("open hostfs descriptors", descriptors),
            ("open network endpoints", endpoints),
            ("open exec sessions", sessions),
        ]);
        live.retain(|(_, count)| *count > 0);

        if live.is_empty() {
            trace!("check_snapshot(): no live host I/O");
            return Ok(SnapshotCheck::Ready(SnapshotGuard {
                _deliveries: deliveries,
                console_subscribed: state.console_subscribed.load(Ordering::SeqCst),
            }));
        }
        let live: Vec<String> = live
            .into_iter()
            .map(|(name, count)| format!("{name}: {count}"))
            .collect();
        let reason: String = format!("live host I/O ({})", live.join(", "));
        if settling && sessions == 0 {
            debug!("check_snapshot(): snapshot busy: {reason}");
            return Ok(SnapshotCheck::Busy(reason));
        }
        let reason: String = format!("snapshot refused: {reason}");
        error!("check_snapshot(): {reason}");
        anyhow::bail!(reason)
    }
}

impl HostRequest {
    /// Starts a request of the kind that `requests` counts.
    fn start(requests: &Arc<AtomicUsize>) -> Self {
        requests.fetch_add(1, Ordering::SeqCst);
        Self {
            requests: requests.clone(),
        }
    }
}

impl SnapshotGuard {
    /// Returns whether `vfsd` took the console-input subscription of the guest, which the snapshot
    /// must keep.
    pub fn console_subscribed(&self) -> bool {
        self.console_subscribed
    }
}

impl Drop for HostRequest {
    fn drop(&mut self) {
        self.requests.fetch_sub(1, Ordering::SeqCst);
    }
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(test)]
mod tests;
