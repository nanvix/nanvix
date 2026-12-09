// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;

#[test]
fn profiler_timer_guard_stops_and_joins_timer() {
    /// Bound on the wait of the timer thread, so that the test fails instead of hanging.
    const TIMEOUT: ::std::time::Duration = ::std::time::Duration::from_secs(10);
    /// Interval at which the timer thread checks whether it was asked to stop.
    const POLL_INTERVAL: ::std::time::Duration = ::std::time::Duration::from_millis(1);
    /// Time the timer thread takes to exit once it was asked to stop.
    const EXIT_DELAY: ::std::time::Duration = ::std::time::Duration::from_millis(100);

    let stop: Arc<AtomicBool> = Arc::new(AtomicBool::new(false));
    let exited: Arc<AtomicBool> = Arc::new(AtomicBool::new(false));
    let timer_stop: Arc<AtomicBool> = stop.clone();
    let timer_exited: Arc<AtomicBool> = exited.clone();
    let timer: std::thread::JoinHandle<()> = std::thread::spawn(move || {
        let deadline: ::std::time::Instant = ::std::time::Instant::now() + TIMEOUT;
        while !timer_stop.load(Ordering::Relaxed) && ::std::time::Instant::now() < deadline {
            std::thread::sleep(POLL_INTERVAL);
        }
        // Exit well after the stop request, so that only a join waits for the exit.
        std::thread::sleep(EXIT_DELAY);
        timer_exited.store(timer_stop.load(Ordering::Relaxed), Ordering::SeqCst);
    });

    drop(ProfilerTimerGuard {
        stop,
        thread: Some(timer),
    });

    assert!(exited.load(Ordering::SeqCst), "the guard did not stop and join the timer thread");
}

#[test]
fn shutdown_signal_sets_kvm_immediate_exit() {
    let mut immediate_exit: u8 = 7;
    let immediate_exit_ptr: *mut u8 = ::core::ptr::addr_of_mut!(immediate_exit);
    // SAFETY: `immediate_exit` remains live until after the guard is dropped.
    let guard: KvmImmediateExitGuard =
        unsafe { KvmImmediateExitGuard::register(immediate_exit_ptr) };

    assert_eq!(immediate_exit, 0);
    SHUTDOWN.with(|shutdown| shutdown.store(false, Ordering::SeqCst));

    vcpu_thread_signal_handler(INTERRUPT_SIGNAL);

    assert!(SHUTDOWN.with(|shutdown| shutdown.load(Ordering::SeqCst)));
    assert_eq!(immediate_exit, 1);

    drop(guard);
    assert!(KVM_IMMEDIATE_EXIT.with(|slot| slot.get().is_null()));
    SHUTDOWN.with(|shutdown| shutdown.store(false, Ordering::SeqCst));
}
