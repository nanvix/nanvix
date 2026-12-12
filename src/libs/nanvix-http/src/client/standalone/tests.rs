// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use ::nanvix_sandbox_config::{
    HostFilter,
    NetworkingMode,
};
use ::std::{
    path::PathBuf,
    time::Duration,
};
use ::tempfile::TempDir;
use ::tokio::{
    io::{
        DuplexStream,
        ReadHalf,
        WriteHalf,
    },
    sync::mpsc,
    time::{
        error::Elapsed,
        timeout,
    },
};

/// Time after which a gateway bridge is deemed to keep relaying input.
const INPUT_RELAY_TIMEOUT: Duration = Duration::from_secs(5);

#[tokio::test]
async fn gateway_endpoint_path_removes_socket_on_drop() {
    let tmp_dir: TempDir = TempDir::new().expect("failed to create temporary directory");
    let path: PathBuf = tmp_dir.path().join("gateway.sock");
    let path_str: &str = path.to_str().expect("temporary path is not valid UTF-8");
    let (endpoint, gateway_path): (GatewayEndpoint, GatewayEndpointPath) =
        bind_gateway_endpoint(path_str)
            .await
            .expect("failed to bind gateway endpoint");
    assert_eq!(gateway_path.as_str(), path_str);
    assert!(path.exists(), "gateway socket should exist once bound");

    // The socket file must go away with its path, even while the listener is still open.
    drop(gateway_path);
    assert!(!path.exists(), "gateway socket should be removed along with its path");
    drop(endpoint);
}

#[tokio::test]
async fn gateway_endpoint_path_leaves_replaced_socket_alone() {
    let tmp_dir: TempDir = TempDir::new().expect("failed to create temporary directory");
    let path: PathBuf = tmp_dir.path().join("gateway.sock");
    let path_str: &str = path.to_str().expect("temporary path is not valid UTF-8");
    let (old_endpoint, old_gateway_path): (GatewayEndpoint, GatewayEndpointPath) =
        bind_gateway_endpoint(path_str)
            .await
            .expect("failed to bind gateway endpoint");
    // Another daemon that is configured with the same path binds its own gateway endpoint
    // there, which replaces the socket file.
    let (new_endpoint, new_gateway_path): (GatewayEndpoint, GatewayEndpointPath) =
        bind_gateway_endpoint(path_str)
            .await
            .expect("failed to bind replacing gateway endpoint");

    drop(old_gateway_path);
    assert!(path.exists(), "replacing gateway socket should be left alone");
    drop(new_gateway_path);
    assert!(!path.exists(), "gateway socket should be removed along with its path");
    drop(old_endpoint);
    drop(new_endpoint);
}

#[tokio::test]
async fn cancelled_bridge_stops_relaying_input() {
    let (mut consumer, endpoint): (DuplexStream, DuplexStream) = ::tokio::io::duplex(64);
    let (reader, writer): (ReadHalf<DuplexStream>, WriteHalf<DuplexStream>) =
        ::tokio::io::split(endpoint);
    let (output_tx, output_rx): (mpsc::Sender<Vec<u8>>, mpsc::Receiver<Vec<u8>>) = mpsc::channel(1);
    let (input_tx, mut input_rx): (mpsc::Sender<Vec<u8>>, mpsc::Receiver<Vec<u8>>) =
        mpsc::channel(1);
    let bridge: JoinHandle<()> = tokio::spawn(run_bridge(reader, writer, output_rx, input_tx));

    // Once the consumer gets the output of the guest, the bridge relays both directions.
    assert!(output_tx.send(b"hi".to_vec()).await.is_ok());
    let mut output: [u8; 2] = [0u8; 2];
    assert!(consumer.read_exact(&mut output).await.is_ok());

    // Aborting the bridge, as tearing the VM down does, while the consumer and the guest keep their
    // ends open must stop the input relay all the same, which closes the connection.
    bridge.abort();
    assert!(bridge.await.is_err_and(|error| error.is_cancelled()));
    let input: Result<Option<Vec<u8>>, Elapsed> =
        timeout(INPUT_RELAY_TIMEOUT, input_rx.recv()).await;
    assert!(matches!(input, Ok(None)), "input relay should stop with the bridge: {input:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn serve_kill_removes_gateway_socket() {
    let tmp_dir: TempDir = TempDir::new().expect("failed to create temporary directory");
    let gateway_path: PathBuf = tmp_dir.path().join("gateway.sock");
    // VMs fail to boot right away, as their kernel does not exist.
    let config: StandaloneConfig = StandaloneConfig::new(
        tmp_dir
            .path()
            .join("missing-kernel.elf")
            .to_string_lossy()
            .into_owned(),
        None,
        None,
        None,
        None,
        None,
        NetworkingMode::Disabled,
        HostFilter::default(),
        #[cfg(feature = "gdb")]
        None,
        Some(gateway_path.to_string_lossy().into_owned()),
    );
    let state: Arc<StandaloneState> = Arc::new(StandaloneState::new(config));

    let new_message: message::New = message::New {
        tenant_id: "tenant".to_string(),
        app_name: "app".to_string(),
        program: tmp_dir
            .path()
            .join("program.elf")
            .to_string_lossy()
            .into_owned(),
        program_args: String::new(),
    };
    let new_response: message::NewResponse = HttpClient::serve_new(state.clone(), &new_message)
        .await
        .expect("failed to start VM");
    assert!(gateway_path.exists(), "gateway socket should exist while the VM is running");

    let kill_message: message::Kill = message::Kill {
        user_vm_id: new_response.user_vm_id,
    };
    let kill_response: message::KillResponse = HttpClient::serve_kill(state.clone(), &kill_message)
        .await
        .expect("failed to kill VM");
    assert_eq!(kill_response.exit_code, -1, "VM without a kernel should fail");
    // The reply to the KILL request is built from the returned response, so the socket must
    // be gone by the time the client learns that the VM exited.
    assert!(!gateway_path.exists(), "gateway socket should be removed when KILL completes");
    assert!(!state.has_running_vm().await, "VM should no longer be running");
}
