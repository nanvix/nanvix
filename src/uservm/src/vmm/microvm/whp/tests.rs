// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use ::std::sync::{
    Weak,
    atomic::AtomicUsize,
};
use ::windows::Win32::System::Hypervisor::{
    WHV_CAPABILITY,
    WHvCapabilityCodeHypervisorPresent,
    WHvGetCapability,
};

/// Size of the guest memory created by the tests (one lazy-mapping chunk).
const TEST_MEMORY_SIZE: usize = 2 * 1024 * 1024;

/// Maximum time to wait for a paused vCPU to observe a shutdown request.
const SHUTDOWN_TIMEOUT: ::std::time::Duration = ::std::time::Duration::from_secs(10);

/// Creates a WHP partition, or returns `None` (skipping the calling test) when the host does not
/// run a hypervisor.
fn create_test_partition() -> Option<Arc<WhpPartition>> {
    // SAFETY: `WHV_CAPABILITY` is a plain C union, for which all-zero bytes are valid.
    let mut capability: WHV_CAPABILITY = unsafe { ::std::mem::zeroed() };
    let size: u32 = u32::try_from(::std::mem::size_of::<WHV_CAPABILITY>())
        .expect("WHV_CAPABILITY size does not fit in u32");
    // SAFETY: `capability` is a writable buffer of `size` bytes, and `HypervisorPresent` is the
    // union member that `WHvCapabilityCodeHypervisorPresent` fills in.
    let present: bool = unsafe {
        WHvGetCapability(
            WHvCapabilityCodeHypervisorPresent,
            (&mut capability as *mut WHV_CAPABILITY).cast::<std::ffi::c_void>(),
            size,
            None,
        )
        .is_ok()
            && capability.HypervisorPresent.as_bool()
    };
    if !present {
        eprintln!("skipping: the Windows Hypervisor Platform is not available on this host");
        return None;
    }
    Some(Arc::new(WhpPartition::new().expect("failed to create WHP partition")))
}

#[test]
fn guest_memory_keeps_partition_alive() {
    let Some(partition) = create_test_partition() else {
        return;
    };
    let mut vmem: VirtualMemory =
        VirtualMemory::new(&partition, TEST_MEMORY_SIZE).expect("failed to create guest memory");
    let partition_ref: Weak<WhpPartition> = Arc::downgrade(&partition);

    // VM teardown may release the creator's reference before the guest memory, which still maps
    // GPA ranges through the partition and unmaps them when dropped.
    drop(partition);

    let mapped: bool = vmem
        .ensure_ram_mapped(0)
        .expect("failed to map guest RAM after the creator released the partition");
    assert!(mapped, "guest RAM at GPA 0 should have been mapped on demand");

    drop(vmem);
    assert!(
        partition_ref.upgrade().is_none(),
        "the partition should be deleted once its last user is dropped"
    );
}

#[test]
fn virtual_processor_keeps_partition_alive() {
    let Some(partition) = create_test_partition() else {
        return;
    };
    let vcpu: VirtualProcessor =
        VirtualProcessor::new(&partition, 0).expect("failed to create virtual processor");
    let partition_ref: Weak<WhpPartition> = Arc::downgrade(&partition);

    drop(partition);

    vcpu.get_rip()
        .expect("failed to read a vCPU register after the creator released the partition");

    drop(vcpu);
    assert!(
        partition_ref.upgrade().is_none(),
        "the partition should be deleted once its last user is dropped"
    );
}

#[test]
fn run_pending_guard_tracks_vcpu_entry() {
    let run_state: RunState = RunState::new();
    {
        let _guard: RunPendingGuard<'_> = RunPendingGuard::new(&run_state);
        assert!(run_state.is_pending());
    }
    assert!(!run_state.is_pending());
}

#[test]
fn cancellation_is_skipped_outside_vcpu_entry() {
    let run_state: RunState = RunState::new();
    let mut attempts: usize = 0;

    let cancelled: bool = run_state.cancel_if_pending(|| attempts += 1);

    assert!(!cancelled);
    assert_eq!(attempts, 0);
}

#[test]
fn cancellation_runs_under_cancel_gate() {
    // The crash fixed here came from cancellation overlapping snapshot/teardown. This locks in
    // the invariant that prevents it: the cancel closure runs while `cancel_gate` is held, so
    // it is mutually exclusive with `finish_run`. A cross-thread `try_lock` on the held gate
    // must fail for the whole closure.
    let run_state: Arc<RunState> = Arc::new(RunState::new());
    run_state.begin_run();

    let mut gate_held_during_cancel: bool = false;
    run_state.cancel_if_pending(|| {
        let probe: Arc<RunState> = run_state.clone();
        gate_held_during_cancel = std::thread::spawn(move || probe.cancel_gate.try_lock().is_err())
            .join()
            .expect("prober thread panicked");
    });

    assert!(gate_held_during_cancel, "cancel closure must run while holding cancel_gate");
}

#[test]
fn cancellation_retries_until_run_finishes() {
    let run_state: Arc<RunState> = Arc::new(RunState::new());
    let attempts: Arc<AtomicUsize> = Arc::new(AtomicUsize::new(0));
    let guard: RunPendingGuard<'_> = RunPendingGuard::new(run_state.as_ref());

    let worker_state: Arc<RunState> = run_state.clone();
    let worker_attempts: Arc<AtomicUsize> = attempts.clone();
    let worker: std::thread::JoinHandle<()> = std::thread::spawn(move || {
        cancel_while_run_pending(worker_state.as_ref(), || {
            worker_attempts.fetch_add(1, Ordering::SeqCst);
        });
    });

    while attempts.load(Ordering::SeqCst) < 2 {
        std::thread::yield_now();
    }

    // Ends the run through `cancel_gate`, exactly as the VMM loop does.
    drop(guard);
    worker.join().expect("cancel worker panicked");

    assert!(attempts.load(Ordering::SeqCst) >= 2);
    assert!(!run_state.is_pending());
}

/// Builds the arguments of a VMM that is to be restored from a snapshot, so that it loads no file.
fn snapshot_vmm_args(
    control_rx: Receiver<VcpuControlCommand>,
    control_tx: Sender<VcpuControlResponse>,
) -> MicroVmArgs {
    MicroVmArgs {
        control_rx,
        control_tx,
        kernel_filename: String::new(),
        initrd_filename: None,
        initrd_args: None,
        kernel_args: None,
        ramfs_filename: None,
        input: Box::new(
            |_: &Arc<Mutex<Guest>>, _: &Arc<Mutex<VirtualMemory>>, _: u32, _: usize| Ok(()),
        ),
        output: Box::new(|_: &Arc<Mutex<VirtualMemory>>, _: &::sys::ipc::VmBusMessage| Ok(())),
        stderr: Box::new(::std::io::sink()),
        restoring_from_snapshot: true,
        ikc_pending: Arc::new(AtomicBool::new(false)),
        shutdown: ShutdownRequest::default(),
        host_io: None,
        #[cfg(feature = "gdb")]
        gdb_port: None,
        #[cfg(feature = "profile-time")]
        perf_timings: PerfTimings::new(),
    }
}

#[test]
fn shutdown_request_ends_pause() {
    if create_test_partition().is_none() {
        return;
    }
    let runtime: ::tokio::runtime::Runtime = ::tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("failed to build the runtime");
    runtime.block_on(async {
        // Like the orchestrator of an aborted VM, keep the command sender, but send no command.
        let (_command_tx, command_rx): (Sender<VcpuControlCommand>, Receiver<VcpuControlCommand>) =
            ::tokio::sync::mpsc::channel(1);
        let (response_tx, mut response_rx): (
            Sender<VcpuControlResponse>,
            Receiver<VcpuControlResponse>,
        ) = ::tokio::sync::mpsc::channel(1);
        let mut vmm: Vmm =
            Vmm::new(snapshot_vmm_args(command_rx, response_tx)).expect("failed to create the VMM");
        let requester: Vmm = vmm.clone();

        let (paused, ()) =
            ::tokio::join!(::tokio::time::timeout(SHUTDOWN_TIMEOUT, vmm.handle_pause()), async {
                let response: Option<VcpuControlResponse> = response_rx.recv().await;
                assert_eq!(response, Some(VcpuControlResponse::Paused), "the vCPU did not pause");
                requester.request_shutdown();
            });
        paused
            .expect("the paused vCPU did not observe the shutdown request")
            .expect("failed to pause the vCPU");
    });
}
