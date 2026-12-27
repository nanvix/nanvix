// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use crate::counters::MessageCounters;

/// A VMM that records no host I/O takes the snapshot.
#[tokio::test]
async fn request_without_host_io_is_taken() {
    let request: SnapshotRequest = check_request(None).await.expect("the snapshot was refused");
    assert!(matches!(request, SnapshotRequest::Take(None)), "{request:?}");
    assert_eq!(request.status(), ::config::microvm::SNAPSHOT_STATUS_TAKEN);
}

/// A guest whose host I/O is idle gets its snapshot, while the guard holds back the messages for
/// the guest.
#[tokio::test]
async fn request_of_an_idle_guest_is_taken() {
    let host_io: HostIo = HostIo::new(MessageCounters::new());
    let request: SnapshotRequest = check_request(Some(&host_io))
        .await
        .expect("the snapshot was refused");
    assert!(matches!(request, SnapshotRequest::Take(Some(_))), "{request:?}");
    assert_eq!(request.status(), ::config::microvm::SNAPSHOT_STATUS_TAKEN);
}

/// A reply in transit to the guest makes the snapshot busy, which the guest kernel reads, so that
/// it requests the snapshot again once the guest received the reply.
#[tokio::test]
async fn request_with_a_reply_in_transit_is_busy() {
    let counters: MessageCounters = MessageCounters::new();
    let host_io: HostIo = HostIo::new(counters.clone());
    counters.increment_io_handler_messages_sent();
    let request: SnapshotRequest = check_request(Some(&host_io))
        .await
        .expect("the snapshot was refused");
    assert!(matches!(request, SnapshotRequest::Busy), "{request:?}");
    assert_eq!(request.status(), ::config::microvm::SNAPSHOT_STATUS_BUSY);

    // Like the vCPU, count the reply once the guest receives it.
    counters.increment_vmm_thread_messages_received();
    let request: SnapshotRequest = check_request(Some(&host_io))
        .await
        .expect("the snapshot was refused");
    assert!(matches!(request, SnapshotRequest::Take(Some(_))), "{request:?}");
}

/// A host file that the guest holds open refuses the snapshot, as only the guest can close it, but
/// only once the rest of the host I/O of the guest settled.
#[tokio::test]
async fn request_with_an_open_host_file_is_refused() {
    let counters: MessageCounters = MessageCounters::new();
    let host_io: HostIo = HostIo::new(counters.clone());
    counters.increment_io_handler_messages_sent();
    host_io.set_hostfs(1, false);
    let request: SnapshotRequest = check_request(Some(&host_io))
        .await
        .expect("the snapshot was refused");
    assert!(matches!(request, SnapshotRequest::Busy), "{request:?}");

    counters.increment_vmm_thread_messages_received();
    let error: ::anyhow::Error = check_request(Some(&host_io))
        .await
        .expect_err("the snapshot was not refused");
    assert_eq!(error.to_string(), "snapshot refused: live host I/O (open hostfs descriptors: 1)");
}
