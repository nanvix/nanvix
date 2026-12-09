// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

#![allow(clippy::panic)]

use super::*;
use ::std::{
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
    runtime::{
        Builder,
        Runtime,
    },
    sync::Mutex,
    task::JoinError,
    time::timeout,
};

/// Maximum time to wait for a vCPU thread to start or stop.
const TIMEOUT: Duration = Duration::from_secs(10);

/// Interval at which a test vCPU checks whether it was asked to stop.
const POLL_INTERVAL: Duration = Duration::from_millis(1);

/// Builds the runtime from which the tests spawn vCPU threads.
fn test_runtime() -> Runtime {
    Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("failed to build the runtime")
}

#[test]
fn vcpu_runs_within_runtime_and_reports_its_exit_status() {
    let runtime: Runtime = test_runtime();
    let stop_requested: Arc<AtomicBool> = Arc::new(AtomicBool::new(false));
    let shutdown_requested: Arc<AtomicBool> = stop_requested.clone();
    let exit_status: u16 = runtime
        .block_on(async move {
            let state: Arc<Mutex<u16>> = Arc::new(Mutex::new(7));
            // Like the run loops of the VMM, this one waits for asynchronous operations, which
            // requires the thread to enter the runtime.
            let vcpu: VcpuThread = VcpuThread::spawn(
                move || {
                    let exit_status: u16 = *state.blocking_lock();
                    Ok(Handle::current().block_on(async move { exit_status }))
                },
                move || shutdown_requested.store(true, Ordering::SeqCst),
            )
            .expect("failed to spawn the vCPU thread");
            vcpu.wait().await
        })
        .expect("the vCPU failed");
    assert_eq!(exit_status, 7);
    assert!(!stop_requested.load(Ordering::SeqCst), "a vCPU that exited was asked to stop");
}

#[test]
fn vcpu_panic_is_reported_as_an_error() {
    let runtime: Runtime = test_runtime();
    let exit_status: Result<u16> = runtime.block_on(async {
        VcpuThread::spawn(|| -> Result<u16> { panic!("vCPU failure") }, || {})
            .expect("failed to spawn the vCPU thread")
            .wait()
            .await
    });
    let error: ::anyhow::Error = exit_status.expect_err("the panic was not reported");
    assert!(error.to_string().contains("vCPU failure"), "unexpected error: {error}");
}

#[test]
fn aborting_the_supervisor_asks_a_running_vcpu_to_stop() {
    let runtime: Runtime = test_runtime();
    runtime.block_on(async {
        let stop: Arc<AtomicBool> = Arc::new(AtomicBool::new(false));
        let vcpu_stop: Arc<AtomicBool> = stop.clone();
        let (started_tx, started_rx): (oneshot::Sender<()>, oneshot::Receiver<()>) =
            oneshot::channel();
        let (stopped_tx, stopped_rx): (oneshot::Sender<()>, oneshot::Receiver<()>) =
            oneshot::channel();
        let vcpu: VcpuThread = VcpuThread::spawn(
            move || {
                started_tx
                    .send(())
                    .expect("failed to report that the vCPU started");
                while !vcpu_stop.load(Ordering::SeqCst) {
                    thread::sleep(POLL_INTERVAL);
                }
                stopped_tx
                    .send(())
                    .expect("failed to report that the vCPU stopped");
                Ok(0)
            },
            move || stop.store(true, Ordering::SeqCst),
        )
        .expect("failed to spawn the vCPU thread");

        // The supervisor stands for the task that runs a virtual machine and waits for its vCPU.
        let supervisor: ::tokio::task::JoinHandle<Result<u16>> = ::tokio::spawn(vcpu.wait());
        timeout(TIMEOUT, started_rx)
            .await
            .expect("the vCPU did not start")
            .expect("the vCPU thread exited before it started");

        supervisor.abort();
        let aborted: JoinError = supervisor
            .await
            .expect_err("the supervisor exited before it was aborted");
        assert!(aborted.is_cancelled(), "the supervisor failed: {aborted}");

        timeout(TIMEOUT, stopped_rx)
            .await
            .expect("the vCPU was not asked to stop")
            .expect("the vCPU thread exited before it stopped");
    });
}
