// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;

/// Checks a snapshot, which must be refused because of `live`, the only live host I/O.
async fn assert_refused(host_io: &HostIo, live: &str) {
    let error: ::anyhow::Error = host_io
        .check_snapshot()
        .await
        .expect_err("the snapshot must be refused");
    assert_eq!(error.to_string(), format!("snapshot refused: live host I/O ({live})"));
}

#[tokio::test]
async fn snapshot_is_refused_while_hostfs_is_in_use() {
    let host_io: HostIo = HostIo::new(MessageCounters::new());
    host_io
        .check_snapshot()
        .await
        .expect("a VM without host I/O can take a snapshot");

    let request: HostRequest = host_io.hostfs_request();
    assert_refused(&host_io, "hostfs requests in progress: 1").await;
    host_io.set_hostfs(1, false);
    drop(request);
    assert_refused(&host_io, "open hostfs descriptors: 1").await;

    // The worker holds the first parts of a request once their frames are handled.
    host_io.set_hostfs(1, true);
    assert_refused(&host_io, "hostfs requests in progress: 1, open hostfs descriptors: 1").await;

    // A mounted hostfs whose requests completed and whose descriptors were closed is idle.
    host_io.set_hostfs(0, false);
    host_io
        .check_snapshot()
        .await
        .expect("an idle hostfs must not prevent a snapshot");
}

#[tokio::test]
async fn snapshot_is_refused_while_a_network_call_is_in_progress() {
    let host_io: HostIo = HostIo::new(MessageCounters::new());
    let call: HostRequest = host_io.network_call();
    assert_refused(&host_io, "network calls in progress: 1").await;
    drop(call);
    host_io
        .check_snapshot()
        .await
        .expect("a snapshot must be possible once the call ended");
}

#[tokio::test]
async fn messages_for_the_guest_wait_for_the_snapshot() {
    let host_io: HostIo = HostIo::new(MessageCounters::new());
    let snapshot: SnapshotGuard = host_io
        .check_snapshot()
        .await
        .expect("a VM without host I/O can take a snapshot");

    // A message that the host sends after the check, such as a signal, reaches the guest only once
    // the snapshot is taken.
    let sender: HostIo = host_io.clone();
    let delivered: ::tokio::task::JoinHandle<()> = ::tokio::spawn(async move {
        let _delivery: OwnedRwLockReadGuard<()> = sender.delivery().await;
    });
    sleep(SETTLE_INTERVAL * 10).await;
    assert!(!delivered.is_finished(), "a message must not reach the guest during a snapshot");
    drop(snapshot);
    delivered
        .await
        .expect("the message must reach the guest once the snapshot is taken");
}

#[tokio::test]
async fn snapshot_waits_for_the_messages_of_the_guest_to_be_handled() {
    let host_io: HostIo = HostIo::new(MessageCounters::new());
    host_io.count_guest_message();

    // The I/O handler handles the message while the snapshot waits.
    let handler: HostIo = host_io.clone();
    let handled: ::tokio::task::JoinHandle<()> = ::tokio::spawn(async move {
        sleep(SETTLE_INTERVAL * 10).await;
        handler.set_handled(1, 0);
    });
    host_io
        .check_snapshot()
        .await
        .expect("a message handled in time must not prevent the snapshot");
    handled.await.expect("the handler must complete");

    // A message that the I/O handler does not handle in time prevents the snapshot.
    host_io.count_guest_message();
    assert_refused(&host_io, "unhandled messages from the guest: 1").await;
}
