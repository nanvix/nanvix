// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    debug,
    event,
    io,
    ipc,
    kcall::{
        handler::{
            deliver_pending_signals,
            ikc_messages_written,
            poll_ikc_messages,
        },
        KcallResult,
    },
    pm::{
        self,
        ClockSource,
        InterruptReason,
        KcallRestart,
        ProcessManager,
        SleepError,
    },
};
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    ipc::RecvArgs,
    number::KcallNumber,
    pm::{
        ProcessIdentifier,
        ThreadIdentifier,
    },
    time::SystemTime,
    ExitStatus,
};

//==================================================================================================
// Constants
//==================================================================================================

/// Maximum time that the `snapshot()` kernel call waits for the host I/O of the guest to settle,
/// while the VMM reports the snapshot busy. The replies in transit to the guest, which the kernel
/// receives once the caller sleeps, settle within a few milliseconds.
#[cfg(feature = "microvm")]
const SNAPSHOT_RETRY_TIMEOUT: ::core::time::Duration = ::core::time::Duration::from_secs(1);

/// Time that the `snapshot()` kernel call sleeps before it requests a snapshot that the VMM
/// reported busy again, so that the other threads run, and the kernel receives the replies in
/// transit to the guest.
#[cfg(feature = "microvm")]
const SNAPSHOT_RETRY_INTERVAL: ::core::time::Duration = ::core::time::Duration::from_millis(5);

//==================================================================================================
//  Standalone Functions
//==================================================================================================

///
/// # Description
///
/// High-level kernel call dispatcher.
///
/// # Parameters
///
/// - `arg0`: First kernel call argument.
/// - `arg1`: Second kernel call argument.
/// - `arg2`: Third kernel call argument.
/// - `arg3`: Fourth kernel call argument.
/// - `arg4`: Fifth kernel call argument.
/// - `number`: Number of the kernel call.
///
#[unsafe(no_mangle)]
pub extern "C" fn do_kcall(number: u32, arg0: u32, arg1: u32, arg2: u32, arg3: u32) -> i64 {
    let pid: ProcessIdentifier = unsafe { ProcessManager::get() }.get_pid();
    let tid: ThreadIdentifier = unsafe { ProcessManager::get() }.get_tid();
    let args: [u32; 4] = [arg0, arg1, arg2, arg3];
    // Record of this call, which a caught signal that interrupts it restarts with `SA_RESTART`.
    let call: KcallRestart = KcallRestart::new(number, args, None);

    // A timed push or pull, or a snapshot, that restarts a call that a caught signal interrupted
    // keeps the deadline of that call, which `sigreturn()` armed for this kernel call. Any other
    // call discards it.
    // SAFETY: the process manager is initialized and access to it is synchronized.
    let restart_deadline: Option<SystemTime> =
        unsafe { ProcessManager::get_mut() }.take_running_thread_restart_deadline(number, args);

    let kcall: KcallNumber = KcallNumber::from(number);
    // Number of messages that the kernel wrote to the host before this kernel call.
    let messages_written: usize = ikc_messages_written();

    let result: KcallResult = match kcall {
        // Handle `getpid()` locally.
        KcallNumber::GetPid => KcallResult::Success(<i64>::from(pid).into()),
        // Handle `getppid()` locally.
        KcallNumber::GetPpid => {
            let ppid: ProcessIdentifier = unsafe { ProcessManager::get() }.get_ppid();
            KcallResult::Success(<i64>::from(ppid).into())
        },
        // Handle `gettid()` locally.
        KcallNumber::GetTid => KcallResult::Success(<i64>::from(tid).into()),
        KcallNumber::Exit => {
            // SAFETY: the calling process is not the kernel.
            let e: Error = unsafe { ProcessManager::exit(ExitStatus::from(arg0)).unwrap_err() };
            KcallResult::Error(e.code.into())
        },
        // SAFETY: The calling thread is not the kernel and no resources are held. Furthermore,
        // the process manager and the virtual memory manager are initialized and access to them
        // is synchronized.
        KcallNumber::JoinThread => match unsafe { pm::join_thread(pid, arg0, arg1) } {
            Ok(status) => KcallResult::Success(Into::<u32>::into(status).into()),
            Err(sleep_error) => handle_sleep_error(sleep_error, call),
        },
        KcallNumber::ExitThread => {
            // SAFETY: the calling process is not the kernel and it does not hold a mutable
            // reference to the inner state of the process manager.
            let e: Error = unsafe { ProcessManager::exit_thread(arg0.into()).unwrap_err() };
            KcallResult::Error(e.code.into())
        },
        // Handle `capctl()` locally.
        KcallNumber::CapCtl => pm::capctl(pid, arg0, arg1),
        // Handle `terminate()` locally.
        KcallNumber::Terminate => pm::terminate(pid, arg0),
        // Handle `evctrl()` locally.
        KcallNumber::EventCtrl => event::evctrl(pid, arg0, arg1),
        // Handle `set_thread_data_area()` locally.
        KcallNumber::SetThreadDataArea => pm::set_thread_data_area(pid, tid, arg0),
        // Handle `get_thread_data_area()` locally.
        KcallNumber::GetThreadDataArea => pm::get_thread_data_area(pid, tid),
        // Handle `mmio_free()` locally.
        KcallNumber::FreeMmio => io::mmio_free(pid, arg0, arg1),
        // Handle `mmio_alloc()` locally.
        KcallNumber::AllocMmio => io::mmio_alloc(pid, arg0, arg1),
        // Handle `mmio_info()` locally.
        KcallNumber::MmioInfo => io::mmio_info(pid, arg0, arg1, arg2),
        // Handle `pmio_free()` locally.
        KcallNumber::FreePmio => io::pmio_free(pid, arg0),
        // Handle `pmio_alloc()` locally.
        KcallNumber::AllocPmio => io::pmio_alloc(pid, arg0, arg1),
        // Handle `pmio_read()` locally.
        KcallNumber::ReadPmio => io::pmio_read(pid, arg0, arg1),
        // Handle `pmio_write()` locally.
        KcallNumber::WritePmio => io::pmio_write(pid, arg0, arg1, arg2),
        // Handle `gettime()` locally.
        KcallNumber::GetTime => pm::gettime(pid, arg0, ClockSource::Realtime),
        KcallNumber::GetMonotonicTime => pm::gettime(pid, arg0, ClockSource::Monotonic),
        KcallNumber::GetProcessCpuTime => pm::gettime(pid, arg0, ClockSource::ProcessCpuTime),
        KcallNumber::GetThreadCpuTime => pm::gettime(pid, arg0, ClockSource::ThreadCpuTime),
        KcallNumber::GetChildrenCpuTime => pm::gettime(pid, arg0, ClockSource::ChildrenCpuTime),
        // Handle `add_children_cputime()` locally.
        KcallNumber::AddChildrenCpuTime => pm::add_children_cputime(pid, arg0, arg1, arg2),
        // Handle `getentropy()` locally.
        KcallNumber::GetEntropy => pm::getentropy(pid, arg0, arg1),
        // Handle `debug()` locally.
        KcallNumber::Debug => debug::debug(pid, arg0, arg1),
        // Handle `mmap()` locally.
        KcallNumber::MemoryMap => pm::mmap(pid, arg0, arg1, arg2, arg3),
        // Handle `munmap()` locally.
        KcallNumber::MemoryUnmap => pm::munmap(pid, arg0, arg1),
        // Handle `munmap_range()` locally.
        KcallNumber::MemoryUnmapRange => pm::munmap_range(pid, arg0, arg1, arg2),
        // Handle `mctrl()` locally.
        KcallNumber::MemoryCtrl => pm::mctrl(pid, arg0, arg1, arg2),
        // Handle `mcopy()` locally.
        KcallNumber::MemoryCopy => pm::mcopy(pid, arg0, arg1, arg2, arg3),
        // Handle the memory-object kernel calls locally.
        KcallNumber::MemoryObjectCreate => pm::memory_object_create(pid),
        KcallNumber::MemoryObjectResize => pm::memory_object_resize(pid, arg0, arg1),
        KcallNumber::MemoryObjectGrant => pm::memory_object_grant(pid, arg0, arg1, arg2),
        KcallNumber::MemoryObjectMap => pm::memory_object_map(pid, arg0),
        KcallNumber::MemoryObjectDestroy => pm::memory_object_destroy(pid, arg0),
        // Handle `create_thread()` locally.
        KcallNumber::CreateThread => pm::create_thread(pid, arg0),
        // Handle `detach_thread()` locally.
        KcallNumber::DetachThread => pm::detach_thread(pid, arg0),
        // Handle `duplicate()` locally.
        KcallNumber::Duplicate => pm::duplicate(pid, arg0),
        // Handle `execv()` locally. On success the calling process's image is replaced and this
        // never returns; only a failure surfaces here as an error result.
        KcallNumber::Execv => pm::execv(pid, arg0),
        // Handle `send()` locally.
        KcallNumber::Send => ipc::send(pid, tid, arg0),
        // SAFETY: The calling thread is not the kernel and no resources are held.
        KcallNumber::Recv => match unsafe { ipc::recv(tid, pid, arg0 as usize) } {
            Ok(()) => KcallResult::ok(),
            Err(sleep_error) => handle_sleep_error(sleep_error, call),
        },
        // SAFETY: The calling thread is not the kernel and no resources are held.
        KcallNumber::RecvRestoringSignals => match unsafe {
            ipc::recv_restoring_signals(
                tid,
                pid,
                arg0 as usize,
                u64::from(arg1) | (u64::from(arg2) << 32),
            )
        } {
            Ok(()) => KcallResult::ok(),
            Err(sleep_error) => handle_sleep_error(sleep_error, call),
        },
        KcallNumber::RecvGuarded => {
            // SAFETY: The calling thread is not the kernel and no resources are held.
            let args: Result<RecvArgs, Error> = unsafe { ipc::read_recv_args(pid, arg0) };
            match args.and_then(|args| Ok((args, args.reports_restart()?))) {
                // SAFETY: The calling thread is not the kernel and no resources are held.
                Ok((args, reports)) => match unsafe { ipc::recv_guarded(tid, pid, &args) } {
                    Ok(ipc::GuardedReceive::Received) => KcallResult::ok(),
                    // The caller set a response aside for the request that it waits for, which it
                    // takes instead of waiting.
                    Ok(ipc::GuardedReceive::Guarded) => {
                        KcallResult::Error(ErrorCode::TryAgain.into())
                    },
                    // A receive that reports restarts leaves it to its caller to wait again.
                    Err(sleep_error) => {
                        handle_sleep_error(sleep_error, KcallRestart { reports, ..call })
                    },
                },
                Err(error) => handle_sleep_error(SleepError::Generic(error), call),
            }
        },
        // SAFETY: The calling thread is not the kernel and no resources are held.
        KcallNumber::Push => {
            let mut deadline: Option<SystemTime> = restart_deadline;
            match ipc::push(pid, tid, arg0, &mut deadline) {
                Ok(()) => KcallResult::ok(),
                Err(sleep_error) => {
                    handle_sleep_error(sleep_error, KcallRestart { deadline, ..call })
                },
            }
        },
        // SAFETY: The calling thread is not the kernel and no resources are held.
        KcallNumber::Pull => {
            let mut deadline: Option<SystemTime> = restart_deadline;
            match ipc::pull(pid, tid, arg0, &mut deadline) {
                Ok(bytes_transferred) => match u32::try_from(bytes_transferred) {
                    Ok(bytes_u32) => KcallResult::Success(bytes_u32.into()),
                    Err(_) => KcallResult::Error(ErrorCode::InvalidArgument.into()),
                },
                Err(sleep_error) => {
                    handle_sleep_error(sleep_error, KcallRestart { deadline, ..call })
                },
            }
        },
        // SAFETY: The calling thread does not hold a reference to the process manager.
        KcallNumber::Resume => unsafe { event::resume(arg0 as usize) },
        // SAFETY: The calling thread is not the kernel, no resources are held, and the calling process does not hold a reference to the process manager.
        KcallNumber::MutexLock => {
            match unsafe { pm::lock_mutex(pid, tid, arg0 as usize, arg1 as usize, arg2 as usize) } {
                Ok(()) => KcallResult::ok(),
                Err(sleep_error) => handle_sleep_error(sleep_error, call),
            }
        },
        // SAFETY: The calling thread does not hold a reference to the process manager.
        KcallNumber::MutexUnlock => match unsafe { pm::unlock_mutex(pid, tid, arg0 as usize) } {
            Ok(()) => KcallResult::ok(),
            Err(e) => KcallResult::Error(e.code.into()),
        },
        // SAFETY: The calling thread is not the kernel, no resources are held, and the calling process does not hold a reference to the process manager.
        KcallNumber::CondWait => {
            match unsafe {
                pm::wait_cond(pid, tid, arg0 as usize, arg1 as usize, arg2 as usize, arg3 as usize)
            } {
                Ok(()) => KcallResult::ok(),
                Err(sleep_error) => handle_sleep_error(sleep_error, call),
            }
        },
        // SAFETY: The calling thread is not the kernel, no resources are held, and the calling process does not hold a reference to the process manager.
        KcallNumber::CondSignal => {
            match unsafe { pm::signal_cond(pid, tid, arg0 as usize, arg1 != 0) } {
                Ok(awakened) => KcallResult::Success(awakened.into()),
                Err(e) => KcallResult::Error(e.code.into()),
            }
        },
        // SAFETY: The calling thread does not hold any resources.
        KcallNumber::SchedulerYield => match unsafe { ProcessManager::giveup() } {
            Ok(()) => KcallResult::ok(),
            Err(e) => KcallResult::Error(e.code.into()),
        },
        // SAFETY: The calling thread does not hold any resources.
        KcallNumber::Sleep => {
            match unsafe { pm::sleep(pid, arg0 as usize, arg1 as usize, arg2 as usize) } {
                Ok(()) => KcallResult::ok(),
                // As on Linux, a caught signal ends a sleep for good, even if its handler was
                // installed with `SA_RESTART`: no restart is recorded, so the sleep fails with
                // `EINTR` once the handler returns.
                Err(SleepError::Interrupted(InterruptReason::Signaled)) => {
                    KcallResult::Error(ErrorCode::Interrupted.into())
                },
                Err(sleep_error) => handle_sleep_error(sleep_error, call),
            }
        },

        // Handle `snapshot()` locally (microvm platform only).
        // The snapshot capability must have been enabled via the `snapshot` kernel option
        // and is consumed on the first successful request; subsequent attempts are refused.
        #[cfg(feature = "microvm")]
        KcallNumber::Snapshot => snapshot(pid, tid, call, restart_deadline),
        // Snapshot is not supported on non-microvm platforms.
        #[cfg(not(feature = "microvm"))]
        KcallNumber::Snapshot => KcallResult::Error(ErrorCode::OperationNotSupported.into()),

        // Signal subsystem kernel calls. `sigaction()` manages per-process dispositions,
        // `sigprocmask()` manages the calling thread's blocked mask, and `kill()` posts a signal
        // to a target process. `kill_thread()` restricts delivery to a thread in the caller.
        KcallNumber::Sigaction => pm::sigaction(pid, arg0, arg1, arg2),
        KcallNumber::Sigprocmask => pm::sigprocmask(pid, tid, arg0, arg1, arg2),
        KcallNumber::Kill => pm::kill(pid, arg0, arg1),
        KcallNumber::KillThread => pm::kill_thread(arg0, arg1),
        KcallNumber::Sigqueue => pm::sigqueue(pid, arg0),
        KcallNumber::Sigreturn => pm::sigreturn(),
        KcallNumber::Sigpending => pm::sigpending(pid, tid, arg0),
        KcallNumber::Sigsuspend => pm::sigsuspend(pid, tid, arg0),
        // SAFETY: The calling thread is not the kernel, no resources are held, and the calling
        // process does not hold a reference to the process manager.
        KcallNumber::Sigtimedwait => {
            match unsafe { pm::sigtimedwait(pid, tid, arg0, arg1, arg2, arg3) } {
                Ok(signum) => KcallResult::Success(signum.into()),
                // As on Linux, a caught signal ends the wait for good, even with `SA_RESTART`.
                Err(SleepError::Interrupted(InterruptReason::Signaled)) => {
                    KcallResult::Error(ErrorCode::Interrupted.into())
                },
                Err(SleepError::Interrupted(InterruptReason::TimedOut)) => {
                    KcallResult::Error(ErrorCode::TryAgain.into())
                },
                Err(sleep_error) => handle_sleep_error(sleep_error, call),
            }
        },
        KcallNumber::SigRestorer => pm::sig_restorer(pid, arg0),
        KcallNumber::Alarm => pm::alarm(pid, arg0),
        KcallNumber::Sigcheckpoint => pm::sigcheckpoint(pid, tid, arg0, arg1),

        // Per-process timer kernel calls.
        KcallNumber::TimerCreate => pm::timer_create(pid, arg0, arg1),
        KcallNumber::TimerSettime => pm::timer_settime(pid, arg0, arg1, arg2, arg3),
        KcallNumber::TimerGettime => pm::timer_gettime(pid, arg0, arg1),
        KcallNumber::TimerDelete => pm::timer_delete(pid, arg0),
        KcallNumber::TimerGetoverrun => pm::timer_getoverrun(pid, arg0),
        // SAFETY: The calling thread is not the kernel, no resources are held, and the calling
        // process does not hold a reference to the process manager.
        KcallNumber::TimerWait => match unsafe { pm::timer_wait(pid, tid, arg0, arg1) } {
            Ok(timer_id) => KcallResult::Success(timer_id.into()),
            Err(sleep_error) => handle_sleep_error(sleep_error, call),
        },

        // Unknown kernel call.
        _ => {
            error!("invalid kernel call (number={})", number);
            KcallResult::Error(ErrorCode::InvalidSysCall.into())
        },
    };

    // Poll for inter-kernel communication messages after handling the kernel call. Polling after
    // (rather than before) ensures that any outbound messages produced by the current kernel call
    // are already enqueued, so the poll can immediately dispatch replies and follow-up messages
    // without waiting for the next scheduling opportunity. The cheap kernel calls that cannot write
    // a message to the host skip the poll (see `polls_ikc_messages()`): the messages that arrive
    // meanwhile wait for the next poll, by a later kernel call or by the kernel loop. A kernel call
    // that wrote a message polls in any case, even if its classification is wrong.
    if polls_ikc_messages(kcall) || ikc_messages_written() != messages_written {
        poll_ikc_messages();
    }

    // Asynchronous signal-delivery checkpoint. At this return-to-user boundary, redirect the
    // calling thread through a pending caught signal's handler. `sigreturn()` restores the saved
    // accumulator verbatim, so passing the kernel-call result through preserves it across the
    // handler when a frame is built.
    let result: i64 = result.into();
    deliver_pending_signals(result);

    result
}

///
/// # Description
///
/// Tells whether the kernel-call dispatcher polls for inter-kernel communication messages after a
/// kernel call.
///
/// Only the kernel calls that read the identity, the clocks, the thread data area, or the signals
/// of the caller, or that change the thread data area or the signal mask of the calling thread,
/// skip the poll. They neither block nor act on any other thread or process, so they cannot write a
/// message to the host, and they are cheap enough for the poll to weigh on them.
///
/// All other kernel calls poll. Those that may write a message to the host, directly or indirectly,
/// must, so that the reply of the host is dispatched at once: `send()` writes inter-kernel
/// communication messages, `push()` and `pull()` write bulk transfers, and the termination of a
/// thread or of a process, which `exit()`, `exit_thread()`, `terminate()`, `kill()` and
/// `kill_thread()` may cause, cancels its pending bulk pulls. For the others, the poll costs little
/// next to their own work, and after a receive it may queue the next message before the caller asks
/// for it.
///
/// # Parameters
///
/// - `kcall`: Kernel call.
///
/// # Returns
///
/// `true` if the dispatcher polls after the kernel call, `false` otherwise.
///
const fn polls_ikc_messages(kcall: KcallNumber) -> bool {
    // Every kernel call is listed, so that a new one must be classified.
    match kcall {
        KcallNumber::GetPid
        | KcallNumber::GetPpid
        | KcallNumber::GetTid
        | KcallNumber::GetTime
        | KcallNumber::GetMonotonicTime
        | KcallNumber::GetProcessCpuTime
        | KcallNumber::GetThreadCpuTime
        | KcallNumber::GetChildrenCpuTime
        | KcallNumber::GetThreadDataArea
        | KcallNumber::SetThreadDataArea
        | KcallNumber::Sigprocmask
        | KcallNumber::Sigpending
        | KcallNumber::Sigcheckpoint => false,
        KcallNumber::Debug
        | KcallNumber::Exit
        | KcallNumber::CapCtl
        | KcallNumber::Resume
        | KcallNumber::Terminate
        | KcallNumber::EventCtrl
        | KcallNumber::Send
        | KcallNumber::Recv
        | KcallNumber::MemoryMap
        | KcallNumber::MemoryUnmap
        | KcallNumber::MemoryUnmapRange
        | KcallNumber::MemoryCtrl
        | KcallNumber::MemoryCopy
        | KcallNumber::MemoryObjectCreate
        | KcallNumber::MemoryObjectResize
        | KcallNumber::MemoryObjectGrant
        | KcallNumber::MemoryObjectMap
        | KcallNumber::MemoryObjectDestroy
        | KcallNumber::AllocMmio
        | KcallNumber::FreeMmio
        | KcallNumber::MmioInfo
        | KcallNumber::AllocPmio
        | KcallNumber::FreePmio
        | KcallNumber::ReadPmio
        | KcallNumber::WritePmio
        | KcallNumber::SchedulerYield
        | KcallNumber::CreateThread
        | KcallNumber::ExitThread
        | KcallNumber::JoinThread
        | KcallNumber::MutexLock
        | KcallNumber::MutexUnlock
        | KcallNumber::CondSignal
        | KcallNumber::CondWait
        | KcallNumber::Sleep
        | KcallNumber::Push
        | KcallNumber::Pull
        | KcallNumber::Snapshot
        | KcallNumber::DetachThread
        | KcallNumber::Duplicate
        | KcallNumber::Execv
        | KcallNumber::Sigaction
        | KcallNumber::Kill
        | KcallNumber::Sigqueue
        | KcallNumber::Sigreturn
        | KcallNumber::Sigsuspend
        | KcallNumber::Sigtimedwait
        | KcallNumber::SigRestorer
        | KcallNumber::Alarm
        | KcallNumber::RecvRestoringSignals
        | KcallNumber::RecvGuarded
        | KcallNumber::KillThread
        | KcallNumber::AddChildrenCpuTime
        | KcallNumber::TimerCreate
        | KcallNumber::TimerSettime
        | KcallNumber::TimerGettime
        | KcallNumber::TimerDelete
        | KcallNumber::TimerGetoverrun
        | KcallNumber::TimerWait
        | KcallNumber::GetEntropy
        | KcallNumber::Invalid => true,
    }
}

fn handle_sleep_error(sleep_error: SleepError, restart: KcallRestart) -> KcallResult {
    match sleep_error {
        SleepError::Generic(generic_error) => {
            error!("failed to sleep: {:?}", generic_error);
            KcallResult::Error(generic_error.code.into())
        },
        SleepError::Interrupted(reason) => match reason {
            InterruptReason::Killed => {
                // SAFETY: the calling process is not the kernel.
                let error: Error =
                    unsafe { ProcessManager::exit(ErrorCode::Interrupted.into()).unwrap_err() };
                panic!("failed to exit() (error={:?})", error);
            },
            InterruptReason::TimedOut => {
                // Callers set deadlines on purpose, so a wait that reaches one did not fail.
                trace!("sleep timed out");
                KcallResult::Error(ErrorCode::OperationTimedOut.into())
            },
            InterruptReason::Signaled => {
                // A deliverable, caught signal interrupted the blocking call. Record the call's
                // number, arguments, and deadline so the asynchronous-delivery checkpoint can
                // transparently restart it, with the same deadline, when the interrupting handler is
                // installed with `SA_RESTART`, or make it fail with `ERESTARTSYS` instead if the
                // call reports restarts. Without `SA_RESTART`, the checkpoint discards this
                // record and the `EINTR` reported here is what the call returns. The current blocking
                // calls make no observable partial progress before interruption, so reporting
                // `EINTR` (rather than a short count) is always correct here.
                // SAFETY: the process manager is initialized and access to it is synchronized.
                unsafe { ProcessManager::get_mut() }.set_running_thread_restart(restart);
                KcallResult::Error(ErrorCode::Interrupted.into())
            },
        },
    }
}

///
/// # Description
///
/// Requests a snapshot of the virtual machine, which the `snapshot` kernel option allows once.
///
/// While the VMM reports the snapshot busy, as host I/O of the guest that settles once the guest
/// runs on is live, such as replies in transit to the guest, this gives the permission back, sleeps
/// for [`SNAPSHOT_RETRY_INTERVAL`], so that the other threads run and the kernel receives the
/// replies, and requests the snapshot again, for up to [`SNAPSHOT_RETRY_TIMEOUT`]. A caught signal
/// interrupts it while it waits, as it interrupts a sleep.
///
/// # Parameters
///
/// - `pid`: Identifier of the calling process.
/// - `tid`: Identifier of the calling thread.
/// - `call`: Record of the kernel call, which a caught signal that interrupts its sleep restarts
///   if its handler is installed with `SA_RESTART`.
/// - `restart_deadline`: Deadline of the retries of the interrupted call that this call restarts,
///   if any, which this call keeps, so that restarts do not extend the retries.
///
/// # Returns
///
/// Success once the VM resumes from the snapshot. [`ErrorCode::OperationNotPermitted`] if the
/// snapshot is not allowed, or was already taken, [`ErrorCode::ResourceBusy`] if the VMM still
/// reports it busy once [`SNAPSHOT_RETRY_TIMEOUT`] elapsed, and the error of an interrupted sleep
/// otherwise. After [`ErrorCode::ResourceBusy`] or an interrupted sleep, the snapshot stays
/// allowed.
///
#[cfg(feature = "microvm")]
fn snapshot(
    pid: ProcessIdentifier,
    tid: ThreadIdentifier,
    call: KcallRestart,
    restart_deadline: Option<SystemTime>,
) -> KcallResult {
    let deadline: Option<SystemTime> =
        restart_deadline.or_else(|| pm::clock::now().checked_add_duration(&SNAPSHOT_RETRY_TIMEOUT));
    loop {
        if !crate::try_consume_snapshot() {
            error!("snapshot refused: not enabled or already consumed");
            return KcallResult::Error(ErrorCode::OperationNotPermitted.into());
        }
        if crate::hal::platform::snapshot() {
            return KcallResult::ok();
        }

        // The VMM did not take the snapshot: let the other threads run before requesting it again.
        crate::restore_snapshot_permission();
        let now: SystemTime = pm::clock::now();
        let alarm: Option<SystemTime> = now.checked_add_duration(&SNAPSHOT_RETRY_INTERVAL);
        let alarm: SystemTime = match (deadline, alarm) {
            (Some(deadline), Some(alarm)) if now < deadline => alarm,
            _ => {
                warn!("snapshot busy: the host I/O of the guest did not settle");
                return KcallResult::Error(ErrorCode::ResourceBusy.into());
            },
        };
        // A caught signal that became pending while the caller did not sleep, for instance after
        // the alarm of its last sleep woke it up, interrupts the call before it sleeps again, as no
        // wakeup would come for it.
        // SAFETY: the process manager is initialized and access to it is synchronized.
        let caught: Result<bool, Error> =
            unsafe { ProcessManager::get_mut() }.has_pending_caught_signal(pid, tid);
        let slept: Result<(), SleepError> = match caught {
            // SAFETY: as for the `sleep()` kernel call, the calling thread is not the kernel, and
            // does not hold a reference to the process manager.
            Ok(false) => unsafe { ProcessManager::sleep(Some(alarm)) },
            Ok(true) => Err(SleepError::Interrupted(InterruptReason::Signaled)),
            Err(error) => Err(SleepError::Generic(error)),
        };
        match slept {
            Ok(()) | Err(SleepError::Interrupted(InterruptReason::TimedOut)) => {},
            Err(sleep_error) => {
                return handle_sleep_error(sleep_error, KcallRestart { deadline, ..call });
            },
        }
    }
}
