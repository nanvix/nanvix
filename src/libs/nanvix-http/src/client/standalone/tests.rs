// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use ::nanvix_sandbox_config::{
    HostFilter,
    HostIngress,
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
use ::uservm::teardown::TaskEnd;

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
        Vec::new(),
        Vec::new(),
        None,
        NetworkingMode::Disabled,
        HostFilter::default(),
        HostIngress::default(),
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
        ..message::New::default()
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
    assert_eq!(kill_response.exit_code, Some(-1), "VM without a kernel should fail");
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
        Vec::new(),
        Vec::new(),
        None,
        NetworkingMode::Disabled,
        HostFilter::default(),
        HostIngress::default(),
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
        ..message::New::default()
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
    assert_eq!(kill_response.exit_code, Some(-1), "KILL should report the exit code of the VM");
    assert!(!gateway_path.exists(), "gateway socket should be removed when KILL completes");

    // The exit code is kept once the VM exited.
    let wait_response: message::WaitResponse = HttpClient::serve_wait(state.clone(), &wait_message)
        .await
        .expect("failed to wait for VM after KILL");
    assert_eq!(wait_response.exit_code, -1, "WAIT after KILL should report the exit code");
}

#[tokio::test(flavor = "multi_thread")]
async fn serve_kill_with_signal_reports_exit_code_of_exited_vm() {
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
    HttpClient::serve_wait(state.clone(), &wait_message)
        .await
        .expect("failed to wait for VM");

    // A signal no longer reaches the guest of a VM that exited: the KILL request reports the exit
    // code of the VM, and releases its gateway endpoint, as for SIGKILL.
    let kill_message: message::Kill = message::Kill {
        user_vm_id: new_response.user_vm_id,
        signal: Some(15),
    };
    let kill_response: message::KillResponse = HttpClient::serve_kill(state.clone(), &kill_message)
        .await
        .expect("failed to kill VM");
    assert_eq!(kill_response.exit_code, Some(-1), "KILL should report the exit code of the VM");
    assert!(!gateway_path.exists(), "gateway socket should be removed when KILL completes");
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
    let (exit_code_tx, exit_code_rx): (
        watch::Sender<Option<VmExit>>,
        watch::Receiver<Option<VmExit>>,
    ) = watch::channel(None);
    let wait = async move {
        exit_rx
            .await
            .unwrap_or_else(|_| Err(anyhow::anyhow!("fake VM vanished")))
    };
    let (_kills_tx, kills_rx): (mpsc::Sender<i32>, mpsc::Receiver<i32>) = mpsc::channel(1);
    let supervisor: JoinHandle<()> = tokio::spawn(report_exit_code(
        wait,
        || None,
        || {},
        KILL_STOP_TIMEOUT,
        kills_rx,
        exit_code_tx,
    ));

    // Three requests wait for the VM, which still runs. Cancelling one of them, as closing its
    // connection does, leaves the VM and the other requests alone.
    let requests: Vec<JoinHandle<Result<VmExit>>> = (0..3)
        .map(|_| tokio::spawn(HttpClient::wait_for_exit(exit_code_rx.clone())))
        .collect();
    requests[0].abort();
    ::tokio::task::yield_now().await;
    assert!(!supervisor.is_finished(), "VM should still be supervised");
    assert!(exit_tx.send(Ok(3)).is_ok(), "VM should still run");
    for request in requests.into_iter().skip(1) {
        let exit: VmExit = request
            .await
            .expect("request task failed")
            .expect("request failed");
        assert_eq!(exit.code, 3, "every request should get the exit code of the VM");
    }
}

/// Shared sender that makes a fake VM exit, until the VM exits.
type FakeVmExit = Arc<::std::sync::Mutex<Option<oneshot::Sender<Result<u16>>>>>;

/// Fake VM under supervision: the queue of KILL requests of its supervisor, the sender that makes
/// it exit, a queue that gets each request to stop it, and the channel of its exit.
type FakeVm =
    (mpsc::Sender<i32>, FakeVmExit, mpsc::UnboundedReceiver<()>, watch::Receiver<Option<VmExit>>);

/// Time that a fake VM has to stop once a KILL request asks it to, before its supervisor aborts it.
const FAKE_VM_STOP_TIMEOUT: Duration = Duration::from_millis(100);

/// Starts supervising a fake VM, which exits with what is sent through its exit sender. Once
/// acknowledged, a request to stop it makes it exit with what `stopped` returns, as the shutdown
/// path of its orchestrator does, unless it already exited: the request then stays unacknowledged,
/// as when the orchestrator cleans up after the guest exited. If `stopped` returns nothing, the VM
/// does not stop, until its supervisor aborts it, which makes it fail.
fn supervise_fake_vm(stopped: fn() -> Option<Result<u16>>) -> FakeVm {
    let (exit_tx, exit_rx): (oneshot::Sender<Result<u16>>, oneshot::Receiver<Result<u16>>) =
        oneshot::channel();
    let exit: FakeVmExit = Arc::new(::std::sync::Mutex::new(Some(exit_tx)));
    let stopper: FakeVmExit = exit.clone();
    let aborter: FakeVmExit = exit.clone();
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
        let mut running: ::std::sync::MutexGuard<'_, Option<oneshot::Sender<Result<u16>>>> =
            stopper.lock().expect("fake VM lock poisoned");
        if let Some(exit) = running.take() {
            let _ = acknowledgment.send(());
            match stopped() {
                Some(status) => {
                    let _ = exit.send(status);
                },
                None => *running = Some(exit),
            }
        }
        drop(running);
        let _ = stops_tx.send(());
        Some(acknowledged)
    };
    let abort = move || {
        if let Some(exit) = aborter.lock().expect("fake VM lock poisoned").take() {
            let _ = exit.send(Err(anyhow::anyhow!("aborted")));
        }
    };
    let (kills_tx, kills_rx): (mpsc::Sender<i32>, mpsc::Receiver<i32>) = mpsc::channel(1);
    let (exit_code_tx, exit_code_rx): (
        watch::Sender<Option<VmExit>>,
        watch::Receiver<Option<VmExit>>,
    ) = watch::channel(None);
    tokio::spawn(report_exit_code(wait, stop, abort, FAKE_VM_STOP_TIMEOUT, kills_rx, exit_code_tx));
    (kills_tx, exit, stops_rx, exit_code_rx)
}

#[tokio::test]
async fn kill_reports_signal_of_first_request_that_stops_vm() {
    let (kills, _exit, _stops, exit_code) = supervise_fake_vm(|| Some(Ok(0)));
    kills
        .send(143)
        .await
        .expect("supervisor should take the request");
    // A later request does not change the exit code of the VM.
    let _ = kills.try_send(137);
    let exit: VmExit = HttpClient::wait_for_exit(exit_code)
        .await
        .expect("supervisor should report the exit code");
    assert_eq!(
        exit.code, 143,
        "KILL should report 128 + the signal of the request that stopped it"
    );
}

#[tokio::test]
async fn kill_keeps_exit_status_of_vm_that_shut_down() {
    let (kills, exit, mut stops, exit_code) = supervise_fake_vm(|| Some(Ok(0)));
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
    let exit: VmExit = HttpClient::wait_for_exit(exit_code)
        .await
        .expect("supervisor should report the exit code");
    assert_eq!(exit.code, 3, "a VM that exited on its own should keep its exit status");
}

#[tokio::test]
async fn unclean_shutdown_keeps_exit_code_of_vm() {
    fn unclean(status: u16) -> Result<u16> {
        UncleanShutdown::check(Ok(status), TaskEnd::Failed, TaskEnd::Running)
    }

    // A KILL request stops a VM that does not shut down cleanly.
    let (kills, _exit, _stops, exit_code) = supervise_fake_vm(|| Some(unclean(0)));
    kills
        .send(143)
        .await
        .expect("supervisor should take the request");
    let killed: VmExit = HttpClient::wait_for_exit(exit_code)
        .await
        .expect("supervisor should report the exit code");
    assert_eq!(killed.code, 143, "KILL should report 128 + the signal of the request");

    // The guest of such a VM exits on its own.
    let (_kills, exit, _stops, exit_code) = supervise_fake_vm(|| None);
    let exit_tx: oneshot::Sender<Result<u16>> = exit
        .lock()
        .expect("fake VM lock poisoned")
        .take()
        .expect("fake VM already exited");
    assert!(exit_tx.send(unclean(3)).is_ok(), "supervisor should wait for the VM");
    let exited: VmExit = HttpClient::wait_for_exit(exit_code)
        .await
        .expect("supervisor should report the exit code");
    assert_eq!(exited.code, 3, "WAIT should report the exit status of the guest");
}

#[tokio::test]
async fn kill_requests_fail_for_vm_aborted_after_failing_to_stop() {
    let (kills, _exit, _stops, exit_code) = supervise_fake_vm(|| None);
    // A first KILL request asks the VM to stop, and is cancelled right away, as closing its
    // connection does. A second one arrives meanwhile, and would wait for the VM longer than its
    // supervisor, which aborts the VM all the same once it fails to stop in time.
    kills
        .send(143)
        .await
        .expect("supervisor should take the request");
    ::tokio::time::sleep(FAKE_VM_STOP_TIMEOUT / 2).await;
    let killed: Result<i32> =
        HttpClient::kill_vm(exit_code.clone(), kills, 137, 10 * FAKE_VM_STOP_TIMEOUT).await;
    assert!(killed.is_err(), "KILL should fail for an aborted VM: {killed:?}");
    // WAIT requests get the exit code of a failed VM.
    let reported: Result<Result<VmExit>, Elapsed> =
        timeout(10 * FAKE_VM_STOP_TIMEOUT, HttpClient::wait_for_exit(exit_code.clone())).await;
    let exit: VmExit = reported
        .expect("supervisor should abort the VM")
        .expect("supervisor should report the exit code");
    assert!(exit.aborted, "the supervisor should report that it aborted the VM");
    assert_eq!(exit.code, VM_FAILURE_EXIT_CODE, "an aborted VM should report a failure");
    // A KILL request whose signal no longer reaches the guest fails as well.
    let exited: Result<i32> = HttpClient::exit_within(exit_code, FAKE_VM_STOP_TIMEOUT).await;
    assert!(exited.is_err(), "KILL with a signal should fail for an aborted VM: {exited:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn requests_for_replaced_vm_fail() {
    let tmp_dir: TempDir = TempDir::new().expect("failed to create temporary directory");
    let state: Arc<StandaloneState> =
        failing_vm_state(&tmp_dir, &tmp_dir.path().join("gateway.sock"));
    let mut vm_ids: Vec<UserVmIdentifier> = Vec::new();
    for _ in 0..2 {
        let new_response: message::NewResponse =
            HttpClient::serve_new(state.clone(), &missing_program(&tmp_dir))
                .await
                .expect("NEW should replace a VM that exited");
        let wait_message: message::Wait = message::Wait {
            user_vm_id: new_response.user_vm_id,
        };
        HttpClient::serve_wait(state.clone(), &wait_message)
            .await
            .expect("failed to wait for VM");
        vm_ids.push(new_response.user_vm_id);
    }
    assert_ne!(vm_ids[0], vm_ids[1], "each VM should get an identifier of its own");

    // A late KILL request for the replaced VM must not stop the VM that replaced it.
    let kill_message: message::Kill = message::Kill {
        user_vm_id: vm_ids[0],
        signal: None,
    };
    assert!(
        HttpClient::serve_kill(state.clone(), &kill_message)
            .await
            .is_err(),
        "KILL for a replaced VM should fail"
    );
    state.cleanup().await;
}

#[test]
fn killed_exit_code_adds_signal_to_128() {
    assert_eq!(killed_exit_code(None), Some(137), "KILL should default to SIGKILL");
    assert_eq!(killed_exit_code(Some(15)), Some(143));
    assert_eq!(killed_exit_code(Some(MAX_KILL_SIGNAL)), Some(192));
    assert_eq!(killed_exit_code(Some(0)), None, "0 is not a signal");
    assert_eq!(killed_exit_code(Some(MAX_KILL_SIGNAL + 1)), None);
}
