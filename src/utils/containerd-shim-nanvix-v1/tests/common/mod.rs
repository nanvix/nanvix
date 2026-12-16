// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Helpers for the tests that act as containerd: they start the shim with its `start` action, and
//! send requests to the ttrpc server whose address it reports.

// Each test crate uses only some of the helpers.
#![allow(dead_code)]

use std::{
    io::Read,
    path::Path,
    process::{
        Child,
        Command,
        Stdio,
    },
    sync::mpsc,
    time::Duration,
};

use containerd_shim_protos::{
    shim_async::{
        Client,
        TaskClient,
    },
    ttrpc,
};

/// Path of the shim executable.
pub const SHIM: &str = env!("CARGO_BIN_EXE_containerd-shim-nanvix-v1");

/// Namespace of the tasks that the tests create.
pub const NAMESPACE: &str = "nanvix-test";

/// Directory of the sockets of the shims on Unix (see `SOCKET_ROOT` in nanvix-shim-proto).
const UNIX_SOCKET_DIR: &str = "/run/containerd/s";

/// Time within which the output of the `start` action must reach its end.
const START_TIMEOUT: Duration = Duration::from_secs(30);

/// Time within which the shim must reply to a request: `Create` waits for nanvixd to start.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

/// Interval at which [`wait_for_exit()`] checks whether a process exited.
const EXIT_POLL_INTERVAL: Duration = Duration::from_millis(50);

/// Time for which [`Shim`], when dropped, waits for the shim server to stop its task and exit on
/// Unix, before it kills it: more than the 10 s for which the shim waits for its task to stop.
const STOP_TIMEOUT: Duration = Duration::from_secs(15);

/// Shim server that [`start()`] started. When dropped, it stops the shim server if it still runs,
/// and the nanvixd process of its task, if any, so that a failed test does not leave them behind.
pub struct Shim {
    /// Address of the ttrpc server of the shim, as the `start` action reported it.
    pub address: String,
    /// ID of the process of the shim server.
    pub pid: u32,
    /// ID of the nanvixd process of the task of the shim, once the test knows it.
    pub daemon: Option<u32>,
}

impl Drop for Shim {
    fn drop(&mut self) {
        if process_runs(self.pid) {
            stop(self.pid);
        }
        if let Some(daemon) = self.daemon.filter(|pid: &u32| process_runs(*pid)) {
            kill_tree(daemon);
        }
    }
}

/// Tells whether the shim can listen: on Unix, it creates its socket in `/run/containerd`, which
/// only root can do.
pub fn can_listen() -> bool {
    cfg!(windows)
        || (std::fs::create_dir_all(UNIX_SOCKET_DIR).is_ok()
            && tempfile::NamedTempFile::new_in(UNIX_SOCKET_DIR).is_ok())
}

/// Starts the shim for the task `id`, whose bundle is `bundle`, as containerd does: run its `start`
/// action in the bundle, read its output (standard output and standard error) to its end, and parse
/// the bootstrap parameters from it. Checks that the output reaches its end, and that `start`
/// succeeds, although the server that `start` spawned keeps running.
pub fn start(bundle: &Path, id: &str) -> Shim {
    // The address of containerd only names the address of the shim, which is unique to the bundle.
    let containerd: String = bundle.display().to_string();
    let (mut output, writer) = std::io::pipe().expect("failed to create a pipe");
    let mut start: Child = {
        let mut command: Command = Command::new(SHIM);
        command
            .args(["-namespace", NAMESPACE, "-address", &containerd])
            .args(["-publish-binary", "containerd", "-id", id, "start"])
            .current_dir(bundle)
            // The output holds the standard error, so log no more than errors, whatever the
            // environment of the test.
            .env_remove("RUST_LOG")
            .stdin(Stdio::null())
            .stdout(writer.try_clone().expect("failed to duplicate the pipe"))
            .stderr(writer);
        // Dropping the command closes the copies of the pipe that this process holds.
        command.spawn().expect("failed to run the start action")
    };

    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes: Vec<u8> = Vec::new();
        let _ = sender.send(output.read_to_end(&mut bytes).map(|_| bytes));
    });
    let output: Vec<u8> = match receiver.recv_timeout(START_TIMEOUT) {
        Ok(output) => output.expect("failed to read the output of the start action"),
        Err(e) => {
            // Stop what holds the output open, so that it does not outlive the test: `start`, and
            // the server, if `start` recorded it.
            if matches!(start.try_wait(), Ok(None)) {
                kill_tree(start.id());
            }
            if let Some(pid) = read_pid(bundle) {
                stop(pid);
            }
            panic!("the output of the start action did not reach its end: {e}");
        },
    };
    let output: String = String::from_utf8_lossy(&output).into_owned();
    let status: std::process::ExitStatus = start.wait().expect("failed to wait for start");
    assert!(status.success(), "the start action failed ({status}): {output}");

    let response: serde_json::Value = serde_json::from_str(&output)
        .unwrap_or_else(|e| panic!("the start action replied {output:?}: {e}"));
    assert_eq!(response["protocol"], "ttrpc", "unexpected reply: {output}");
    assert_eq!(response["version"], containerd_shim_protos::TASK_API_VERSION);
    let address: String = response["address"]
        .as_str()
        .unwrap_or_else(|| panic!("the start action replied no address: {output}"))
        .to_string();

    let pid: u32 = read_pid(bundle).expect("the start action recorded no shim server");
    Shim {
        address,
        pid,
        daemon: None,
    }
}

/// Returns the ID of the shim server that the `start` action recorded in `bundle`, if any.
fn read_pid(bundle: &Path) -> Option<u32> {
    std::fs::read_to_string(bundle.join("shim.pid"))
        .ok()?
        .trim()
        .parse()
        .ok()
}

/// Connects to the ttrpc server of `shim`, which listens once its `start` action returns.
pub async fn connect(shim: &Shim) -> TaskClient {
    let client: Client = Client::connect(&shim.address)
        .await
        .unwrap_or_else(|e| panic!("failed to connect to the shim at {}: {e}", shim.address));
    TaskClient::new(client)
}

/// Returns the context of a request to the shim.
pub fn context() -> ttrpc::context::Context {
    ttrpc::context::with_duration(REQUEST_TIMEOUT)
}

/// Waits for at most `timeout` for the process `pid` to exit, and tells whether it did.
pub async fn wait_for_exit(pid: u32, timeout: Duration) -> bool {
    let deadline: tokio::time::Instant = tokio::time::Instant::now() + timeout;
    while process_runs(pid) {
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(EXIT_POLL_INTERVAL).await;
    }
    true
}

/// Tells whether the process `pid` runs. A process that exited, but that its parent did not wait
/// for yet, does not.
#[cfg(unix)]
pub fn process_runs(pid: u32) -> bool {
    // The state follows the name of the program, which is in parentheses.
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => stat
            .rsplit_once(')')
            .is_some_and(|(_, fields)| !fields.trim_start().starts_with(['Z', 'X'])),
        Err(_) => false,
    }
}

/// Tells whether the process `pid` runs.
#[cfg(windows)]
pub fn process_runs(pid: u32) -> bool {
    use windows_sys::Win32::{
        Foundation::{
            CloseHandle,
            FALSE,
            HANDLE,
            WAIT_TIMEOUT,
        },
        System::Threading::{
            OpenProcess,
            WaitForSingleObject,
            PROCESS_SYNCHRONIZE,
        },
    };

    // SAFETY: `OpenProcess()` has no preconditions, and the other functions get a valid handle.
    unsafe {
        let process: HANDLE = OpenProcess(PROCESS_SYNCHRONIZE, FALSE, pid);
        if process.is_null() {
            return false;
        }
        let runs: bool = WaitForSingleObject(process, 0) == WAIT_TIMEOUT;
        CloseHandle(process);
        runs
    }
}

/// Stops the shim server `pid`. On Unix, ask it to exit with `SIGTERM`, which makes it stop its task
/// first, and kill it if it does not exit within [`STOP_TIMEOUT`]. On Windows, kill it along with the
/// processes that it started, as no signal can ask it to exit.
fn stop(pid: u32) {
    if cfg!(unix) {
        run("kill", &["-TERM", &pid.to_string()]);
        let deadline: std::time::Instant = std::time::Instant::now() + STOP_TIMEOUT;
        while process_runs(pid) && std::time::Instant::now() < deadline {
            std::thread::sleep(EXIT_POLL_INTERVAL);
        }
    }
    if process_runs(pid) {
        kill_tree(pid);
    }
}

/// Kills the process `pid`, and on Windows, the processes that it started.
fn kill_tree(pid: u32) {
    let pid: String = pid.to_string();
    if cfg!(windows) {
        run("taskkill", &["/F", "/T", "/PID", &pid]);
    } else {
        run("kill", &["-KILL", &pid]);
    }
}

/// Runs `program` with `args` to signal a process, and reports if it cannot run.
fn run(program: &str, args: &[&str]) {
    if let Err(e) = Command::new(program).args(args).status() {
        eprintln!("failed to run {program} {args:?}: {e}");
    }
}
