// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::{
    kill_exit_status,
    ExitState,
    KillRequest,
    NanvixRuntimeConfig,
    PreparedSandbox,
    StandaloneRuntime,
    WorkloadRuntime,
    WorkloadState,
    UNKNOWN_EXIT_STATUS,
};
use std::{
    path::PathBuf,
    time::Duration,
};
use tokio::{
    io::{
        AsyncReadExt,
        AsyncWriteExt,
    },
    net::{
        TcpListener,
        TcpStream,
    },
    sync::watch,
};

/// Status line of a reply of nanvixd to a request that it serves.
const OK: &str = "HTTP/1.1 200 OK";

/// Status line of a reply of nanvixd to a KILL request that it rejects.
const REJECTED: &str = "HTTP/1.1 500 Internal Server Error";

/// Body of a reply of nanvixd to a KILL request that it rejects, because another one took the VM.
const REJECTED_BODY: &str =
    r#"{"code":"KILL_REQUEST_FAILED","message":"no VM is running in standalone mode"}"#;

/// Signal that `ctr task kill` sends by default.
const SIGTERM: u32 = 15;

/// Time after which `wait()` is deemed to hang.
const WAIT_TIMEOUT: Duration = Duration::from_secs(10);

/// Builds a reply of nanvixd to a KILL request, as its HTTP server sends it.
fn reply(status_line: &str, body: &str) -> String {
    format!(
        "{status_line}\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
        body.len()
    )
}

/// Fake nanvixd, whose connections the test serves one at a time.
struct FakeNanvixd {
    listener: TcpListener,
}

impl FakeNanvixd {
    async fn new() -> Self {
        let listener: TcpListener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("failed to bind fake nanvixd");
        Self { listener }
    }

    /// Accepts a connection, reads its request, and checks its message type.
    async fn accept(&self, message_type: &str) -> TcpStream {
        let (mut stream, _) = self
            .listener
            .accept()
            .await
            .expect("failed to accept connection");
        let mut request: Vec<u8> = Vec::new();
        // Read the whole request, so that closing the connection does not reset it.
        loop {
            let mut buffer: [u8; 1024] = [0; 1024];
            let length: usize = stream
                .read(&mut buffer)
                .await
                .expect("failed to read request");
            assert_ne!(length, 0, "connection closed before the end of the request");
            request.extend_from_slice(&buffer[..length]);
            let text: String = String::from_utf8_lossy(&request).into_owned();
            let Some(headers_end) = text.find("\r\n\r\n") else {
                continue;
            };
            let body_length: usize = text[..headers_end]
                .lines()
                .find_map(|line| line.strip_prefix("Content-Length: "))
                .and_then(|length| length.parse().ok())
                .expect("request without Content-Length");
            if request.len() >= headers_end + 4 + body_length {
                let header: String = format!("X-NVX-Message-Type: {message_type}\r\n");
                assert!(text.contains(&header), "unexpected request: {text:?}");
                return stream;
            }
        }
    }
}

/// Sends a reply on a connection, and closes it.
async fn send_reply(mut stream: TcpStream, status_line: &str, body: &str) {
    let reply: String = reply(status_line, body);
    stream
        .write_all(reply.as_bytes())
        .await
        .expect("failed to send reply");
}

/// Replies to the KILL request that took the VM with the exit status of the guest.
async fn reply_exit_status(stream: TcpStream, exit_status: u32) {
    send_reply(stream, OK, &format!(r#"{{"exit_code":{exit_status}}}"#)).await;
}

/// Starts a workload on a fake nanvixd, and returns its runtime and the connection of the KILL
/// request that `start()` sends to collect the exit status of the guest.
async fn start_workload(nanvixd: &FakeNanvixd) -> (StandaloneRuntime, TcpStream) {
    let runtime: StandaloneRuntime =
        StandaloneRuntime::new("test".to_string(), NanvixRuntimeConfig::default());
    *runtime.sandbox.lock().await = Some(PreparedSandbox {
        initrd_path: PathBuf::from("/initrd/app.elf"),
        initrd_args: Vec::new(),
        _ramfs_image: None,
    });
    let addr: String = nanvixd
        .listener
        .local_addr()
        .expect("no address")
        .to_string();
    *runtime.http_addr.lock().await = Some(addr);

    let (started, ()) = tokio::join!(runtime.start(), async {
        let new: TcpStream = nanvixd.accept("NEW").await;
        send_reply(new, OK, r#"{"user_vm_id":{"value":0},"gateway_sockaddr":""}"#).await;
    });
    started.expect("failed to start the workload");

    let collector: TcpStream = nanvixd.accept("KILL").await;
    (runtime, collector)
}

/// The exit status of the guest is reported as is.
#[test]
fn kill_exit_status_reports_exit_status_of_guest() {
    for exit_code in [0, 1, 42] {
        let reply: String = reply(OK, &format!(r#"{{"exit_code":{exit_code}}}"#));
        assert_eq!(kill_exit_status(&reply), Some(exit_code), "{reply:?}");
    }
}

/// A failed VM, which nanvixd reports with a negative exit code, is reported as a failure.
#[test]
fn kill_exit_status_reports_failed_vm_as_failure() {
    let reply: String = reply(OK, r#"{"exit_code":-1}"#);
    assert_eq!(kill_exit_status(&reply), Some(UNKNOWN_EXIT_STATUS));
}

/// A reply to the KILL request that took the VM without the exit status of the guest (a body without
/// an exit code, or that is not JSON) is reported as a failure. A KILL request that nanvixd rejects,
/// or does not reply to, yields no exit status.
#[test]
fn kill_exit_status_reports_unexpected_replies_as_failures() {
    for (reply, expected) in [
        (reply(OK, "{}"), Some(UNKNOWN_EXIT_STATUS)),
        (reply(OK, "exited"), Some(UNKNOWN_EXIT_STATUS)),
        (reply(REJECTED, REJECTED_BODY), None),
        (reply(REJECTED, r#"{"exit_code":0}"#), None),
        (String::new(), None),
    ] {
        assert_eq!(kill_exit_status(&reply), expected, "{reply:?}");
    }
}

/// A KILL request of `kill()` that nanvixd rejects while the KILL request of `start()` waits for the
/// VM completes neither `wait()` nor `state()`, which then report the exit status of the guest.
#[tokio::test]
async fn rejected_kill_waits_for_exit_status_of_guest() {
    let nanvixd: FakeNanvixd = FakeNanvixd::new().await;
    let (runtime, collector) = start_workload(&nanvixd).await;

    let ((exit_status, _), ()) = tokio::join!(runtime.wait(), async {
        tokio::join!(
            async {
                runtime
                    .kill(SIGTERM)
                    .await
                    .expect("failed to kill the workload")
            },
            async { send_reply(nanvixd.accept("KILL").await, REJECTED, REJECTED_BODY).await },
        );
        let state: WorkloadState = runtime.state().await.expect("failed to get the state");
        assert!(matches!(state, WorkloadState::Running { .. }), "{state:?}");
        reply_exit_status(collector, 3).await;
    });
    assert_eq!(exit_status, 3);
}

/// A KILL request of `kill()` that nanvixd rejects after the KILL request of `start()` got the exit
/// status of the guest does not change it.
#[tokio::test]
async fn rejected_kill_keeps_exit_status_of_guest() {
    let nanvixd: FakeNanvixd = FakeNanvixd::new().await;
    let (runtime, collector) = start_workload(&nanvixd).await;

    tokio::join!(
        async {
            runtime
                .kill(SIGTERM)
                .await
                .expect("failed to kill the workload")
        },
        async {
            let kill: TcpStream = nanvixd.accept("KILL").await;
            reply_exit_status(collector, 3).await;
            assert_eq!(runtime.wait().await.0, 3);
            send_reply(kill, REJECTED, REJECTED_BODY).await;
        },
    );
    let state: WorkloadState = runtime.state().await.expect("failed to get the state");
    assert!(matches!(state, WorkloadState::Stopped { exit_code: 3, .. }), "{state:?}");
}

/// The KILL request of `start()` failing while nanvixd keeps serving, here because its connection is
/// reset, completes `wait()` with the unknown exit status.
#[tokio::test]
async fn failed_kill_completes_wait() {
    let nanvixd: FakeNanvixd = FakeNanvixd::new().await;
    let (runtime, collector) = start_workload(&nanvixd).await;

    collector
        .set_zero_linger()
        .expect("failed to set SO_LINGER");
    drop(collector);
    let (exit_status, _) = tokio::time::timeout(WAIT_TIMEOUT, runtime.wait())
        .await
        .expect("wait() hangs");
    assert_eq!(exit_status, UNKNOWN_EXIT_STATUS);
}

/// The exit of nanvixd, and a KILL request that is dropped without a reply (when the task that sends
/// it is cancelled), leave the exit status unknown while a KILL request is in flight, and complete it
/// afterwards. The exit status then never changes.
#[test]
fn exit_state_completes_once_no_kill_is_in_flight() {
    let (exit_state, exit_rx) = watch::channel(ExitState::default());
    let request: KillRequest = KillRequest::new(&exit_state);
    exit_state.send_modify(ExitState::daemon_exited);
    assert_eq!(exit_rx.borrow().exit_status(), None);

    drop(request);
    assert_eq!(exit_rx.borrow().exit_status(), Some(UNKNOWN_EXIT_STATUS));

    exit_state.send_modify(|state: &mut ExitState| {
        state.kill_started();
        state.kill_ended(Some(0));
    });
    assert_eq!(exit_rx.borrow().exit_status(), Some(UNKNOWN_EXIT_STATUS));
}
