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
    sync::{
        mpsc,
        oneshot,
    },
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

#[tokio::test]
async fn cancelled_gateway_release_keeps_gateway() {
    let tmp_dir: TempDir = TempDir::new().expect("failed to create temporary directory");
    let path: PathBuf = tmp_dir.path().join("gateway.sock");
    ::std::fs::write(&path, b"").expect("failed to create gateway socket file");
    let path_str: &str = path.to_str().expect("temporary path is not valid UTF-8");
    let mut gateway: Option<Gateway> = Some(Gateway {
        bridge: tokio::spawn(::std::future::pending()),
        _path: GatewayEndpointPath::new(path_str).expect("failed to inspect gateway socket"),
    });
    // A request that is cancelled before the bridge task stops, as closing its connection does,
    // leaves the gateway to the next request that releases it, which waits for the task to stop.
    let cancelled: bool = ::tokio::select! {
        biased;
        () = Gateway::release(&mut gateway) => false,
        () = ::std::future::ready(()) => true,
    };
    assert!(cancelled && gateway.is_some(), "gateway should be kept until its bridge stops");
    Gateway::release(&mut gateway).await;
    assert!(gateway.is_none() && !path.exists(), "gateway should be released after its bridge");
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

/// Builds a standalone state whose VMs fail to boot right away, as their kernel does not exist, and
/// whose gateway endpoint is bound at `gateway_path`.
fn failing_vm_state(tmp_dir: &TempDir, gateway_path: &::std::path::Path) -> Arc<StandaloneState> {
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
    Arc::new(StandaloneState::new(config))
}

/// Builds a NEW message for a program that does not exist.
fn missing_program(tmp_dir: &TempDir) -> message::New {
    message::New {
        tenant_id: "tenant".to_string(),
        app_name: "app".to_string(),
        program: tmp_dir
            .path()
            .join("program.elf")
            .to_string_lossy()
            .into_owned(),
        program_args: String::new(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn serve_wait_keeps_vm_until_kill() {
    let tmp_dir: TempDir = TempDir::new().expect("failed to create temporary directory");
    let gateway_path: PathBuf = tmp_dir.path().join("gateway.sock");
    let state: Arc<StandaloneState> = failing_vm_state(&tmp_dir, &gateway_path);
    let new_response: message::NewResponse =
        HttpClient::serve_new(state.clone(), &missing_program(&tmp_dir))
            .await
            .expect("failed to start VM");
    let wait_message: message::Wait = message::Wait {
        user_vm_id: new_response.user_vm_id,
    };

    // Every WAIT request gets the exit code, and none of them releases the gateway endpoint.
    for _ in 0..2 {
        let wait_response: message::WaitResponse =
            HttpClient::serve_wait(state.clone(), &wait_message)
                .await
                .expect("failed to wait for VM");
        assert_eq!(wait_response.exit_code, -1, "VM without a kernel should fail");
    }
    // Requests for another VM fail, and leave this one alone.
    let other_vm_id: UserVmIdentifier = UserVmIdentifier::new(u32::from(STANDALONE_VM_ID) + 1);
    let wait_other: message::Wait = message::Wait {
        user_vm_id: other_vm_id,
    };
    assert!(HttpClient::serve_wait(state.clone(), &wait_other)
        .await
        .is_err());
    let kill_other: message::Kill = message::Kill {
        user_vm_id: other_vm_id,
    };
    assert!(HttpClient::serve_kill(state.clone(), &kill_other)
        .await
        .is_err());
    assert!(!state.has_running_vm().await, "VM should no longer be running");
    assert!(gateway_path.exists(), "gateway socket should outlive the VM until KILL");

    let kill_message: message::Kill = message::Kill {
        user_vm_id: new_response.user_vm_id,
    };
    let kill_response: message::KillResponse = HttpClient::serve_kill(state.clone(), &kill_message)
        .await
        .expect("failed to kill VM");
    assert_eq!(kill_response.exit_code, -1, "KILL should report the exit code of the VM");
    assert!(!gateway_path.exists(), "gateway socket should be removed when KILL completes");

    // The exit code is kept once the VM exited.
    let wait_response: message::WaitResponse = HttpClient::serve_wait(state.clone(), &wait_message)
        .await
        .expect("failed to wait for VM after KILL");
    assert_eq!(wait_response.exit_code, -1, "WAIT after KILL should report the exit code");
}

#[tokio::test(flavor = "multi_thread")]
async fn serve_new_replaces_exited_vm() {
    let tmp_dir: TempDir = TempDir::new().expect("failed to create temporary directory");
    let gateway_path: PathBuf = tmp_dir.path().join("gateway.sock");
    let state: Arc<StandaloneState> = failing_vm_state(&tmp_dir, &gateway_path);
    for _ in 0..2 {
        let new_response: message::NewResponse =
            HttpClient::serve_new(state.clone(), &missing_program(&tmp_dir))
                .await
                .expect("NEW should replace a VM that exited");
        assert!(gateway_path.exists(), "gateway socket should exist once the VM starts");
        let wait_message: message::Wait = message::Wait {
            user_vm_id: new_response.user_vm_id,
        };
        let wait_response: message::WaitResponse =
            HttpClient::serve_wait(state.clone(), &wait_message)
                .await
                .expect("failed to wait for VM");
        assert_eq!(wait_response.exit_code, -1, "VM without a kernel should fail");
    }

    state.cleanup().await;
    assert!(!gateway_path.exists(), "gateway socket should be removed by the cleanup");
}

#[tokio::test]
async fn serve_wait_fails_without_vm() {
    let tmp_dir: TempDir = TempDir::new().expect("failed to create temporary directory");
    let state: Arc<StandaloneState> =
        failing_vm_state(&tmp_dir, &tmp_dir.path().join("gateway.sock"));
    let wait_message: message::Wait = message::Wait {
        user_vm_id: STANDALONE_VM_ID,
    };
    assert!(
        HttpClient::serve_wait(state, &wait_message).await.is_err(),
        "WAIT should fail when no VM was started"
    );
}

#[tokio::test]
async fn requests_share_exit_code_of_running_vm() {
    let (exit_tx, exit_rx): (oneshot::Sender<Result<u16>>, oneshot::Receiver<Result<u16>>) =
        oneshot::channel();
    let (exit_code_tx, exit_code_rx): (watch::Sender<Option<i32>>, watch::Receiver<Option<i32>>) =
        watch::channel(None);
    let wait = async move {
        exit_rx
            .await
            .unwrap_or_else(|_| Err(anyhow::anyhow!("fake VM vanished")))
    };
    let supervisor: JoinHandle<()> = tokio::spawn(report_exit_code(wait, exit_code_tx));

    // Three requests wait for the VM, which still runs. Cancelling one of them, as closing its
    // connection does, leaves the VM and the other requests alone.
    let requests: Vec<JoinHandle<Result<i32>>> = (0..3)
        .map(|_| tokio::spawn(HttpClient::wait_for_exit(exit_code_rx.clone())))
        .collect();
    requests[0].abort();
    ::tokio::task::yield_now().await;
    assert!(!supervisor.is_finished(), "VM should still be supervised");
    assert!(exit_tx.send(Ok(3)).is_ok(), "VM should still run");
    for request in requests.into_iter().skip(1) {
        let code: i32 = request
            .await
            .expect("request task failed")
            .expect("request failed");
        assert_eq!(code, 3, "every request should get the exit code of the VM");
    }
}
