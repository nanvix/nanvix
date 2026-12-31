// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use crate::deadline::{
    TestDeadline,
    TestOutcome,
};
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
