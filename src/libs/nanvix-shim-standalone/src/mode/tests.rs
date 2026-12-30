// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::{
    binary_directory,
    delivered_signal,
    exit_request,
    extract_lcow_rootfs,
    http_request,
    kill_exit_status,
    log_daemon_output,
    new_request_body,
    CancellationToken,
    ExitRequest,
    ExitState,
    HttpTimeout,
    KillRequest,
    NanvixProcess,
    NanvixRuntimeConfig,
    PreparedSandbox,
    RequestEnd,
    SandboxConfig,
    StandaloneRuntime,
    StdioPaths,
    WorkloadRuntime,
    WorkloadState,
    DAEMON_OUTPUT_LINE_SIZE,
    NULL_DEVICE,
    UNKNOWN_EXIT_STATUS,
};
use nanvix_oci::NanvixImageConfig;
use std::{
    path::{
        Path,
        PathBuf,
    },
    process::{
        ExitStatus,
        Stdio,
    },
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
    process::{
        Child,
        Command,
    },
    sync::watch,
};

/// Status line of a reply of nanvixd to a request that it serves.
const OK: &str = "HTTP/1.1 200 OK";

/// Status line of a reply of nanvixd to a KILL request that it rejects.
const REJECTED: &str = "HTTP/1.1 500 Internal Server Error";

/// Body of a reply of nanvixd to a KILL request that it rejects, as when no VM was started.
const REJECTED_BODY: &str =
    r#"{"code":"KILL_REQUEST_FAILED","message":"no VM is running in standalone mode"}"#;

/// Signal that `ctr task kill` sends by default.
const SIGTERM: u32 = 15;

/// Time after which `wait()` is deemed to hang.
const WAIT_TIMEOUT: Duration = Duration::from_secs(10);

/// Timeout of the exchanges of the tests of `http_request()` with a fake nanvixd.
const HTTP_TEST_TIMEOUT: Duration = Duration::from_secs(1);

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
        self.accept_with_body(message_type).await.0
    }

    /// Accepts a connection, reads its request, checks its message type, and returns the connection
    /// and the body of the request.
    async fn accept_with_body(&self, message_type: &str) -> (TcpStream, String) {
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
                return (stream, text[headers_end + 4..].to_string());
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

/// Replies to a WAIT or KILL request with the exit status of the guest.
async fn reply_exit_status(stream: TcpStream, exit_status: u32) {
    send_reply(stream, OK, &format!(r#"{{"exit_code":{exit_status}}}"#)).await;
}

/// Starts a workload on a fake nanvixd, and returns its runtime and the connection of the WAIT
/// request that `start()` sends to collect the exit status of the guest.
async fn start_workload(nanvixd: &FakeNanvixd) -> (StandaloneRuntime, TcpStream) {
    let runtime: StandaloneRuntime =
        StandaloneRuntime::new("test".to_string(), NanvixRuntimeConfig::default());
    prepare_workload(&runtime, nanvixd).await;
    let collector: TcpStream = start_prepared_workload(&runtime, nanvixd).await;
    (runtime, collector)
}

/// Prepares a workload of `runtime` on a fake nanvixd, as `prepare()` does once nanvixd serves.
async fn prepare_workload(runtime: &StandaloneRuntime, nanvixd: &FakeNanvixd) {
    *runtime.sandbox.lock().await = Some(PreparedSandbox {
        initrd_path: PathBuf::from("/initrd/app.elf"),
        initrd_args: Vec::new(),
        _ramfs_image: None,
        stdio: StdioPaths::default(),
        terminal: false,
    });
    let addr: String = nanvixd
        .listener
        .local_addr()
        .expect("no address")
        .to_string();
    *runtime.http_addr.lock().await = Some(addr);
}

/// Starts the workload that `runtime` prepared on a fake nanvixd, and returns the connection of the
/// WAIT request that `start()` sends to collect the exit status of the guest.
async fn start_prepared_workload(runtime: &StandaloneRuntime, nanvixd: &FakeNanvixd) -> TcpStream {
    let (started, ()) = tokio::join!(runtime.start(), async {
        let new: TcpStream = nanvixd.accept("NEW").await;
        send_reply(new, OK, r#"{"user_vm_id":{"value":0},"gateway_sockaddr":""}"#).await;
    });
    started.expect("failed to start the workload");
    nanvixd.accept("WAIT").await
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

/// A reply to a WAIT or KILL request without the exit status of the guest (a body without an exit
/// code, or that is not JSON) is reported as a failure. A request that nanvixd rejects, or does not
/// reply to, yields no exit status.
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

/// The body of a NEW request carries the program path and its arguments as they are, whatever
/// characters they hold: backslashes (as in every Windows path), double quotes, and non-ASCII
/// characters.
#[test]
fn new_request_body_keeps_program_and_arguments() {
    let program: &str = r"C:\ProgramData\nanvix\Zoë's rootfs\initrd\app.elf";
    let program_args: &str = r#"--greeting "say \"hi\"" C:\data\in.txt;NAME=Zoë"#;

    let body: String =
        new_request_body("test", program, program_args, &StdioPaths::default(), false);
    let message: serde_json::Value = serde_json::from_str(&body).expect("invalid NEW request");
    assert_eq!(message["tenant_id"], "test", "{body}");
    assert_eq!(message["app_name"], "test", "{body}");
    assert_eq!(message["program"], program, "{body}");
    assert_eq!(message["program_args"], program_args, "{body}");
}

/// Builds the configuration of a task whose standard streams containerd names with `stdin`,
/// `stdout`, and `stderr`.
fn sandbox_with_stdio(stdin: &str, stdout: &str, stderr: &str) -> SandboxConfig {
    SandboxConfig {
        id: "test".to_string(),
        bundle_path: PathBuf::new(),
        rootfs_path: PathBuf::new(),
        image_config: NanvixImageConfig {
            initrd_path: "/app.elf".to_string(),
            initrd_args: Vec::new(),
            initrd_env: Vec::new(),
            ramfs_root: None,
            arch: "x86".to_string(),
            version: None,
        },
        runtime_config: NanvixRuntimeConfig::default(),
        stdin: PathBuf::from(stdin),
        stdout: PathBuf::from(stdout),
        stderr: PathBuf::from(stderr),
        terminal: false,
        rootfs_mounts: Vec::new(),
    }
}

/// The shim takes the endpoints that containerd names for the standard streams of a task as they
/// are, an empty path naming no stream, and the null device for every stream if containerd names
/// none. It rejects a stream that containerd names with a URI (`scheme://`), which nanvixd cannot
/// open, but not a path that holds `://` further on, or that starts with a Windows drive.
#[test]
fn stdio_paths_follow_containerd() {
    let stdout: &str = r"\\.\pipe\ctr-test-stdout";
    let stderr: &str = "/run/containerd/fifo/1/test-stderr";
    let paths: StdioPaths =
        StdioPaths::of(&sandbox_with_stdio("", stdout, stderr)).expect("failed to take paths");
    let expected: StdioPaths = StdioPaths {
        stdin: String::new(),
        stdout: stdout.to_string(),
        stderr: stderr.to_string(),
    };
    assert_eq!(paths, expected);

    let null: StdioPaths = StdioPaths::of(&sandbox_with_stdio("", "", "")).expect("null IO failed");
    let expected: StdioPaths = StdioPaths {
        stdin: NULL_DEVICE.to_string(),
        stdout: NULL_DEVICE.to_string(),
        stderr: NULL_DEVICE.to_string(),
    };
    assert_eq!(null, expected);

    for path in [
        "/tmp/task://stdout",
        r"C:\task\stdout",
        "C:/task/stdout",
        "C://task/stdout",
    ] {
        let paths: StdioPaths =
            StdioPaths::of(&sandbox_with_stdio("", path, path)).expect("path rejected");
        assert_eq!((paths.stdout.as_str(), paths.stderr.as_str()), (path, path));
    }
    for uri in [
        "file:///var/log/test.log",
        "binary:///usr/bin/logger?id=test",
        "fifo:///run/containerd/fifo/1/test-stdout",
    ] {
        let error: anyhow::Error =
            StdioPaths::of(&sandbox_with_stdio("", uri, uri)).expect_err("URI accepted");
        assert!(error.to_string().contains(uri), "unexpected error: {error:#}");
    }
}

/// `start()` names, in its NEW request, the endpoints that `prepare()` took for the standard
/// streams of the task, and only those.
#[tokio::test]
async fn start_names_stdio_endpoints_in_new_request() {
    let nanvixd: FakeNanvixd = FakeNanvixd::new().await;
    let runtime: StandaloneRuntime =
        StandaloneRuntime::new("test".to_string(), NanvixRuntimeConfig::default());
    let stdio: StdioPaths = StdioPaths {
        stdin: "/run/containerd/fifo/1/test-stdin".to_string(),
        stdout: r"\\.\pipe\ctr-test-stdout".to_string(),
        stderr: String::new(),
    };
    *runtime.sandbox.lock().await = Some(PreparedSandbox {
        initrd_path: PathBuf::from("/initrd/app.elf"),
        initrd_args: Vec::new(),
        _ramfs_image: None,
        stdio: stdio.clone(),
        terminal: false,
    });
    let addr: String = nanvixd
        .listener
        .local_addr()
        .expect("no address")
        .to_string();
    *runtime.http_addr.lock().await = Some(addr);

    let (started, body) = tokio::join!(runtime.start(), async {
        let (new, body): (TcpStream, String) = nanvixd.accept_with_body("NEW").await;
        send_reply(new, OK, r#"{"user_vm_id":{"value":0},"gateway_sockaddr":""}"#).await;
        body
    });
    started.expect("failed to start the workload");
    let message: serde_json::Value = serde_json::from_str(&body).expect("invalid NEW request");
    assert_eq!(message["stdin"], stdio.stdin.as_str(), "{body}");
    assert_eq!(message["stdout"], stdio.stdout.as_str(), "{body}");
    assert!(message.get("stderr").is_none(), "{body}");

    // start() waits for the guest: its WAIT request gets the exit status of the guest.
    reply_exit_status(nanvixd.accept("WAIT").await, 0).await;
}

/// The body of a NEW request asks for a terminal for the console of the guest only if containerd
/// asks for one for the task: the console then behaves as a pipe by default.
#[test]
fn new_request_body_asks_for_terminal_on_request() {
    for terminal in [false, true] {
        let body: String =
            new_request_body("test", "/initrd/app.elf", "", &StdioPaths::default(), terminal);
        let message: serde_json::Value = serde_json::from_str(&body).expect("invalid NEW request");
        let expected: Option<serde_json::Value> = terminal.then_some(serde_json::Value::Bool(true));
        assert_eq!(message.get("terminal"), expected.as_ref(), "{body}");
    }
}

/// A terminal is a single stream: the standard error of a task with a terminal goes to its standard
/// output, or nowhere without one, whatever containerd names for the standard error, which it never
/// reads then, and which the shim does not check.
#[test]
fn stdio_paths_route_terminal_stderr_to_stdout() {
    for (stdout, stderr, terminal, expected) in [
        ("out", "", true, "out"),
        ("out", "binary:///usr/bin/logger", true, "out"),
        ("", "err", true, ""),
        ("out", "err", false, "err"),
    ] {
        let mut config: SandboxConfig = sandbox_with_stdio("in", stdout, stderr);
        config.terminal = terminal;
        let paths: StdioPaths = StdioPaths::of(&config).expect("failed to take paths");
        assert_eq!(paths.stderr, expected, "stdout={stdout:?} stderr={stderr:?} {terminal}");
    }
}

/// The WAIT request of `start()` names the User VM, and the KILL request of `kill()` also names the
/// signal that containerd sends.
#[test]
fn exit_requests_name_user_vm_and_signal() {
    let body = |request: ExitRequest| -> (&str, serde_json::Value) {
        let (message_type, body): (&str, String) = exit_request(3, request);
        (message_type, serde_json::from_str(&body).expect("invalid request body"))
    };
    let user_vm_id: serde_json::Value = serde_json::json!({ "value": 3 });
    assert_eq!(body(ExitRequest::Wait), ("WAIT", serde_json::json!({ "user_vm_id": user_vm_id })));
    assert_eq!(
        body(ExitRequest::Kill(SIGTERM)),
        ("KILL", serde_json::json!({ "user_vm_id": user_vm_id, "signal": 15 }))
    );
}

/// nanvixd gets the directory of the executable that the configuration names as its binary
/// directory, but none for a bare name (the default), so that it then looks for its binaries in its
/// own directory, not in its working directory (the bundle of the task).
#[test]
fn binary_directory_is_none_for_bare_name() {
    let bin: PathBuf = std::env::temp_dir().join("bin");
    let nanvixd: PathBuf = bin.join("nanvixd.elf");
    assert_eq!(binary_directory(&nanvixd), Some(bin.as_path()));
    assert_eq!(binary_directory(Path::new("bin/nanvixd.elf")), Some(Path::new("bin")));
    assert_eq!(binary_directory(&NanvixRuntimeConfig::default().kernel_path), None);
}

/// The output of nanvixd is read line by line as it comes, a line that does not end being cut in
/// pieces, and only its last lines are kept.
#[tokio::test]
async fn daemon_output_keeps_only_its_last_lines() {
    let size: usize = usize::try_from(DAEMON_OUTPUT_LINE_SIZE).expect("line size should fit");
    let long: String = "x".repeat(size);
    let output: String = format!("first\r\nsecond\n{long}{long}last");
    let (mut writer, reader) = tokio::io::duplex(64);
    let write = async move {
        writer
            .write_all(output.as_bytes())
            .await
            .expect("failed to write output");
    };
    let ((), lines) = tokio::join!(write, log_daemon_output(Some(reader), "test", "stderr", 4));
    assert_eq!(lines, ["second", long.as_str(), long.as_str(), "last"]);
}

/// `http_request()` fails once its timeout expires if nanvixd accepts a request but never replies to
/// it, with an error that names the step that timed out.
#[tokio::test]
async fn http_request_fails_without_reply() {
    let nanvixd: FakeNanvixd = FakeNanvixd::new().await;
    let addr: String = nanvixd
        .listener
        .local_addr()
        .expect("no address")
        .to_string();
    let timeout: HttpTimeout = HttpTimeout::Exchange(HTTP_TEST_TIMEOUT);

    // The connection stays open, without a reply, until the end of the test.
    let (result, _connection) = tokio::join!(
        tokio::time::timeout(WAIT_TIMEOUT, http_request(&addr, "NEW", "{}", timeout)),
        nanvixd.accept("NEW"),
    );
    let error: anyhow::Error = result
        .expect("http_request() hangs")
        .expect_err("http_request() succeeded");
    assert!(
        error.to_string().contains("timeout waiting for the reply"),
        "unexpected error: {error:#}"
    );
}

/// The reply to a request whose timeout bounds only sending it, as the WAIT request that waits for
/// the VM to exit, may arrive once the timeout has expired.
#[tokio::test]
async fn http_request_waits_for_late_reply() {
    let nanvixd: FakeNanvixd = FakeNanvixd::new().await;
    let addr: String = nanvixd
        .listener
        .local_addr()
        .expect("no address")
        .to_string();
    let timeout: HttpTimeout = HttpTimeout::Request(HTTP_TEST_TIMEOUT);

    let (result, ()) = tokio::join!(
        tokio::time::timeout(WAIT_TIMEOUT, http_request(&addr, "KILL", "{}", timeout)),
        async {
            let kill: TcpStream = nanvixd.accept("KILL").await;
            tokio::time::sleep(HTTP_TEST_TIMEOUT * 2).await;
            reply_exit_status(kill, 3).await;
        },
    );
    let reply: String = result
        .expect("http_request() hangs")
        .expect("http_request() failed");
    assert_eq!(kill_exit_status(&reply), Some(3), "{reply:?}");
}

/// A KILL request of `kill()` that nanvixd rejects while the WAIT request of `start()` waits for the
/// VM makes `kill()` fail, but completes neither `wait()` nor `state()`, which then report the exit
/// status of the guest.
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
                    .expect_err("kill() should fail when nanvixd rejects its KILL request")
            },
            async { send_reply(nanvixd.accept("KILL").await, REJECTED, REJECTED_BODY).await },
        );
        let state: WorkloadState = runtime.state().await.expect("failed to get the state");
        assert!(matches!(state, WorkloadState::Running { .. }), "{state:?}");
        reply_exit_status(collector, 3).await;
    });
    assert_eq!(exit_status, 3);
}

/// A KILL request of `kill()` that nanvixd rejects after the WAIT request of `start()` got the exit
/// status of the guest makes `kill()` fail, but does not change the exit status.
#[tokio::test]
async fn rejected_kill_keeps_exit_status_of_guest() {
    let nanvixd: FakeNanvixd = FakeNanvixd::new().await;
    let (runtime, collector) = start_workload(&nanvixd).await;

    tokio::join!(
        async {
            runtime
                .kill(SIGTERM)
                .await
                .expect_err("kill() should fail when nanvixd rejects its KILL request")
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

/// The WAIT request of `start()` failing while nanvixd keeps serving, here because its connection is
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

/// `kill()` fails if its KILL request fails, here because its connection is reset. The WAIT request
/// of `start()` still gets the exit status of the guest.
#[tokio::test]
async fn kill_fails_if_its_kill_request_fails() {
    let nanvixd: FakeNanvixd = FakeNanvixd::new().await;
    let (runtime, collector) = start_workload(&nanvixd).await;

    let ((exit_status, _), ()) = tokio::join!(runtime.wait(), async {
        let (killed, ()) = tokio::join!(runtime.kill(SIGTERM), async {
            let kill: TcpStream = nanvixd.accept("KILL").await;
            kill.set_zero_linger().expect("failed to set SO_LINGER");
        });
        killed.expect_err("kill() succeeded");
        reply_exit_status(collector, 3).await;
    });
    assert_eq!(exit_status, 3);
}

/// `kill()` fails if nanvixd closes the connection of its KILL request without replying, in an
/// orderly way. The WAIT request of `start()` still gets the exit status of the guest.
#[tokio::test]
async fn kill_fails_if_its_kill_request_gets_no_reply() {
    let nanvixd: FakeNanvixd = FakeNanvixd::new().await;
    let (runtime, collector) = start_workload(&nanvixd).await;

    let ((exit_status, _), ()) = tokio::join!(runtime.wait(), async {
        let (killed, ()) = tokio::join!(runtime.kill(SIGTERM), async {
            drop(nanvixd.accept("KILL").await);
        });
        killed.expect_err("kill() succeeded");
        reply_exit_status(collector, 3).await;
    });
    assert_eq!(exit_status, 3);
}

/// A KILL request of `kill()` that does not end in time makes `kill()` fail, but keeps waiting: it
/// still gets the exit status of the guest, which matters if the WAIT request of `start()` fails.
#[tokio::test]
async fn timed_out_kill_keeps_waiting_for_vm() {
    let nanvixd: FakeNanvixd = FakeNanvixd::new().await;
    let (runtime, collector) = start_workload(&nanvixd).await;
    let addr: String = nanvixd
        .listener
        .local_addr()
        .expect("no address")
        .to_string();

    // Sends the KILL request as kill() does, but with a timeout that the test can wait for.
    let request: KillRequest = KillRequest::new(&runtime.exit.lock().await.tx);
    let (killed, kill) = tokio::join!(
        request.send_within("test", &addr, 0, SIGTERM, HTTP_TEST_TIMEOUT),
        nanvixd.accept("KILL"),
    );
    killed.expect_err("the KILL request of kill() ended in time");

    // The WAIT request of start() fails, and the KILL request of kill() gets the exit status.
    send_reply(collector, REJECTED, REJECTED_BODY).await;
    reply_exit_status(kill, 3).await;
    let (exit_status, _) = tokio::time::timeout(WAIT_TIMEOUT, runtime.wait())
        .await
        .expect("wait() hangs");
    assert_eq!(exit_status, 3);
}

/// `cleanup()` releases the gateway endpoint of the VM with a KILL request before it stops nanvixd,
/// as the WAIT request of `start()` leaves it in place.
#[tokio::test]
async fn cleanup_releases_gateway_of_vm() {
    let nanvixd: FakeNanvixd = FakeNanvixd::new().await;
    let (runtime, collector) = start_workload(&nanvixd).await;
    reply_exit_status(collector, 0).await;

    let cleanup = async {
        let (cleaned, ()) = tokio::join!(runtime.cleanup(), async {
            reply_exit_status(nanvixd.accept("KILL").await, 0).await;
        });
        cleaned
    };
    tokio::time::timeout(WAIT_TIMEOUT, cleanup)
        .await
        .expect("cleanup() sent no KILL request")
        .expect("cleanup() failed");
}

/// `cleanup()` gives the next task of the runtime an exit status of its own: the WAIT request of
/// the deleted task, which gets its exit status only afterwards, does not change the one of the
/// next task, which is created, and waited for, until it exits with its own exit status.
#[tokio::test]
async fn next_task_gets_exit_status_of_its_own() {
    let nanvixd: FakeNanvixd = FakeNanvixd::new().await;
    let (runtime, collector) = start_workload(&nanvixd).await;
    let mut deleted: watch::Receiver<ExitState> = runtime.exit.lock().await.rx.clone();
    let (cleaned, ()) = tokio::join!(runtime.cleanup(), async {
        reply_exit_status(nanvixd.accept("KILL").await, 137).await;
    });
    cleaned.expect("cleanup() failed");
    reply_exit_status(collector, 3).await;
    tokio::time::timeout(WAIT_TIMEOUT, deleted.wait_for(|state| state.exit_status() == Some(3)))
        .await
        .expect("the WAIT request of the deleted task got no exit status")
        .expect("the exit status of the deleted task was dropped");

    prepare_workload(&runtime, &nanvixd).await;
    let state: WorkloadState = runtime.state().await.expect("failed to get the state");
    assert!(matches!(state, WorkloadState::Created), "{state:?}");
    let waited: bool = tokio::time::timeout(HTTP_TEST_TIMEOUT, runtime.wait())
        .await
        .is_ok();
    assert!(!waited, "wait() returned before the task started");

    let collector: TcpStream = start_prepared_workload(&runtime, &nanvixd).await;
    reply_exit_status(collector, 5).await;
    let (exit_status, _) = tokio::time::timeout(WAIT_TIMEOUT, runtime.wait())
        .await
        .expect("wait() hangs");
    assert_eq!(exit_status, 5);
}

/// A task that `cleanup()` deletes while `start()` waits for nanvixd to create its VM gets no VM:
/// `start()` fails, without committing the VM, or its WAIT request, to the next task.
#[tokio::test]
async fn start_of_deleted_task_gets_no_vm() {
    let nanvixd: FakeNanvixd = FakeNanvixd::new().await;
    let runtime: StandaloneRuntime =
        StandaloneRuntime::new("test".to_string(), NanvixRuntimeConfig::default());
    prepare_workload(&runtime, &nanvixd).await;

    let (started, ()) = tokio::join!(runtime.start(), async {
        let new: TcpStream = nanvixd.accept("NEW").await;
        runtime.cleanup().await.expect("cleanup() failed");
        prepare_workload(&runtime, &nanvixd).await;
        send_reply(new, OK, r#"{"user_vm_id":{"value":0},"gateway_sockaddr":""}"#).await;
    });
    started.expect_err("start() of a deleted task succeeded");
    let state: WorkloadState = runtime.state().await.expect("failed to get the state");
    assert!(matches!(state, WorkloadState::Created), "{state:?}");
}

/// A `cleanup()` that fails keeps the exit status of the task, which `State` and `Wait` still
/// report, and which a retried `Delete` gets, but `start()` and `kill()` no longer reach the task.
#[tokio::test]
async fn failed_cleanup_keeps_exit_status() {
    let nanvixd: FakeNanvixd = FakeNanvixd::new().await;
    let (runtime, collector) = start_workload(&nanvixd).await;
    reply_exit_status(collector, 3).await;
    let (exit_status, _) = tokio::time::timeout(WAIT_TIMEOUT, runtime.wait())
        .await
        .expect("wait() hangs");
    assert_eq!(exit_status, 3);

    // cleanup() fails to remove a directory where the ramfs image of the task should be.
    let dir: tempfile::TempDir = tempfile::tempdir().expect("failed to create a directory");
    *runtime.ramfs_image.lock().await = Some(dir.path().to_path_buf());
    let (cleaned, ()) = tokio::join!(runtime.cleanup(), async {
        reply_exit_status(nanvixd.accept("KILL").await, 137).await;
    });
    cleaned.expect_err("cleanup() removed a directory as the ramfs image");

    let state: WorkloadState = runtime.state().await.expect("failed to get the state");
    assert!(matches!(state, WorkloadState::Stopped { exit_code: 3, .. }), "{state:?}");
    assert_eq!(runtime.wait().await.0, 3);
    runtime
        .start()
        .await
        .expect_err("start() of a deleted task succeeded");
    runtime
        .kill(SIGTERM)
        .await
        .expect_err("kill() of a deleted task succeeded");
}

/// The exit of nanvixd, and a request that is dropped without a reply (when the task that sends it is
/// cancelled), leave the exit status unknown while a request is in flight, and complete it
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
        state.kill_ended(RequestEnd::ExitStatus(0));
    });
    assert_eq!(exit_rx.borrow().exit_status(), Some(UNKNOWN_EXIT_STATUS));
}

/// A KILL reply that nanvixd accepts without an exit code reports that the guest acknowledged the
/// signal of the request. A reply with an exit code, or that is rejected, does not.
#[test]
fn delivered_signal_requires_accepted_reply_without_exit_code() {
    assert!(delivered_signal(&reply(OK, "{}")));
    for reply in [
        reply(OK, r#"{"exit_code":143}"#),
        reply(OK, "exited"),
        reply(REJECTED, REJECTED_BODY),
        String::new(),
    ] {
        assert!(!delivered_signal(&reply), "{reply:?}");
    }
}

/// `kill()` succeeds once nanvixd replies that the guest acknowledged the signal, which neither
/// completes nor loses the exit status: the WAIT request of `start()` then gets the exit status
/// that the guest chose.
#[tokio::test]
async fn delivered_kill_waits_for_exit_status_of_guest() {
    let nanvixd: FakeNanvixd = FakeNanvixd::new().await;
    let (runtime, collector) = start_workload(&nanvixd).await;

    let ((exit_status, _), ()) = tokio::join!(runtime.wait(), async {
        let (killed, ()) = tokio::join!(runtime.kill(SIGTERM), async {
            send_reply(nanvixd.accept("KILL").await, OK, "{}").await;
        });
        killed.expect("kill() failed");
        let state: WorkloadState = runtime.state().await.expect("failed to get the state");
        assert!(matches!(state, WorkloadState::Running { .. }), "{state:?}");
        reply_exit_status(collector, 42).await;
    });
    assert_eq!(exit_status, 42);
}

/// Starts a process that runs until its standard input is closed, as a stand-in for nanvixd. It
/// exits once the test drops it, even if the test fails.
fn spawn_idle_process() -> Child {
    #[cfg(unix)]
    let mut command: Command = Command::new("cat");
    #[cfg(windows)]
    let mut command: Command = {
        let mut command: Command = Command::new("cmd.exe");
        command.args(["/d", "/q"]);
        command
    };
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("failed to start a process")
}

/// Returns a runtime whose nanvixd is `nanvixd`, as `prepare()` records it once it starts nanvixd.
async fn runtime_with_nanvixd(nanvixd: &Child) -> StandaloneRuntime {
    let runtime: StandaloneRuntime =
        StandaloneRuntime::new("test".to_string(), NanvixRuntimeConfig::default());
    *runtime.daemon.lock().await =
        Some(NanvixProcess::new(nanvixd).expect("failed to record nanvixd"));
    runtime
}

/// Checks that nanvixd was killed: it exits, and not by itself.
async fn assert_killed(nanvixd: &mut Child) {
    let status: ExitStatus = tokio::time::timeout(WAIT_TIMEOUT, nanvixd.wait())
        .await
        .expect("nanvixd is still running")
        .expect("failed to wait for nanvixd");
    assert!(!status.success(), "nanvixd exited by itself");
}

/// `cleanup()` stops nanvixd, and with it the User VM.
#[tokio::test]
async fn cleanup_stops_nanvixd() {
    let mut nanvixd: Child = spawn_idle_process();
    let runtime: StandaloneRuntime = runtime_with_nanvixd(&nanvixd).await;

    runtime.cleanup().await.expect("cleanup() failed");
    assert_killed(&mut nanvixd).await;
}

/// `kill()` stops nanvixd when no User VM runs yet, for which it has no KILL request to send.
#[tokio::test]
async fn kill_before_start_stops_nanvixd() {
    let mut nanvixd: Child = spawn_idle_process();
    let runtime: StandaloneRuntime = runtime_with_nanvixd(&nanvixd).await;

    runtime.kill(SIGTERM).await.expect("kill() failed");
    assert_killed(&mut nanvixd).await;
}

/// Fake nanvixd, which writes its pid to the file named after it with a `.pid` extension, and never
/// becomes ready.
#[cfg(unix)]
const NEVER_READY_NANVIXD: &str = "#!/bin/sh\necho $$ > \"$0.pid\"\nexec sleep 60\n";

/// Fake mkramfs, which creates an empty image (`mkramfs -o <image> <directory>`).
#[cfg(unix)]
const FAKE_MKRAMFS: &str = "#!/bin/sh\n: > \"$2\"\n";

/// Time after which a cancelled `prepare()` is deemed to wait for nanvixd, which it otherwise does
/// for `SERVER_READY_TIMEOUT_SECS`, and after which `cleanup()` is deemed to leave nanvixd running.
#[cfg(unix)]
const CANCEL_TIMEOUT: Duration = Duration::from_secs(5);

/// Writes an executable script to `dir`, and returns its path.
///
/// A shell writes it, so that this process never holds it open for writing: a child that another
/// test forks meanwhile would inherit that descriptor until it executes its own program, and
/// executing the script would fail with `ETXTBSY` (text file busy) until then.
#[cfg(unix)]
fn write_script(dir: &std::path::Path, name: &str, content: &str) -> PathBuf {
    let path: PathBuf = dir.join(name);
    let status: ExitStatus = std::process::Command::new("/bin/sh")
        .args([
            "-c",
            r#"printf '%s' "$1" > "$2" && chmod 755 "$2""#,
            "sh",
            content,
        ])
        .arg(&path)
        .status()
        .expect("failed to run a shell");
    assert!(status.success(), "failed to write a script: {status}");
    path
}

/// Waits for the fake nanvixd to write its pid to `path`, and returns it.
#[cfg(unix)]
async fn wait_for_pid(path: &std::path::Path) -> nix::unistd::Pid {
    for _ in 0..1000 {
        let content: String = std::fs::read_to_string(path).unwrap_or_default();
        if let Ok(pid) = content.trim().parse::<i32>() {
            return nix::unistd::Pid::from_raw(pid);
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("nanvixd did not start");
}

/// Cancelling `prepare()` while it waits for a nanvixd that never becomes ready makes it fail at
/// once. `cleanup()` then kills that nanvixd, and removes the ramfs image, as after any task.
#[cfg(unix)]
#[tokio::test]
async fn cancelled_prepare_leaves_nothing_after_cleanup() {
    use std::{
        future::Future,
        pin::Pin,
    };

    let dir: tempfile::TempDir = tempfile::tempdir().expect("failed to create a directory");
    let nanvixd: PathBuf = write_script(dir.path(), "nanvixd", NEVER_READY_NANVIXD);
    let rootfs: PathBuf = dir.path().join("rootfs");
    std::fs::create_dir_all(rootfs.join("ramfs")).expect("failed to create the rootfs");
    std::fs::write(rootfs.join("app.elf"), "").expect("failed to write the initrd");
    let config: NanvixRuntimeConfig = NanvixRuntimeConfig {
        kernel_path: nanvixd.clone(),
        mkramfs_path: write_script(dir.path(), "mkramfs", FAKE_MKRAMFS),
        temp_dir: dir.path().to_path_buf(),
        extra_args: Vec::new(),
    };
    let sandbox: SandboxConfig = SandboxConfig {
        id: "test".to_string(),
        bundle_path: dir.path().to_path_buf(),
        rootfs_path: rootfs,
        image_config: NanvixImageConfig {
            initrd_path: "/app.elf".to_string(),
            initrd_args: Vec::new(),
            initrd_env: Vec::new(),
            ramfs_root: Some("/ramfs".to_string()),
            arch: "x86".to_string(),
            version: None,
        },
        runtime_config: config.clone(),
        stdin: PathBuf::new(),
        stdout: PathBuf::new(),
        stderr: PathBuf::new(),
        terminal: false,
        rootfs_mounts: Vec::new(),
    };
    let runtime: StandaloneRuntime = StandaloneRuntime::new("test".to_string(), config);
    let cancel: CancellationToken = CancellationToken::new();

    // prepare() ends only once cancelled, as nanvixd never becomes ready. If it ends before nanvixd
    // starts, for example because it cannot run a fake tool, fail with its error.
    let pid_path: PathBuf = nanvixd.with_extension("pid");
    let mut prepare: Pin<Box<dyn Future<Output = anyhow::Result<()>> + Send + '_>> =
        runtime.prepare(&sandbox, &cancel);
    let pid: nix::unistd::Pid = tokio::select! {
        pid = wait_for_pid(&pid_path) => pid,
        prepared = &mut prepare => panic!("prepare() ended before nanvixd started: {prepared:?}"),
    };
    cancel.cancel();
    tokio::time::timeout(CANCEL_TIMEOUT, prepare)
        .await
        .expect("prepare() kept waiting for nanvixd once cancelled")
        .expect_err("prepare() succeeded");

    let image: PathBuf = dir.path().join("test.img");
    assert!(image.exists(), "prepare() did not build the ramfs image");
    runtime.cleanup().await.expect("cleanup() failed");
    assert!(!image.exists(), "cleanup() left the ramfs image");
    // nanvixd is gone once the watcher of prepare() reaps it.
    let deadline: tokio::time::Instant = tokio::time::Instant::now() + CANCEL_TIMEOUT;
    while nix::sys::signal::kill(pid, None).is_ok() {
        assert!(tokio::time::Instant::now() < deadline, "cleanup() left nanvixd running");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// On Windows, `prepare()` fails when containerd gives it a rootfs mount other than the
/// `lcow-layer` mount of the `windows-lcow` snapshotter, before it starts nanvixd. The error names
/// the type of the mount and the ways to run a task.
#[cfg(windows)]
#[tokio::test]
async fn prepare_rejects_rootfs_mounts() {
    let config: NanvixRuntimeConfig = NanvixRuntimeConfig::default();
    let sandbox: SandboxConfig = SandboxConfig {
        id: "test".to_string(),
        bundle_path: PathBuf::new(),
        rootfs_path: PathBuf::new(),
        image_config: NanvixImageConfig {
            initrd_path: "/app.elf".to_string(),
            initrd_args: Vec::new(),
            initrd_env: Vec::new(),
            ramfs_root: None,
            arch: "x86".to_string(),
            version: None,
        },
        runtime_config: config.clone(),
        stdin: PathBuf::new(),
        stdout: PathBuf::new(),
        stderr: PathBuf::new(),
        terminal: false,
        // The mount of the default snapshotter (windows): the scratch snapshot of the container, on
        // its image layers.
        rootfs_mounts: vec![(
            "windows-layer".to_string(),
            r"C:\containerd\snapshots\2".to_string(),
            vec![
                "rw".to_string(),
                r#"parentLayerPaths=["C:\\containerd\\snapshots\\1"]"#.to_string(),
            ],
        )],
    };
    let runtime: StandaloneRuntime = StandaloneRuntime::new("test".to_string(), config);

    let error: anyhow::Error = runtime
        .prepare(&sandbox, &CancellationToken::new())
        .await
        .expect_err("prepare() succeeded");
    let message: String = error.to_string();
    assert!(message.contains("not supported on Windows"), "unexpected error: {error:#}");
    assert!(message.contains("(type: \"windows-layer\")"), "no mount type: {error:#}");
    assert!(message.contains("windows-lcow snapshotter"), "no supported way: {error:#}");
    assert!(message.contains("root.path"), "no supported way: {error:#}");
    assert!(message.contains("ctr run --config"), "no supported way: {error:#}");
    assert!(runtime.daemon.lock().await.is_none(), "prepare() started nanvixd");
}

/// Returns the configuration of an image that runs `initrd_path` with the ramfs directory
/// `ramfs_root`.
fn image_config(initrd_path: &str, ramfs_root: Option<&str>) -> NanvixImageConfig {
    NanvixImageConfig {
        initrd_path: initrd_path.to_string(),
        initrd_args: Vec::new(),
        initrd_env: Vec::new(),
        ramfs_root: ramfs_root.map(String::from),
        arch: "x86".to_string(),
        version: None,
    }
}

/// On Windows, `prepare()` extracts the initrd and the ramfs directory of the task from the image
/// layers of an `lcow-layer` mount, to a directory of the bundle that `cleanup()` removes, even if
/// `prepare()` fails afterwards (here without mkramfs), and once a failed `cleanup()` is retried.
#[cfg(windows)]
#[tokio::test]
async fn prepare_extracts_lcow_rootfs_until_cleanup() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir: tempfile::TempDir = tempfile::tempdir().expect("failed to create a directory");
    let config: NanvixRuntimeConfig = NanvixRuntimeConfig {
        kernel_path: dir.path().join("nanvixd.exe"),
        mkramfs_path: dir.path().join("mkramfs.exe"),
        temp_dir: dir.path().to_path_buf(),
        extra_args: Vec::new(),
    };
    let sandbox: SandboxConfig = SandboxConfig {
        id: "test".to_string(),
        bundle_path: dir.path().to_path_buf(),
        rootfs_path: PathBuf::new(),
        image_config: image_config("/initrd/app.elf", Some("/ramfs/lib")),
        runtime_config: config.clone(),
        stdin: PathBuf::new(),
        stdout: PathBuf::new(),
        stderr: PathBuf::new(),
        terminal: false,
        rootfs_mounts: vec![(
            "lcow-layer".to_string(),
            dir.path().join("scratch").display().to_string(),
            crate::lcow::tests::options(&["layer2", "layer1", "layer0"]),
        )],
    };
    let runtime: StandaloneRuntime = StandaloneRuntime::new("test".to_string(), config);

    runtime
        .prepare(&sandbox, &CancellationToken::new())
        .await
        .expect_err("prepare() succeeded without mkramfs");
    let rootfs: PathBuf = dir.path().join("lcow-rootfs");
    let initrd: Vec<u8> = std::fs::read(rootfs.join(r"initrd\initrd\app.elf")).expect("no initrd");
    assert_eq!(initrd, b"app v1");
    assert!(rootfs.join(r"ramfs\ramfs\lib\libc.so").is_file(), "no ramfs directory");
    // Opened without sharing, the initrd cannot be deleted: cleanup() fails until it is closed.
    let file: std::fs::File = std::fs::File::options()
        .read(true)
        .share_mode(0)
        .open(rootfs.join(r"initrd\initrd\app.elf"))
        .expect("failed to open the initrd");
    runtime.cleanup().await.expect_err("removed an open file");
    drop(file);
    runtime.cleanup().await.expect("cleanup() failed");
    assert!(!rootfs.exists(), "cleanup() left the extracted rootfs");
}

/// The rootfs that a task extracts from an `lcow-layer` mount replaces the files left in its
/// directory, and keeps the initrd binary apart from the ramfs directory, even one that holds it:
/// an initrd path that differs from a ramfs path only in case is not found, as in the image, on
/// case-insensitive file systems too. Image paths that lead out of the directory are rejected.
#[test]
fn extract_lcow_rootfs_replaces_stale_files() {
    let dir: tempfile::TempDir = tempfile::tempdir().expect("failed to create a directory");
    let rootfs: PathBuf = dir.path().join("lcow-rootfs");
    std::fs::create_dir_all(rootfs.join("stale")).expect("failed to create a directory");
    let image: NanvixImageConfig = image_config("/ramfs/data/new.txt", Some("/ramfs/data"));
    let options: Vec<String> = crate::lcow::tests::options(&["layer2", "layer1", "layer0"]);

    let (initrd_rootfs, ramfs_rootfs): (PathBuf, PathBuf) =
        extract_lcow_rootfs("scratch", &options, &image, &rootfs).expect("failed to extract");
    let initrd: Vec<u8> =
        std::fs::read(initrd_rootfs.join("ramfs/data/new.txt")).expect("no initrd");
    assert_eq!(initrd, b"new");
    assert!(ramfs_rootfs.join("ramfs/data/new.txt").is_file(), "no ramfs directory");
    assert!(!rootfs.join("stale").exists(), "the files of the previous task are left");
    let image: NanvixImageConfig = image_config("/RAMFS/data/new.txt", Some("/ramfs/data"));
    let error: anyhow::Error = extract_lcow_rootfs("scratch", &options, &image, &rootfs)
        .expect_err("extracted an initrd binary that is not in the image");
    assert!(error.to_string().contains("not found in the image"), "unexpected error: {error:#}");
    for (initrd, ramfs) in [
        ("/ramfs/../app.elf", Some("/ramfs")),
        ("/app.elf", Some("/x/../y")),
    ] {
        let image: NanvixImageConfig = image_config(initrd, ramfs);
        let error: anyhow::Error = extract_lcow_rootfs("scratch", &options, &image, &rootfs)
            .expect_err("extracted a path out of the rootfs");
        assert!(error.to_string().contains("invalid path"), "unexpected error: {error:#}");
    }
}
