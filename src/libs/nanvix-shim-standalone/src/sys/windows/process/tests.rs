// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::NanvixProcess;
use std::{
    os::windows::io::OwnedHandle,
    process::{
        ExitStatus,
        Stdio,
    },
};
use tokio::process::{
    Child,
    Command,
};

/// Signal with which `cleanup()` kills nanvixd.
const SIGKILL: u32 = 9;

/// Starts a process that runs until its standard input is closed, so that it exits once the test
/// drops it, even if the test fails.
fn spawn_idle_process() -> Child {
    Command::new("cmd.exe")
        .args(["/d", "/q"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("failed to start a process")
}

/// `kill()` terminates the process, and returns once it exited.
#[tokio::test]
async fn kill_terminates_process() {
    let mut child: Child = spawn_idle_process();
    let mut process: NanvixProcess =
        NanvixProcess::new(&child).expect("failed to record the process");

    process.kill(SIGKILL).await.expect("kill() failed");
    let status: Option<ExitStatus> = child.try_wait().expect("failed to check the process");
    assert!(status.is_some(), "kill() returned before the process exited");
}

/// `kill()` leaves alone a process whose creation time is not the recorded one: the recorded
/// process exited, and another one took over its ID.
#[tokio::test]
async fn kill_spares_process_that_took_over_id() {
    let mut child: Child = spawn_idle_process();
    let recorded: NanvixProcess = NanvixProcess::new(&child).expect("failed to record the process");
    let mut process: NanvixProcess = NanvixProcess {
        pid: recorded.pid,
        creation_time: recorded.creation_time + 1,
    };

    process.kill(SIGKILL).await.expect("kill() failed");
    let status: Option<ExitStatus> = child.try_wait().expect("failed to check the process");
    assert!(status.is_none(), "kill() terminated another process: {status:?}");

    child.kill().await.expect("failed to kill the process");
}

/// `kill()` succeeds on a process that already exited, whether a handle still keeps the process
/// around (as the watcher of nanvixd does until it waits for it) or its ID is free.
#[tokio::test]
async fn kill_ignores_exited_process() {
    let mut child: Child = spawn_idle_process();
    let mut process: NanvixProcess =
        NanvixProcess::new(&child).expect("failed to record the process");
    let handle: OwnedHandle = process
        .open()
        .expect("failed to open the process")
        .expect("the process is gone");
    child.kill().await.expect("failed to kill the process");

    process
        .kill(SIGKILL)
        .await
        .expect("kill() failed on an exited process");
    drop(handle);
    process
        .kill(SIGKILL)
        .await
        .expect("kill() failed on a process that is gone");
}
