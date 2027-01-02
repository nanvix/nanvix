// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Session executor: boots a session image, whose init process is the exec supervisor
//! `session-init`, in a User VM of the test process, and runs the programs of its ramfs image (the
//! `-ramfs` option of `extra_nanvixd_args`) through the session API of the User VM, one at a time
//! in one boot, and checks their outcomes (see `drive()`).

use crate::{
    config::RunnerConfig,
    deadline::DeadlineExempt,
    log_layout::TestLogLayout,
};
use ::anyhow::{
    Context,
    Result,
    anyhow,
};
use ::nanvix::{
    sandbox_config::{
        HostFilter,
        HostIngress,
        NetworkingMode,
    },
    sys::error::ErrorCode,
    syscall::session::{
        SessionEvent,
        SessionExecRequest,
        SessionOperationId,
    },
    uservm::{
        standalone::{
            StandaloneVmController,
            StandaloneVmHandle,
            StandaloneVmIo,
            StandaloneVmSession,
        },
        teardown::UncleanShutdown,
    },
};
use ::std::{
    path::Path,
    sync::{
        Arc,
        atomic::{
            AtomicBool,
            Ordering,
        },
    },
    time::Duration,
};
use ::tokio::{
    sync::mpsc,
    task::JoinHandle,
    time::timeout,
};
use ::tokio_util::sync::CancellationToken;

/// Lines of the console of the VM that the target writes, which tell the scenario how far its
/// programs got.
type Console = mpsc::Receiver<Vec<u8>>;

/// Start of the lines that the target writes for the scenario.
const MARKER: &[u8] = b"session-target: ";

/// Number of bytes of a line of the console that the scenario gets at most.
const LINE_LIMIT: usize = 128;

/// Number of lines of the target that may wait for the scenario: a guest that writes more, faster
/// than the scenario takes them, loses the others.
const LINE_QUEUE: usize = 64;

/// Maximum time that the supervisor takes to report an event, the target to write a line, and the
/// VM to exit after `SHUTDOWN`: half the time limit of the test, so that a step that stalls fails
/// with what it waited for before the time limit stops the test.
const EVENT_TIMEOUT: Duration = Duration::from_secs(60);

/// Time that the teardown of an iteration gives the VM to stop, on request and after an abort, and
/// its output to end.
const GRACE: Duration = Duration::from_secs(120);

/// Time during which a `CANCEL` of a request that does not run must change nothing.
const QUIET_TIME: Duration = Duration::from_millis(500);

/// Number of bytes of the output of the programs that the log of an iteration keeps at most.
const OUTPUT_LIMIT: usize = 1 << 20;

/// Error of an iteration whose VM did not stop on request, or left a task behind, and may still
/// run: the runner then runs no other test.
#[derive(Debug)]
pub(crate) struct VmNotStopped;

impl ::std::fmt::Display for VmNotStopped {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter.write_str("the VM did not stop on request, or left a task behind")
    }
}

impl ::std::error::Error for VmNotStopped {}

/// VM of an iteration, whose exit a task of its own waits for.
struct SessionVm {
    /// Task that waits for the VM to exit.
    exit: JoinHandle<Result<u16>>,
    /// Whether the VM exited, but left a task behind, which may still run.
    left_behind: Arc<AtomicBool>,
}

impl SessionVm {
    /// Waits for the VM to exit, with `wait`, in a task of its own, which records whether the VM
    /// left a task behind, whichever step of the iteration gets its result.
    fn supervise(wait: impl Future<Output = Result<u16>> + Send + 'static) -> Self {
        let left_behind: Arc<AtomicBool> = Arc::default();
        let record: Arc<AtomicBool> = left_behind.clone();
        let exit: JoinHandle<Result<u16>> = tokio::spawn(async move {
            let result: Result<u16> = wait.await;
            if let Err(error) = &result
                && let Some(unclean) = error.downcast_ref::<UncleanShutdown>()
            {
                record.store(unclean.task_running(), Ordering::SeqCst);
            }
            result
        });
        Self { exit, left_behind }
    }

    /// Stops the VM as [`stop`] does, and returns whether it stopped on request and left no task
    /// behind.
    async fn stop(
        &mut self,
        request_stop: impl FnOnce(),
        abort: impl FnOnce(),
        grace: Duration,
    ) -> bool {
        let stopped: bool = stop(&mut self.exit, request_stop, abort, grace).await;
        stopped && !self.left_behind.load(Ordering::SeqCst)
    }
}

/// Start of the line that the `wait` mode of the target writes once it runs, before its tag.
const WAIT_READY: &str = "session-target: wait ready";

/// Start of the line that the `orphan` mode of the target writes, before the child that it forked.
const ORPHAN_CHILD: &str = "session-target: orphan child";

/// Line that the child of the `group` mode of the target writes once `SIGTERM` would end it.
const GROUP_READY: &str = "session-target: group ready";

/// Path of the program of the test in the ramfs image.
const TARGET: &str = "/target";

/// Number of programs that leave a child behind, more than the guest could run without reclaiming.
const ORPHAN_RUNS: SessionOperationId = 30;

/// Numbers of `SIGKILL` and `SIGTERM`, and statuses of the programs that they terminate.
const SIGKILL: (u32, i32) = (9, 128 + 9);
const SIGTERM: (u32, i32) = (15, 128 + 15);

/// Number of `SIGCONT`, which changes nothing for a program that is not stopped.
const SIGCONT: u32 = 18;

/// Signals of the `CANCEL`s of a burst, which the `wait` mode of the target ignores: realtime
/// signals (33 to 35), each request of which waits in the queue of the supervisor, up to
/// `SIGQUEUE_MAX` of them, and `SIGCONT`, `SIGURG` and `SIGWINCH`, which wait once each.
const BURST_SIGNALS: [u32; 6] = [33, SIGCONT, 34, 23, 35, 28];

/// Number of `CANCEL`s in a burst, more than the queue of signals of the supervisor has slots.
const CANCEL_BURST: usize = 150;

/// Boots the session image `program_path` in a new VM for each iteration, with the `-ramfs` image
/// of `extra_nanvixd_args` (relative to the working directory of `runner_config`), and runs the
/// programs of the test through its supervisor. Fails if `extra_nanvixd_args` holds anything else,
/// or if an image, or the kernel, is not a regular file.
pub(crate) async fn test_with_session_executor(
    runner_config: &RunnerConfig,
    iterations: usize,
    program_path: &str,
    log_layout: &TestLogLayout,
    extra_nanvixd_args: &[String],
    cancellation_token: CancellationToken,
) -> Result<()> {
    let directory: &Path = Path::new(&runner_config.working_directory);
    let kernel: String = directory.join("bin/kernel.elf").display().to_string();
    let ramfs: &str = crate::config::session_ramfs(extra_nanvixd_args).ok_or_else(|| {
        anyhow!("the session executor takes `-ramfs <image>` only ({extra_nanvixd_args:?})")
    })?;
    let ramfs: String = directory.join(ramfs).display().to_string();
    // The VM could block as it opens anything else, such as a FIFO, beyond the reach of its abort.
    for path in [kernel.as_str(), program_path, ramfs.as_str()] {
        ::anyhow::ensure!(Path::new(path).is_file(), "not a regular file: {path}");
    }
    for iteration in 0..iterations {
        ::anyhow::ensure!(!cancellation_token.is_cancelled(), "cancelled");
        let stderr: String = log_layout
            .allocate_runner_logs(Some(iteration))
            .stderr
            .display()
            .to_string();
        let (mut handle, mut io): (StandaloneVmHandle, StandaloneVmIo) = StandaloneVmHandle::spawn(
            kernel.clone(),
            Some(program_path.to_string()),
            None,
            None,
            Some(ramfs.clone()),
            Some(stderr),
            None,
            Vec::new(),
            Vec::new(),
            NetworkingMode::Disabled,
            HostFilter::default(),
            HostIngress::default(),
            false,
            false,
            #[cfg(feature = "gdb")]
            None,
        );
        let controller: StandaloneVmController = handle.controller();
        let (console_tx, mut console): (mpsc::Sender<Vec<u8>>, Console) = mpsc::channel(LINE_QUEUE);
        let mut output: JoinHandle<Vec<u8>> = tokio::spawn(async move {
            let (mut output, mut line): (Vec<u8>, Vec<u8>) = (Vec::new(), Vec::new());
            while let Some(data) = io.output_rx.recv().await {
                // The scenario gets the lines of the target, however much the log keeps.
                for byte in data.iter().copied() {
                    match byte {
                        b'\n' if line.starts_with(MARKER) => {
                            let _ = console_tx.try_send(::std::mem::take(&mut line));
                        },
                        b'\n' => line.clear(),
                        byte if line.len() < LINE_LIMIT => line.push(byte),
                        _ => {},
                    }
                }
                output.extend(data.iter().take(OUTPUT_LIMIT.saturating_sub(output.len())));
            }
            output
        });
        // A VM without a session still goes through the teardown below, which stops it.
        let mut session: Option<StandaloneVmSession> = handle.take_session();
        let mut vm: SessionVm = SessionVm::supervise(handle.wait());
        // The run ends at the first error of the scenario, before the exit of the VM that may explain
        // it, so that the time limit, which cancels the run, cannot take a failure for a timeout.
        let run: Option<Result<()>> = match cancellation_token
            .run_until_cancelled(async {
                let session: &mut StandaloneVmSession =
                    session.as_mut().context("the VM has no session")?;
                drive(session, &mut console).await
            })
            .await
        {
            Some(Ok(())) => {
                cancellation_token
                    .run_until_cancelled(wait_for_exit(&mut vm.exit))
                    .await
            },
            Some(Err(e)) => {
                Some(Err(anyhow!("{e:#} (VM exit: {:?})", timeout(QUIET_TIME, &mut vm.exit).await)))
            },
            None => None,
        };
        let request_stop = || drop(controller.request_stop());
        let stopped: bool = vm.stop(request_stop, || controller.abort(), GRACE).await;
        // The output ends with the VM: an output that does not, or a failed collection, fails the
        // iteration, unless its run or its teardown failed first.
        let saved: Result<()> = match timeout(GRACE, &mut output).await {
            Ok(Ok(out)) => log_layout.persist_program_output(iteration, &out).map(drop),
            Ok(Err(error)) => Err(anyhow!("failed to collect the output of the VM ({error})")),
            Err(_) => {
                output.abort();
                Err(anyhow!("the output of the VM did not end in time"))
            },
        };
        let result: Result<()> = outcome(stopped, run);
        result.inspect_err(|error| ::log::error!("test_with_session_executor(): {error:#}"))?;
        // The time limit does not cover the teardown: an output that it fails to collect or save is a
        // failure, not a timeout.
        saved.map_err(DeadlineExempt)?;
    }
    Ok(())
}

/// Waits for the VM that `vm` waits for to exit after `SHUTDOWN`, and fails unless it exits with
/// status 0 within [`EVENT_TIMEOUT`], and shuts down cleanly.
async fn wait_for_exit(vm: &mut JoinHandle<Result<u16>>) -> Result<()> {
    match timeout(EVENT_TIMEOUT, vm).await {
        Ok(Ok(Ok(0))) => Ok(()),
        Ok(Ok(Err(error))) => Err(error.context("the VM failed after SHUTDOWN")),
        Ok(status) => Err(anyhow!("the VM did not exit with status 0 ({status:?})")),
        Err(_) => Err(anyhow!("the VM did not exit after SHUTDOWN")),
    }
}

/// Stops the VM that `vm` waits for, if it still runs: asks it to stop (`request_stop`), and gives
/// it `grace` to do so, even if the request finds it stopping already, and only if it does not,
/// aborts it (`abort`) and waits for it again, at most `grace`, so that the next iteration never
/// overlaps it. Returns whether the VM stopped on request.
async fn stop<T>(
    vm: &mut JoinHandle<T>,
    request_stop: impl FnOnce(),
    abort: impl FnOnce(),
    grace: Duration,
) -> bool {
    let stopped: bool = vm.is_finished() || {
        request_stop();
        timeout(grace, &mut *vm).await.is_ok()
    };
    // An aborted VM ends at once, unless a thread of it blocks in the host: the runner, which then
    // stops all tests, leaves that thread behind as the process exits.
    if !stopped {
        abort();
        let _ = timeout(grace, &mut *vm).await;
    }
    stopped
}

/// Returns the result of an iteration whose run gave `run`, or `None` if the test was cancelled, and
/// whose VM `stopped` on request or not: a VM that may still run fails the iteration first, which
/// makes the runner stop all tests, and the failure of a run that the test did not cancel is exempt
/// from its time limit ([`DeadlineExempt`]), even if the limit expired as its VM stopped.
fn outcome(stopped: bool, run: Option<Result<()>>) -> Result<()> {
    let result: Result<()> = match run {
        Some(result) => result.map_err(|error| DeadlineExempt(error).into()),
        None => Err(anyhow!("cancelled")),
    };
    match (stopped, result) {
        (true, result) => result,
        (false, Ok(())) => Err(VmNotStopped.into()),
        (false, Err(error)) => Err(error.context(VmNotStopped)),
    }
}

/// Runs the programs of the test through the supervisor, and checks their outcomes, reading the
/// output of the programs from `console`.
async fn drive(session: &mut StandaloneVmSession, console: &mut Console) -> Result<()> {
    check(next_event(session).await, SessionEvent::Ready)?;

    // Two different programs run one after the other, and exit with distinct statuses.
    run_to_exit(session, 1, &["/hello"], 0).await?;
    run_to_exit(session, 2, &[TARGET, "exit", "42"], 42).await?;

    // A program that cannot start leaves the supervisor ready.
    check(exec(session, 3, &["/missing"]).await, SessionEvent::Started { op: 3, pid: 0 })?;
    let errno: i32 = ErrorCode::NoSuchEntry.get();
    check(next_event(session).await, SessionEvent::Failed { op: 3, errno })?;

    // An EXEC is BUSY while a program runs, and a CANCEL stops only the program that it names, with
    // its signal, once the program runs (it says so), or as soon as it started. Neither the request
    // that was BUSY nor one that ended names it.
    start_waiting(session, console, 4, true).await?;
    check(exec(session, 5, &["/hello"]).await, SessionEvent::Busy { op: 5 })?;
    for op in [5, 2] {
        session.cancel(op, SIGKILL.0).await?;
    }
    if let Ok(event) = timeout(QUIET_TIME, next_event(session)).await {
        return Err(anyhow!("a stale CANCEL had an effect (event={:?})", event?));
    }
    // A burst of CANCELs, more than the queue of the supervisor has slots, of signals that the
    // program ignores, with more realtime ones than `SIGQUEUE_MAX`, leaves a backlog of distinct
    // requests in the queue, which must not lose the SIGTERM that follows.
    for signal in BURST_SIGNALS.into_iter().cycle().take(CANCEL_BURST) {
        session.cancel(4, signal).await?;
    }
    session.cancel(4, SIGTERM.0).await?;
    let status: i32 = SIGTERM.1;
    check(next_event(session).await, SessionEvent::Exited { op: 4, status })?;
    // The request that was BUSY runs under the same identifier, which no stale CANCEL(SIGKILL) of
    // it reaches: its program ends with the SIGTERM of the CANCEL that comes once it runs.
    start_waiting(session, console, 5, true).await?;
    session.cancel(5, SIGTERM.0).await?;
    check(next_event(session).await, SessionEvent::Exited { op: 5, status })?;
    start_waiting(session, console, 6, false).await?;
    session.cancel(6, SIGKILL.0).await?;
    let status: i32 = SIGKILL.1;
    check(next_event(session).await, SessionEvent::Exited { op: 6, status })?;

    // The BUSY request took no operation identifier, which the request above used again, but an
    // EXEC that names no greater identifier than the last one that ran fails at once, as does one
    // that names an earlier one.
    let errno: i32 = ErrorCode::InvalidArgument.get();
    for op in [6, 5] {
        check(exec(session, op, &["/hello"]).await, SessionEvent::Failed { op, errno })?;
    }

    // The supervisor reclaims the child that each program leaves behind, with its descriptors,
    // before the next one starts, which takes the lock that the child held, and checks that procd
    // reaped the child, which the previous program names on the console; a last program checks the
    // child of the last of them.
    let mut child: Option<String> = None;
    for op in 7..=7 + ORPHAN_RUNS {
        let mode: &str = if op < 7 + ORPHAN_RUNS {
            "orphan"
        } else {
            "lock"
        };
        let argv: Vec<&str> = [TARGET, mode].into_iter().chain(child.as_deref()).collect();
        run_to_exit(session, op, &argv, 0).await?;
        if op < 7 + ORPHAN_RUNS {
            let prefix: &[u8] = ORPHAN_CHILD.as_bytes();
            let line: Vec<u8> = wait_for_line(console, |line| line.starts_with(prefix))
                .await
                .with_context(|| format!("no line `{ORPHAN_CHILD}` of request {op}"))?;
            let pid: &[u8] = line.strip_prefix(prefix).unwrap_or_default();
            child = Some(String::from_utf8_lossy(pid).trim().to_string());
        }
    }

    // A CANCEL signals the whole process group of the program, which ends only once its child died
    // of the signal (sent once the child reports that the signal would end it).
    let op: SessionOperationId = 8 + ORPHAN_RUNS;
    check(exec(session, op, &[TARGET, "group"]).await, SessionEvent::Started { op, pid: 0 })?;
    wait_for_line(console, |line| line == GROUP_READY.as_bytes()).await?;
    session.cancel(op, SIGTERM.0).await?;
    check(next_event(session).await, SessionEvent::Exited { op, status: 0 })?;

    // SHUTDOWN stops the program that runs, and powers the guest off.
    start_waiting(session, console, 102, true).await?;
    session.shutdown().await?;
    let status: i32 = SIGKILL.1;
    check(next_event(session).await, SessionEvent::Exited { op: 102, status }).map(drop)
}

/// Runs `/target wait` as request `op`, and waits until it says that it runs, as the process that
/// `STARTED` names, if `ready`, but not past an event of the supervisor, which then tells that the
/// program ended first. Only the wait for the line has a time limit: no event is due meanwhile.
async fn start_waiting(
    session: &mut StandaloneVmSession,
    console: &mut Console,
    op: SessionOperationId,
    ready: bool,
) -> Result<()> {
    let tag: String = op.to_string();
    let started: SessionEvent = check(
        exec(session, op, &[TARGET, "wait", &tag]).await,
        SessionEvent::Started { op, pid: 0 },
    )?;
    if let (true, SessionEvent::Started { pid, .. }) = (ready, started) {
        let marker: String = format!("{WAIT_READY} {tag} {pid}");
        ::tokio::select! {
            biased;
            // The program must run as the scenario signals it: an event tells that it ended.
            event = session.next_event() => {
                return Err(anyhow!("the program ended before it said that it runs ({event:?})"));
            },
            line = wait_for_line(console, |line| line == marker.as_bytes()) => {
                line.map(drop).with_context(|| format!("no line `{marker}` of request {op}"))?
            },
        }
    }
    Ok(())
}

/// Runs the program of `argv` as request `op`, and checks that it exits with `status`.
async fn run_to_exit(
    session: &mut StandaloneVmSession,
    op: SessionOperationId,
    argv: &[&str],
    status: i32,
) -> Result<()> {
    check(exec(session, op, argv).await, SessionEvent::Started { op, pid: 0 })?;
    check(next_event(session).await, SessionEvent::Exited { op, status }).map(drop)
}

/// Sends request `op`, which runs the program `argv[0]` with `argv`, and returns the next event.
async fn exec(
    session: &mut StandaloneVmSession,
    op: SessionOperationId,
    argv: &[&str],
) -> Result<SessionEvent> {
    let args: Vec<String> = argv.iter().map(|arg| arg.to_string()).collect();
    let request: SessionExecRequest = SessionExecRequest::new(op, args[0].clone(), args, vec![])
        .map_err(|error| anyhow!("invalid request (op={op}, error={error:?})"))?;
    session.exec(&request).await?;
    next_event(session).await
}

/// Waits until the target writes a line to `console` that `matches`, past its other lines, and
/// returns it, or fails once [`EVENT_TIMEOUT`] passes.
async fn wait_for_line(console: &mut Console, matches: impl Fn(&[u8]) -> bool) -> Result<Vec<u8>> {
    let search = async {
        while let Some(line) = console.recv().await {
            if matches(&line) {
                return Ok(line);
            }
        }
        Err(anyhow!("the console of the VM closed"))
    };
    timeout(EVENT_TIMEOUT, search)
        .await
        .map_err(|_| anyhow!("the target wrote no such line in time"))?
}

/// Waits for the next event of the supervisor.
async fn next_event(session: &mut StandaloneVmSession) -> Result<SessionEvent> {
    timeout(EVENT_TIMEOUT, session.next_event())
        .await
        .map_err(|_| anyhow!("the supervisor reported no event in time"))?
        .ok_or_else(|| anyhow!("the session closed"))
}

/// Checks that `event` is `expected`, whatever user process a `STARTED` names, and returns it, or
/// fails with the event that the scenario waited for if the supervisor reported none.
fn check(event: Result<SessionEvent>, expected: SessionEvent) -> Result<SessionEvent> {
    let event: SessionEvent = event.with_context(|| format!("waiting for {expected:?}"))?;
    let matches: bool = match (event, expected) {
        (SessionEvent::Started { op, pid }, SessionEvent::Started { op: other, .. }) => {
            op == other && pid > ::nanvix::sys::pm::ProcessIdentifier::INIT_RAW
        },
        (event, expected) => event == expected,
    };
    ::anyhow::ensure!(matches, "unexpected session event (event={event:?}, expected={expected:?})");
    Ok(event)
}

#[cfg(test)]
mod tests;
