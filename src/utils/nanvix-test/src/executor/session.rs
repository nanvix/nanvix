// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Session executor.
//!
//! Boots a session image, whose init process is the exec supervisor `session-init`, in a User VM of
//! the test process, and runs the programs of its ramfs image (the `-ramfs` option of
//! `extra_nanvixd_args`) through the session API of the User VM, one at a time in one boot, and
//! checks their outcomes (see `drive()`).

use crate::{
    config::RunnerConfig,
    log_layout::TestLogLayout,
};
use ::anyhow::{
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
    uservm::standalone::{
        StandaloneVmController,
        StandaloneVmHandle,
        StandaloneVmIo,
        StandaloneVmSession,
    },
};
use ::std::{
    path::Path,
    time::Duration,
};
use ::tokio::{
    task::JoinHandle,
    time::timeout,
};
use ::tokio_util::sync::CancellationToken;

/// Maximum time that the supervisor takes to report an event, and the VM to exit.
const EVENT_TIMEOUT: Duration = Duration::from_secs(120);

/// Time during which a `CANCEL` of a request that does not run must change nothing.
const QUIET_TIME: Duration = Duration::from_millis(500);

/// Path of the program of the test in the ramfs image.
const TARGET: &str = "/target";

/// Number of programs that leave a child behind, more than the guest could run without reclaiming.
const ORPHAN_RUNS: SessionOperationId = 30;

/// Numbers of `SIGKILL` and `SIGTERM`, and statuses of the programs that they terminate.
const SIGKILL: (u32, i32) = (9, 128 + 9);
const SIGTERM: (u32, i32) = (15, 128 + 15);

/// Boots the session image `program_path` in a new VM for each of the `iterations`, with the ramfs
/// image of the `-ramfs` option of `extra_nanvixd_args` (both relative to the working directory of
/// `runner_config`, as for nanvixd), and runs the programs of the test through its supervisor.
/// Fails before it boots a VM if `extra_nanvixd_args` is anything but `-ramfs <image>`.
pub(crate) async fn test_with_session_executor(
    runner_config: &RunnerConfig,
    iterations: usize,
    program_path: &str,
    log_layout: &TestLogLayout,
    extra_nanvixd_args: &[String],
    cancellation_token: CancellationToken,
) -> Result<()> {
    let directory: &Path = Path::new(&runner_config.working_directory);
    let kernel: String = directory
        .join("bin")
        .join("kernel.elf")
        .display()
        .to_string();
    let ramfs: String = match extra_nanvixd_args {
        [option, ramfs] if option == "-ramfs" => directory.join(ramfs).display().to_string(),
        args => return Err(anyhow!("the session executor takes `-ramfs <image>` only ({args:?})")),
    };
    for iteration in 0..iterations {
        let stderr: String = log_layout
            .allocate_runner_logs(Some(iteration))
            .stderr
            .display()
            .to_string();
        let (mut handle, io): (StandaloneVmHandle, StandaloneVmIo) = StandaloneVmHandle::spawn(
            kernel.clone(),
            Some(directory.join(program_path).display().to_string()),
            None,
            None,
            Some(ramfs.clone()),
            Some(stderr),
            None,
            Vec::new(),
            NetworkingMode::Disabled,
            HostFilter::default(),
            HostIngress::default(),
            false,
            #[cfg(feature = "gdb")]
            None,
        );
        let controller: StandaloneVmController = handle.controller();
        let output: JoinHandle<Vec<u8>> = tokio::spawn(async move {
            let mut io: StandaloneVmIo = io;
            let mut output: Vec<u8> = Vec::new();
            while let Some(data) = io.output_rx.recv().await {
                output.extend_from_slice(&data);
            }
            output
        });
        let mut session: StandaloneVmSession = handle
            .take_session()
            .ok_or_else(|| anyhow!("the VM has no session"))?;

        let result: Result<()> = cancellation_token
            .run_until_cancelled(async {
                drive(&mut session).await?;
                match timeout(EVENT_TIMEOUT, handle.wait()).await {
                    Ok(Ok(0)) => Ok(()),
                    Ok(status) => Err(anyhow!("the VM did not exit with status 0 ({status:?})")),
                    Err(_) => Err(anyhow!("the VM did not exit after SHUTDOWN")),
                }
            })
            .await
            .unwrap_or_else(|| Err(anyhow!("cancelled")));
        controller.abort();
        if let Ok(output) = output.await {
            log_layout.persist_program_output(iteration, output.as_slice())?;
        }
        result.inspect_err(|error| ::log::error!("test_with_session_executor(): {error}"))?;
    }
    Ok(())
}

/// Runs the programs of the test through the supervisor, and checks their outcomes.
async fn drive(session: &mut StandaloneVmSession) -> Result<()> {
    check(next_event(session).await?, SessionEvent::Ready)?;

    // Two different programs run one after the other, and exit with distinct statuses.
    run_to_exit(session, 1, "/hello", &[], 0).await?;
    run_to_exit(session, 2, TARGET, &["exit", "42"], 42).await?;

    // A program that cannot start leaves the supervisor ready.
    check(exec(session, 3, "/missing", &[]).await?, SessionEvent::Started { op: 3, pid: 0 })?;
    let errno: i32 = ErrorCode::NoSuchEntry.get();
    check(next_event(session).await?, SessionEvent::Failed { op: 3, errno })?;

    // An EXEC is BUSY while a program runs, and a CANCEL stops only the program that it names, with
    // its signal, once the program runs (after the quiet time), or as soon as it started.
    check(exec(session, 4, TARGET, &["wait"]).await?, SessionEvent::Started { op: 4, pid: 0 })?;
    check(exec(session, 5, "/hello", &[]).await?, SessionEvent::Busy { op: 5 })?;
    session.cancel(5, SIGKILL.0).await?;
    if let Ok(event) = timeout(QUIET_TIME, session.next_event()).await {
        return Err(anyhow!("a stale CANCEL had an effect (event={event:?})"));
    }
    session.cancel(4, SIGTERM.0).await?;
    let status: i32 = SIGTERM.1;
    check(next_event(session).await?, SessionEvent::Exited { op: 4, status })?;
    check(exec(session, 6, TARGET, &["wait"]).await?, SessionEvent::Started { op: 6, pid: 0 })?;
    session.cancel(6, SIGKILL.0).await?;
    let status: i32 = SIGKILL.1;
    check(next_event(session).await?, SessionEvent::Exited { op: 6, status })?;

    // The supervisor reclaims the child that each program leaves behind before the next one starts.
    for op in 7..7 + ORPHAN_RUNS {
        run_to_exit(session, op, TARGET, &["orphan"], 0).await?;
    }

    // SHUTDOWN stops the program that runs, and powers the guest off.
    check(exec(session, 102, TARGET, &["wait"]).await?, SessionEvent::Started { op: 102, pid: 0 })?;
    session.shutdown().await?;
    let status: i32 = SIGKILL.1;
    check(next_event(session).await?, SessionEvent::Exited { op: 102, status })
}

/// Runs the program at `path` with `args` as request `op`, and checks that it exits with `status`.
async fn run_to_exit(
    session: &mut StandaloneVmSession,
    op: SessionOperationId,
    path: &str,
    args: &[&str],
    status: i32,
) -> Result<()> {
    check(exec(session, op, path, args).await?, SessionEvent::Started { op, pid: 0 })?;
    check(next_event(session).await?, SessionEvent::Exited { op, status })
}

/// Sends request `op`, which runs the program at `path` with `args`, and returns the next event.
async fn exec(
    session: &mut StandaloneVmSession,
    op: SessionOperationId,
    path: &str,
    args: &[&str],
) -> Result<SessionEvent> {
    let argv: Vec<String> = ::std::iter::once(path)
        .chain(args.iter().copied())
        .map(String::from)
        .collect();
    let request: SessionExecRequest =
        SessionExecRequest::new(op, path.to_string(), argv, vec![])
            .map_err(|error| anyhow!("invalid request (op={op}, error={error:?})"))?;
    session.exec(&request).await?;
    next_event(session).await
}

/// Waits for the next event of the supervisor.
async fn next_event(session: &mut StandaloneVmSession) -> Result<SessionEvent> {
    timeout(EVENT_TIMEOUT, session.next_event())
        .await
        .map_err(|_| anyhow!("the supervisor reported no event in time"))?
        .ok_or_else(|| anyhow!("the session closed"))
}

/// Checks that the supervisor reported `expected`, whatever user process a `STARTED` names.
fn check(event: SessionEvent, expected: SessionEvent) -> Result<()> {
    let matches: bool = match (event, expected) {
        (SessionEvent::Started { op, pid }, SessionEvent::Started { op: other, .. }) => {
            op == other && pid > ::nanvix::sys::pm::ProcessIdentifier::INIT_RAW
        },
        (event, expected) => event == expected,
    };
    if !matches {
        return Err(anyhow!("unexpected session event (event={event:?}, expected={expected:?})"));
    }
    Ok(())
}
