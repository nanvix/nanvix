// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use ::tokio::time::{
    Duration,
    sleep,
};

/// Time for which a test checks that a message for the guest waits for a snapshot.
const DELIVERY_WAIT: Duration = Duration::from_millis(10);

/// Checks a snapshot, which must be refused because of `live`, the live host I/O.
async fn assert_refused(host_io: &HostIo, live: &str) {
    let error: ::anyhow::Error = host_io
        .check_snapshot()
        .await
        .expect_err("the snapshot must be refused");
    assert_eq!(error.to_string(), format!("snapshot refused: live host I/O ({live})"));
}

/// Checks a snapshot, which must be busy because of `live`, the live host I/O.
async fn assert_busy(host_io: &HostIo, live: &str) {
    let check: SnapshotCheck = host_io
        .check_snapshot()
        .await
        .expect("the snapshot must not be refused");
    let reason: String = match check {
        SnapshotCheck::Busy(reason) => Ok(reason),
        SnapshotCheck::Ready(_) => Err("the snapshot is ready"),
    }
    .expect("the snapshot must be busy");
    assert_eq!(reason, format!("live host I/O ({live})"));
}

/// Checks a snapshot, which must be ready, and returns its guard.
async fn assert_ready(host_io: &HostIo) -> SnapshotGuard {
    let check: SnapshotCheck = host_io
        .check_snapshot()
        .await
        .expect("the snapshot must not be refused");
    match check {
        SnapshotCheck::Ready(guard) => Ok(guard),
        SnapshotCheck::Busy(reason) => Err(reason),
    }
    .expect("the snapshot must not be busy")
}

#[tokio::test]
async fn snapshot_waits_for_hostfs_and_is_refused_while_its_files_are_open() {
    let host_io: HostIo = HostIo::new(MessageCounters::new());
    assert_ready(&host_io).await;

    let request: HostRequest = host_io.hostfs_request();
    assert_busy(&host_io, "hostfs requests in progress: 1").await;
    host_io.set_hostfs(1, false);
    drop(request);
    assert_refused(&host_io, "open hostfs descriptors: 1").await;

    // The worker holds the first parts of a request once their frames are handled. The request may
    // close the file, so the snapshot waits for it.
    host_io.set_hostfs(1, true);
    assert_busy(&host_io, "hostfs requests in progress: 1, open hostfs descriptors: 1").await;

    // A mounted hostfs whose requests completed and whose descriptors were closed is idle.
    host_io.set_hostfs(0, false);
    assert_ready(&host_io).await;
}

#[tokio::test]
async fn snapshot_is_busy_while_a_network_call_is_in_progress() {
    let host_io: HostIo = HostIo::new(MessageCounters::new());
    let call: HostRequest = host_io.network_call();
    assert_busy(&host_io, "network calls in progress: 1").await;
    drop(call);
    assert_ready(&host_io).await;
}

#[tokio::test]
async fn messages_for_the_guest_wait_for_the_snapshot() {
    let host_io: HostIo = HostIo::new(MessageCounters::new());
    let snapshot: SnapshotGuard = assert_ready(&host_io).await;

    // A message that the host sends after the check, such as a signal, reaches the guest only once
    // the snapshot is taken.
    let sender: HostIo = host_io.clone();
    let delivered: ::tokio::task::JoinHandle<()> = ::tokio::spawn(async move {
        let _delivery: OwnedRwLockReadGuard<()> = sender.delivery().await;
    });
    sleep(DELIVERY_WAIT).await;
    assert!(!delivered.is_finished(), "a message must not reach the guest during a snapshot");
    drop(snapshot);
    delivered
        .await
        .expect("the message must reach the guest once the snapshot is taken");
}

#[tokio::test]
async fn snapshot_is_busy_until_the_messages_of_the_guest_are_handled() {
    let host_io: HostIo = HostIo::new(MessageCounters::new());
    host_io.count_guest_message();
    assert_busy(&host_io, "unhandled messages from the guest: 1").await;

    // The message may close a host file that the guest holds open, so the snapshot waits for it.
    host_io.set_hostfs(1, false);
    assert_busy(&host_io, "unhandled messages from the guest: 1, open hostfs descriptors: 1").await;
    host_io.set_hostfs(0, false);
    host_io.set_handled(1, 0);
    assert_ready(&host_io).await;
}
