// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use ::std::{
    process::Stdio,
    time::Duration,
};
use ::tokio::{
    io::{
        AsyncBufReadExt,
        AsyncWriteExt,
        BufReader,
    },
    process::{
        ChildStdin,
        ChildStdout,
    },
};

/// Returns the supported counters and the index of task-clock among them, or `None` if the host
/// does not support it (e.g., in a container whose seccomp profile denies `perf_event_open()`).
fn task_clock() -> Option<(Config, usize)> {
    let config: super::super::Config = probe();
    let events: &[Event] = &config.platform.events;
    let index: Option<usize> = events
        .iter()
        .position(|event| event.kind == PERF_TYPE_SOFTWARE);
    if index.is_none() {
        eprintln!("skipping: task-clock is unavailable: {:?}", config.statuses);
    }
    Some((config.platform, index?))
}

/// Keeps the calling thread busy until it has run for `duration`.
fn spin(duration: Duration) {
    let cpu_time = || -> Duration {
        // SAFETY: a zeroed `timespec` is valid, and `clock_gettime()` only writes to it.
        let mut time: ::libc::timespec = unsafe { ::std::mem::zeroed() };
        // SAFETY: see above.
        assert_eq!(unsafe { ::libc::clock_gettime(::libc::CLOCK_THREAD_CPUTIME_ID, &mut time) }, 0);
        Duration::new(time.tv_sec as u64, time.tv_nsec as u32)
    };
    let start: Duration = cpu_time();
    while cpu_time() - start < duration {
        ::std::hint::spin_loop();
    }
}

#[test]
fn process_counters_count_threads_that_start_later() {
    let Some((config, task_clock)) = task_clock() else {
        return;
    };
    let counters: Counters = Counters::current_process(&config).expect("failed to open counters");
    let start: Vec<Value> = counters.read().expect("failed to read the counters");

    ::std::thread::spawn(|| spin(Duration::from_millis(50)))
        .join()
        .expect("the spinning thread failed");

    let end: Vec<Value> = counters.read().expect("failed to read the counters");
    let cpu_time: u64 = end[task_clock]
        .since(start[task_clock])
        .expect("task-clock never counted");
    assert!(cpu_time >= 45_000_000, "task-clock counted {cpu_time} ns of 50 ms of CPU time");
}

#[tokio::test]
async fn spawned_counters_count_the_child_only() {
    let Some((config, task_clock)) = task_clock() else {
        return;
    };
    let mut command: Command = Command::new("sleep");
    command.arg("0.2");

    let (mut child, counters): (Child, Result<Counters, String>) =
        spawn(&config, &mut command).expect("failed to spawn the child");
    let counters: Counters = counters.expect("failed to open the counters");
    // This thread spawned the child, but its own work must not count.
    spin(Duration::from_millis(100));
    child.wait().await.expect("failed to wait for the child");

    let end: Vec<Value> = counters.read().expect("failed to read the counters");
    let cpu_time: u64 = end[task_clock]
        .since(Value::default())
        .expect("task-clock never counted");
    assert!(cpu_time > 0, "task-clock did not count the child");
    assert!(cpu_time < 50_000_000, "task-clock counted {cpu_time} ns, which includes the parent");
}

#[tokio::test]
async fn spawned_counters_count_no_later_child_of_the_spawning_thread() {
    let Some((config, task_clock)) = task_clock() else {
        return;
    };
    let mut command: Command = Command::new("sleep");
    command.arg("0.2");
    let (mut child, counters): (Child, Result<Counters, String>) =
        spawn(&config, &mut command).expect("failed to spawn the child");
    let counters: Counters = counters.expect("failed to open the counters");

    // This thread spawns a busy process afterwards, which must not inherit the counters.
    let busy: &str = "i=0; while [ $i -lt 300000 ]; do i=$((i+1)); done";
    let mut other: Child = Command::new("sh")
        .args(["-c", busy])
        .spawn()
        .expect("failed to spawn the other child");
    other
        .wait()
        .await
        .expect("failed to wait for the other child");
    child.wait().await.expect("failed to wait for the child");

    let end: Vec<Value> = counters.read().expect("failed to read the counters");
    let cpu_time: u64 = end[task_clock]
        .since(Value::default())
        .expect("task-clock never counted");
    assert!(cpu_time < 50_000_000, "task-clock counted {cpu_time} ns, which includes the other");
}

#[tokio::test]
async fn spawned_counters_count_a_live_child() {
    let Some((config, task_clock)) = task_clock() else {
        return;
    };
    // As a nanvixd between the samples of a benchmark, the child stays alive: it waits for a
    // request, keeps a CPU busy, replies, and waits for its input to close.
    let workload: &str =
        "read -r request; i=0; while [ $i -lt 100000 ]; do i=$((i+1)); done; echo done; read -r _";
    let mut command: Command = Command::new("sh");
    command
        .args(["-c", workload])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    let (mut child, counters): (Child, Result<Counters, String>) =
        spawn(&config, &mut command).expect("failed to spawn the child");
    let counters: Counters = counters.expect("failed to open the counters");
    let mut stdin: ChildStdin = child
        .stdin
        .take()
        .expect("failed to take the input of the child");
    let mut stdout: BufReader<ChildStdout> = BufReader::new(
        child
            .stdout
            .take()
            .expect("failed to take the output of the child"),
    );

    // The thread that spawned the child exited, so the counters count the child alone.
    let start: Vec<Value> = counters.read().expect("failed to read the counters");
    stdin
        .write_all(b"go\n")
        .await
        .expect("failed to send the request");
    let mut reply: String = String::new();
    stdout
        .read_line(&mut reply)
        .await
        .expect("failed to read the reply");
    let end: Vec<Value> = counters.read().expect("failed to read the counters");
    let running: bool = child
        .try_wait()
        .expect("failed to check the child")
        .is_none();
    drop(stdin);
    child.wait().await.expect("failed to wait for the child");

    assert_eq!(reply, "done\n", "unexpected reply of the child");
    assert!(running, "the child exited before its counters were read");
    let cpu_time: u64 = end[task_clock]
        .since(start[task_clock])
        .expect("task-clock never counted");
    assert!(cpu_time > 0, "task-clock did not count the workload of the live child");
}
