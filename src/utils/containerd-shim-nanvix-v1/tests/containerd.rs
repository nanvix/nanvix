// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Tests of the shim from the side of containerd, which need no Nanvix binaries: they start the shim
//! as containerd does, and send requests to its ttrpc server.
//!
//! On Unix, the shim creates its socket in `/run/containerd`, so the tests are skipped unless they
//! run as root.

mod common;

use std::time::Duration;

use containerd_shim_protos::{
    api,
    shim_async::{
        Client,
        TaskClient,
    },
};

/// Time within which the shim must exit once asked to.
const EXIT_TIMEOUT: Duration = Duration::from_secs(10);

/// The `start` action returns once the server that it spawned listens, although the server keeps
/// running, and reports the address of the server, which then serves requests. The server exits
/// once a `Shutdown` request finds no task left, and then no longer listens.
#[tokio::test]
async fn start_returns_once_server_listens() {
    if !common::can_listen() {
        eprintln!("SKIP: the shim needs root to create its socket in /run/containerd.");
        return;
    }

    let bundle: tempfile::TempDir = tempfile::tempdir().expect("failed to create a directory");
    let shim: common::Shim = common::start(bundle.path(), "task");
    assert!(common::process_runs(shim.pid), "the shim server is not running");
    let address: String = std::fs::read_to_string(bundle.path().join("address"))
        .expect("the start action wrote no address file");
    assert_eq!(address, shim.address);

    let client: TaskClient = common::connect(&shim).await;
    let connected: api::ConnectResponse = client
        .connect(common::context(), &api::ConnectRequest::new())
        .await
        .expect("Connect failed");
    assert_eq!(connected.shim_pid, shim.pid, "the address is not served by the shim server");

    client
        .shutdown(common::context(), &api::ShutdownRequest::new())
        .await
        .expect("Shutdown failed");
    drop(client);
    assert!(
        common::wait_for_exit(shim.pid, EXIT_TIMEOUT).await,
        "the shim server did not exit after Shutdown"
    );
    assert!(
        Client::connect(&shim.address).await.is_err(),
        "the shim still listens after it exited"
    );
}
