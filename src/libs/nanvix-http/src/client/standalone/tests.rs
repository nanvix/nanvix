// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use ::nanvix_sandbox_config::{
    HostFilter,
    NetworkingMode,
};
use ::std::path::PathBuf;
use ::tempfile::TempDir;
use ::tokio::sync::oneshot;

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

    // A KILL request stops a VM that still runs, so wait for this VM to fail on its own first.
    let wait_message: message::Wait = message::Wait {
        user_vm_id: new_response.user_vm_id,
    };
    HttpClient::serve_wait(state.clone(), &wait_message)
        .await
        .expect("failed to wait for VM");
    let kill_message: message::Kill = message::Kill {
        user_vm_id: new_response.user_vm_id,
        signal: None,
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
        signal: None,
    };
    assert!(HttpClient::serve_kill(state.clone(), &kill_other)
        .await
        .is_err());
    assert!(!state.has_running_vm().await, "VM should no longer be running");
    assert!(gateway_path.exists(), "gateway socket should outlive the VM until KILL");

    let kill_message: message::Kill = message::Kill {
        user_vm_id: new_response.user_vm_id,
        signal: None,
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
    let (_kills_tx, kills_rx): (mpsc::Sender<i32>, mpsc::Receiver<i32>) = mpsc::channel(1);
    let supervisor: JoinHandle<()> =
        tokio::spawn(report_exit_code(wait, || None, kills_rx, exit_code_tx));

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

/// Shared sender that makes a fake VM exit, until the VM exits.
type FakeVmExit = Arc<::std::sync::Mutex<Option<oneshot::Sender<Result<u16>>>>>;

/// Fake VM under supervision: the queue of KILL requests of its supervisor, the sender that makes
/// it exit, a queue that gets each request to stop it, and the channel of its exit code.
type FakeVm =
    (mpsc::Sender<i32>, FakeVmExit, mpsc::UnboundedReceiver<()>, watch::Receiver<Option<i32>>);

/// Starts supervising a fake VM, which exits with what is sent through its exit sender. Once
/// acknowledged, a request to stop it makes it exit with `stopped`, as the shutdown path of its
/// orchestrator does, unless it already exited: the request then stays unacknowledged, as when the
/// orchestrator cleans up after the guest exited.
fn supervise_fake_vm(stopped: fn() -> Result<u16>) -> FakeVm {
    let (exit_tx, exit_rx): (oneshot::Sender<Result<u16>>, oneshot::Receiver<Result<u16>>) =
        oneshot::channel();
    let exit: FakeVmExit = Arc::new(::std::sync::Mutex::new(Some(exit_tx)));
    let stopper: FakeVmExit = exit.clone();
    let (stops_tx, stops_rx): (mpsc::UnboundedSender<()>, mpsc::UnboundedReceiver<()>) =
        mpsc::unbounded_channel();
    let wait = async move {
        exit_rx
            .await
            .unwrap_or_else(|_| Err(anyhow::anyhow!("fake VM vanished")))
    };
    let stop = move || {
        let (acknowledgment, acknowledged): (oneshot::Sender<()>, oneshot::Receiver<()>) =
            oneshot::channel();
        if let Some(exit) = stopper.lock().expect("fake VM lock poisoned").take() {
            let _ = acknowledgment.send(());
            let _ = exit.send(stopped());
        }
        let _ = stops_tx.send(());
        Some(acknowledged)
    };
    let (kills_tx, kills_rx): (mpsc::Sender<i32>, mpsc::Receiver<i32>) = mpsc::channel(1);
    let (exit_code_tx, exit_code_rx): (watch::Sender<Option<i32>>, watch::Receiver<Option<i32>>) =
        watch::channel(None);
    tokio::spawn(report_exit_code(wait, stop, kills_rx, exit_code_tx));
    (kills_tx, exit, stops_rx, exit_code_rx)
}

#[tokio::test]
async fn kill_reports_signal_of_first_request_that_stops_vm() {
    let (kills, _exit, _stops, exit_code) = supervise_fake_vm(|| Ok(0));
    kills
        .send(143)
        .await
        .expect("supervisor should take the request");
    // A later request does not change the exit code of the VM.
    let _ = kills.try_send(137);
    let code: i32 = HttpClient::wait_for_exit(exit_code)
        .await
        .expect("supervisor should report the exit code");
    assert_eq!(code, 143, "KILL should report 128 + the signal of the request that stopped the VM");
}

#[tokio::test]
async fn kill_keeps_exit_status_of_vm_that_shut_down() {
    let (kills, exit, mut stops, exit_code) = supervise_fake_vm(|| Ok(0));
    // The guest exits on its own, and its orchestrator, which cleans up, never takes the request to
    // stop the VM that a KILL request makes meanwhile.
    let exit_tx: oneshot::Sender<Result<u16>> = exit
        .lock()
        .expect("fake VM lock poisoned")
        .take()
        .expect("fake VM already exited");
    kills
        .send(143)
        .await
        .expect("supervisor should take the request");
    stops
        .recv()
        .await
        .expect("supervisor should ask the VM to stop");
    assert!(exit_tx.send(Ok(3)).is_ok(), "supervisor should wait for the VM");
    let code: i32 = HttpClient::wait_for_exit(exit_code)
        .await
        .expect("supervisor should report the exit code");
    assert_eq!(code, 3, "a VM that exited on its own should keep its exit status");
}

#[tokio::test]
async fn kill_reports_failure_of_vm_that_fails_to_stop() {
    let (kills, _exit, _stops, exit_code) = supervise_fake_vm(|| Err(anyhow::anyhow!("aborted")));
    kills
        .send(143)
        .await
        .expect("supervisor should take the request");
    let code: i32 = HttpClient::wait_for_exit(exit_code)
        .await
        .expect("supervisor should report the exit code");
    assert_eq!(code, VM_FAILURE_EXIT_CODE, "a VM that failed to stop should report a failure");
}

#[test]
fn killed_exit_code_adds_signal_to_128() {
    assert_eq!(killed_exit_code(None), Some(137), "KILL should default to SIGKILL");
    assert_eq!(killed_exit_code(Some(15)), Some(143));
    assert_eq!(killed_exit_code(Some(MAX_KILL_SIGNAL)), Some(192));
    assert_eq!(killed_exit_code(Some(0)), None, "0 is not a signal");
    assert_eq!(killed_exit_code(Some(MAX_KILL_SIGNAL + 1)), None);
}
