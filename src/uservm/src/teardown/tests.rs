// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use ::anyhow::anyhow;
use ::std::sync::mpsc;
use ::tokio::sync::oneshot;

/// Time that the tests give a worker to end by itself, short enough to keep them fast.
const SHORT_GRACE: Duration = Duration::from_millis(50);

/// Spawns a task that blocks its thread until the returned sender is dropped, as a call to the host
/// does, beyond the reach of an abort, and then returns `output`. Returns once the task runs, which
/// takes a thread of the runtime.
pub(crate) async fn blocked_task<T: Send + 'static>(
    output: T,
) -> (JoinHandle<T>, mpsc::Sender<()>) {
    let (release, released): (mpsc::Sender<()>, mpsc::Receiver<()>) = mpsc::channel();
    let (blocking, blocked): (oneshot::Sender<()>, oneshot::Receiver<()>) = oneshot::channel();
    let task: JoinHandle<T> = tokio::spawn(async move {
        let _ = blocking.send(());
        let _ = released.recv();
        output
    });
    blocked.await.expect("the task should start");
    (task, release)
}

/// Returns the report of a VM that did not shut down cleanly.
fn report(result: Result<u16>) -> UncleanShutdown {
    result
        .expect_err("the result of the guest should not hide an unclean shutdown")
        .downcast()
        .expect("the error should report the unclean shutdown")
}

/// Workers that end by themselves leave the exit status of the guest as it is, even if the
/// orchestrator returns an error.
#[tokio::test]
async fn workers_that_end_by_themselves_keep_the_exit_status() {
    let orchestrator: JoinHandle<Result<()>> = tokio::spawn(async { Err(anyhow!("failure")) });
    let memory_thread: JoinHandle<()> = tokio::spawn(async {});
    let result: Result<u16> = join_workers(Ok(7), orchestrator, memory_thread, SHORT_GRACE).await;
    assert_eq!(result.expect("the VM shut down cleanly"), 7);
}

/// A worker that blocks in a call to the host past the grace period is left behind and reported,
/// whichever it is, and the caller still gets how the guest ended.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn worker_that_blocks_in_the_host_may_still_run() {
    let (orchestrator, release): (JoinHandle<Result<()>>, mpsc::Sender<()>) =
        blocked_task(Ok(())).await;
    let memory_thread: JoinHandle<()> = tokio::spawn(async {});
    let result: Result<u16> = join_workers(Ok(7), orchestrator, memory_thread, SHORT_GRACE).await;
    drop(release);
    let unclean: UncleanShutdown = report(result);
    assert!(unclean.task_running(), "the orchestrator still blocked: {unclean}");
    assert!(!unclean.output_incomplete(), "the output does not depend on it: {unclean}");
    let status: Result<u16> = UncleanShutdown::tolerate(Err(unclean.into()));
    assert_eq!(status.expect("the guest exited"), 7);

    let (memory_thread, release): (JoinHandle<()>, mpsc::Sender<()>) = blocked_task(()).await;
    let orchestrator: JoinHandle<Result<()>> = tokio::spawn(async { Ok(()) });
    let failure: Result<u16> = Err(anyhow!("vCPU failure"));
    let result: Result<u16> = join_workers(failure, orchestrator, memory_thread, SHORT_GRACE).await;
    drop(release);
    let unclean: UncleanShutdown = report(result);
    assert!(unclean.task_running(), "the memory thread still blocked: {unclean}");
    let status: Result<u16> = UncleanShutdown::tolerate(Err(unclean.into()));
    assert_eq!(status.expect_err("the VM failed").to_string(), "vCPU failure");
}

/// A worker that fails, or that waits for something that never comes, is reported too, but not as
/// still running, as it ended.
#[tokio::test]
#[allow(clippy::panic)]
async fn worker_that_ends_once_aborted_is_not_running() {
    let orchestrator: JoinHandle<Result<()>> = tokio::spawn(::std::future::pending());
    let memory_thread: JoinHandle<()> = tokio::spawn(async {});
    let aborted: Result<u16> = join_workers(Ok(7), orchestrator, memory_thread, SHORT_GRACE).await;

    let orchestrator: JoinHandle<Result<()>> = tokio::spawn(async { Ok(()) });
    let memory_thread: JoinHandle<()> = tokio::spawn(async { panic!("worker failure") });
    let failed: Result<u16> = join_workers(Ok(7), orchestrator, memory_thread, SHORT_GRACE).await;

    for result in [aborted, failed] {
        let unclean: UncleanShutdown = report(result);
        assert!(!unclean.task_running(), "the worker ended: {unclean}");
        assert!(!unclean.output_incomplete(), "the output does not depend on it: {unclean}");
    }
}
