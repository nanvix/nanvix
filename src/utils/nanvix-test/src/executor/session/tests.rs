// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use crate::deadline::{
    TestDeadline,
    TestOutcome,
};
use ::nanvix::uservm::teardown::TaskEnd;
use ::std::sync::atomic::{
    AtomicBool,
    Ordering,
};

/// Grace period of the tests that expect it to pass, short enough to keep them fast.
const SHORT_GRACE: Duration = Duration::from_millis(50);

/// Time limit of a test that expires as the test runs.
const SHORT_TIME_LIMIT: Duration = Duration::from_millis(50);

/// A VM that stops on request is awaited, not aborted, and the iteration keeps its result.
#[tokio::test]
async fn stop_waits_for_a_vm_that_stops_on_request() {
    let (stop_tx, stop_rx) = ::tokio::sync::oneshot::channel::<()>();
    let mut vm: JoinHandle<()> = tokio::spawn(async move {
        let _ = stop_rx.await;
    });
    let request_stop = || {
        let _ = stop_tx.send(());
    };
    let aborted: AtomicBool = AtomicBool::new(false);
    let abort = || aborted.store(true, Ordering::SeqCst);
    let stopped: bool = stop(&mut vm, request_stop, abort, GRACE).await;
    assert!(stopped, "the VM stopped on request");
    assert!(!aborted.load(Ordering::SeqCst), "a VM that stopped should not be aborted");
    assert!(vm.is_finished(), "the VM should be awaited");
    assert!(outcome(stopped, Some(Ok(()))).is_ok(), "the iteration should keep its result");
}

/// A VM that does not stop on request, as after a cancelled run, is aborted once the grace period
/// passes, and awaited, and the iteration fails with `VmNotStopped`, whatever its result, which
/// makes the runner stop all tests rather than count a timeout.
#[tokio::test]
async fn stop_aborts_a_vm_that_does_not_stop() {
    let mut vm: JoinHandle<()> = tokio::spawn(::std::future::pending());
    let handle: ::tokio::task::AbortHandle = vm.abort_handle();
    let requested: AtomicBool = AtomicBool::new(false);
    let request_stop = || requested.store(true, Ordering::SeqCst);
    let stopped: bool = stop(&mut vm, request_stop, || handle.abort(), SHORT_GRACE).await;
    assert!(!stopped, "the VM did not stop on request");
    assert!(requested.load(Ordering::SeqCst), "the VM should be asked to stop first");
    assert!(vm.is_finished(), "the aborted VM should be awaited");
    for run in [Some(Ok(())), Some(Err(anyhow!("failed"))), None] {
        let error: ::anyhow::Error = outcome(stopped, run).expect_err("the iteration should fail");
        assert!(error.is::<VmNotStopped>(), "the runner should stop all tests ({error:#})");
    }
}

/// A run that fails before the time limit of its test expires fails the test with its error, even
/// if the limit expires as its VM stops, while a run that the limit cancels times out.
#[tokio::test]
async fn run_that_fails_in_time_does_not_time_out() {
    let deadline: TestDeadline = TestDeadline::start(&CancellationToken::new(), SHORT_TIME_LIMIT);
    let expired: Result<(), ::tokio::time::error::Elapsed> =
        timeout(EVENT_TIMEOUT, deadline.token().cancelled()).await;
    expired.expect("the time limit should expire");
    let failed: Result<()> = outcome(true, Some(Err(anyhow!("failed"))));
    assert!(
        matches!(deadline.outcome(failed), TestOutcome::Failed(e) if e.to_string() == "failed"),
        "a run that failed in time should fail the test with its error"
    );
    let cancelled: TestOutcome = deadline.outcome(outcome(true, None));
    assert!(matches!(cancelled, TestOutcome::TimedOut), "a cancelled run should time out");
}

/// A VM that its abort cannot end, as when a thread of it blocks in the host, still lets the
/// teardown return once the grace period after the abort passes, so the runner can stop all tests.
#[tokio::test]
async fn stop_returns_when_an_aborted_vm_does_not_end() {
    let mut vm: JoinHandle<()> = tokio::spawn(::std::future::pending());
    let stopped: Result<bool, ::tokio::time::error::Elapsed> =
        timeout(EVENT_TIMEOUT, stop(&mut vm, || {}, || {}, SHORT_GRACE)).await;
    assert!(!stopped.expect("the teardown should return"), "the VM did not stop on request");
    assert!(!vm.is_finished(), "the abort should have left the VM running");
    vm.abort();
    assert!(vm.await.is_err_and(|error| error.is_cancelled()), "the VM should be cancelled");
}

/// Supervises a VM whose guest exits with status 0, but that does not shut down cleanly, as its I/O
/// handler or its workers end as given.
fn unclean_vm(io_handler: TaskEnd, workers: TaskEnd) -> SessionVm {
    SessionVm::supervise(async move { UncleanShutdown::check(Ok(0), io_handler, workers) })
}

/// A VM whose output may be incomplete fails the iteration, even if its guest exits with status 0,
/// but as any other failure does, since the VM stopped.
#[tokio::test]
async fn vm_whose_output_may_be_incomplete_fails_the_iteration() {
    let mut vm: SessionVm = unclean_vm(TaskEnd::Failed, TaskEnd::Clean);
    let run: Result<()> = wait_for_exit(&mut vm.exit).await;
    let stopped: bool = vm.stop(|| {}, || {}, GRACE).await;
    let error: ::anyhow::Error =
        outcome(stopped, Some(run)).expect_err("the iteration should fail");
    assert!(!error.is::<VmNotStopped>(), "the VM stopped ({error:#})");
    assert!(format!("{error:#}").contains("output may be incomplete"), "unexpected: {error:#}");
}

/// A VM that leaves a worker behind fails the iteration with `VmNotStopped`, whether it exits after
/// `SHUTDOWN`, or once the teardown of a cancelled run asks it to stop, so that the runner neither
/// runs other tests nor waits for its runtime.
#[tokio::test]
async fn vm_that_leaves_a_worker_behind_did_not_stop() {
    let mut vm: SessionVm = unclean_vm(TaskEnd::Clean, TaskEnd::Running);
    let run: Result<()> = wait_for_exit(&mut vm.exit).await;
    let exited: bool = vm.stop(|| {}, || {}, GRACE).await;
    let mut vm: SessionVm = unclean_vm(TaskEnd::Clean, TaskEnd::Running);
    let cancelled: bool = vm.stop(|| {}, || {}, GRACE).await;
    for (stopped, run) in [(exited, Some(run)), (cancelled, None)] {
        let error: ::anyhow::Error = outcome(stopped, run).expect_err("the iteration should fail");
        assert!(error.is::<VmNotStopped>(), "the runner should stop all tests ({error:#})");
    }
}
