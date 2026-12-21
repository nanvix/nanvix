// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    event::{
        self,
        EventManager,
    },
    hal::arch::ContextInformation,
    mm::VirtMemoryManager,
    pm::{
        ProcessManager,
        SignalDeliveryOutcome,
    },
};
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    pm::ProcessIdentifier,
    ExitStatus,
};

#[cfg(feature = "stdio")]
use ::config::kernel::IKC_POLL_BATCH_SIZE;
#[cfg(feature = "stdio")]
use ::sys::pm::{
    HostSignalRequest,
    HostSignalResponse,
};

//==================================================================================================
//  Standalone Functions
//==================================================================================================

// Convenience macro to obtain a mutable reference to the process manager.
//
// # Safety
//
// Each expansion produces a fresh `&mut ProcessManager` via `get_mut()`. Callers must ensure
// that borrows from separate expansions do not overlap (i.e., drop the reference before the
// next `pm!()` invocation).
macro_rules! pm {
    () => {
        // SAFETY: the process manager is initialized, this is a single-core system,
        // and the kernel runs with interrupts disabled.
        unsafe { ProcessManager::get_mut() }
    };
}

// Convenience macro to obtain a mutable reference to the virtual memory manager.
//
// # Safety
//
// Each expansion produces a fresh `&mut VirtMemoryManager` via `get_mut()`. Callers must ensure
// that borrows from separate expansions do not overlap (i.e., drop the reference before the
// next `mm!()` invocation).
macro_rules! mm {
    () => {
        // SAFETY: the memory manager is initialized, this is a single-core system,
        // and the kernel runs with interrupts disabled.
        unsafe { VirtMemoryManager::get_mut() }
    };
}

///
/// # Description
///
/// Drains one deferred lifecycle-owner wakeup request. A failed notification is re-armed while the
/// lifecycle record remains buffered, so a later kernel-loop iteration retries it.
///
/// # Parameters
///
/// - `notify`: Operation that wakes the current lifecycle owner.
///
/// # Returns
///
/// `true` if a pending request was successfully delivered, otherwise `false`.
///
pub(crate) fn drain_lifecycle_wakeup<F>(notify: F) -> bool
where
    F: FnOnce() -> Result<(), Error>,
{
    if !pm!().take_lifecycle_wakeup_request() {
        return false;
    }

    match notify() {
        Ok(()) => true,
        Err(error) => {
            error!("failed to wake lifecycle owner: {error:?}");
            pm!().request_lifecycle_wakeup();
            false
        },
    }
}

///
/// # Description
///
/// Drains one deferred thread-exit observer wakeup request. A failed notification is re-armed while
/// thread-termination records remain queued for the observer, so a later kernel-loop iteration
/// retries it.
///
/// # Parameters
///
/// - `notify`: Operation that wakes the thread-exit observer.
///
/// # Returns
///
/// `true` if a pending request was successfully delivered, otherwise `false`.
///
pub(crate) fn drain_thread_exit_wakeup<F>(notify: F) -> bool
where
    F: FnOnce(ProcessIdentifier) -> Result<(), Error>,
{
    let Some(observer) = pm!().take_thread_exit_wakeup_request() else {
        return false;
    };

    match notify(observer) {
        Ok(()) => true,
        Err(error) => {
            error!("failed to wake thread-exit observer: {error:?}");
            pm!().request_thread_exit_wakeup();
            false
        },
    }
}

///
/// # Description
///
/// Kernel call handler.
///
/// # Returns
///
/// The exit status that should be reported when the kernel shuts down.
///
/// # Panics
///
/// This function panics if the event manager cannot be initialized, lifecycle state was already
/// disposed, or lifecycle reservation accounting is inconsistent during shutdown.
///
pub fn kcall_handler() -> ExitStatus {
    if let Err(e) = event::init() {
        panic!("failed to initialize event manager: {:?}", e);
    }

    // Signal the VMM that kernel startup is complete and user-space is about to start.
    crate::hal::platform::signal_startup_complete();

    let status: ExitStatus = loop {
        // Check if inter-kernel communication messages are available.
        let message_received: bool = poll_ikc_messages();

        // Attempt to harvest zombie processes.
        let mut harvested_process: bool = false;
        match pm!().harvest_zombies(mm!()) {
            Ok(None) => {},
            Ok(Some(termination)) => {
                // Check if the process manager daemon (PROCD) terminated.
                if termination.info().pid == ProcessIdentifier::PROCD {
                    // It was, so we should shutdown.
                    break termination.into_info().status;
                }
                harvested_process = true;
            },
            Err(e) => {
                error!("failed to harvest zombies: {:?}", e);
            },
        }

        // Lifecycle records are already committed to the ordered delivery broker. Only owner
        // wakeup is deferred so the event manager does not re-enter the process manager while it is
        // borrowed.
        // SAFETY: the calling process does not hold a reference to the inner state of the process
        // manager.
        let notified_lifecycle: bool =
            drain_lifecycle_wakeup(|| unsafe { EventManager::notify_process_lifecycle() });
        // SAFETY: the calling process does not hold a reference to the inner state of the process
        // manager.
        let notified_thread_exit: bool = drain_thread_exit_wakeup(|observer| unsafe {
            EventManager::notify_thread_exit_observer(observer)
        });

        // No work to do, so yield the CPU.
        if !message_received && !harvested_process && !notified_lifecycle && !notified_thread_exit {
            // Flush the kernel log buffer.
            // SAFETY: the standard output device is present, initialized, and accessed
            // exclusively from a single core with interrupts disabled.
            unsafe { crate::klog::flush() };

            // SAFETY: the kernel process does not hold any resources.
            if let Err(error) = unsafe { ProcessManager::giveup() } {
                error!("context switch failed (error={:?})", error);
            }
        }
    };

    while let Ok(Some(termination)) = pm!().harvest_zombies(mm!()) {
        let info = termination.into_info();
        info!("harvested zombie process: pid={:?}, status={:?}", info.pid, info.status);
    }
    pm!().dispose_lifecycle();

    status
}

///
/// # Description
///
/// Delivers pending signals to the running thread at the kernel-call return-to-user boundary,
/// applying default actions or redirecting it through its user-space handler.
///
/// This is the asynchronous-delivery checkpoint of the kernel-call path: it runs at the end of every
/// kernel call, mirroring [`poll_ikc_messages`]. When a signal frame cannot be built safely, the
/// offending process is terminated via its default action.
///
/// # Parameters
///
/// - `result`: The return value the interrupted kernel call would otherwise deliver to user space.
///
pub fn deliver_pending_signals(result: i64) {
    loop {
        let outcome: SignalDeliveryOutcome = pm!().try_deliver_signal(result);
        if !complete_signal_delivery(outcome) {
            break;
        }
    }
}

///
/// # Description
///
/// Asynchronous signal-delivery checkpoint of the hardware-interrupt and exception return paths.
///
/// The low-level interrupt and exception hooks call this function right before they restore the
/// interrupted context. When that context resumes in user mode, pending default actions are applied
/// or a caught signal redirects the saved context through its user-space handler.
/// This complements the kernel-call checkpoint ([`deliver_pending_signals`]) for threads that make
/// no kernel calls: a compute-bound thread is preempted by the timer interrupt and resumes through
/// this path once rescheduled, so a signal posted while it was descheduled is delivered then. When
/// a signal frame cannot be built safely, the offending process is terminated via its default
/// action.
///
/// # Parameters
///
/// - `ctx`: Interrupted context saved by the entry hook.
///
/// # Safety
///
/// This function is unsafe because it dereferences a raw pointer and may terminate the calling
/// process.
///
/// It is safe to call this function if and only if the following conditions are met:
/// - `ctx` points to the context saved on the current kernel stack by the interrupt or exception
///   entry hook that restores it once this function returns.
/// - The processor is running with interrupts disabled in privileged mode.
/// - The caller does not hold a reference to the process manager.
///
#[unsafe(no_mangle)]
pub unsafe extern "C" fn do_signal_checkpoint(ctx: *mut ContextInformation) {
    // Check the privilege level before borrowing the context or touching the process manager: a
    // trap taken in kernel mode (for example, while the kernel idles or when kernel code faults)
    // saves an incomplete context and must resume the interrupted kernel code untouched.
    // SAFETY: the caller guarantees that `ctx` points to the context saved by the entry hook.
    if !unsafe { ContextInformation::returns_to_user_raw(ctx) } {
        return;
    }

    // SAFETY: a trap taken from user mode saves a complete context on the current kernel stack,
    // which nothing else accesses until this function returns.
    let ctx: &mut ContextInformation = unsafe { &mut *ctx };

    loop {
        let outcome: SignalDeliveryOutcome = pm!().try_deliver_signal_on_return(ctx);
        if !complete_signal_delivery(outcome) {
            break;
        }
    }
}

///
/// # Description
///
/// Completes an asynchronous signal delivery attempt outside the process-manager borrow.
///
/// # Parameters
///
/// - `outcome`: Outcome of the delivery attempt.
///
/// # Returns
///
/// `true` if a stopped process has resumed and delivery must be retried, otherwise `false`.
///
fn complete_signal_delivery(outcome: SignalDeliveryOutcome) -> bool {
    match outcome {
        SignalDeliveryOutcome::None | SignalDeliveryOutcome::Delivered => false,
        SignalDeliveryOutcome::Stopped => {
            // SAFETY: the checkpoint runs in privileged mode with interrupts disabled and holds
            // no borrow of the process manager.
            match unsafe { ProcessManager::giveup() } {
                Ok(()) => true,
                Err(error) => {
                    error!("failed to yield after signal stop (error={error:?})");
                    false
                },
            }
        },
        SignalDeliveryOutcome::Escalate => {
            // A pending signal has a fatal default action, or its frame could not be built safely.
            // On success `exit()` switches context and never returns.
            // SAFETY: the calling process is not the kernel and no borrow of the process manager is
            // held at this point.
            match unsafe { ProcessManager::exit(ExitStatus::from(ErrorCode::Interrupted)) } {
                Ok(never) => never,
                Err(error) => {
                    error!("failed to terminate after signal (error={error:?})");
                    false
                },
            }
        },
    }
}

///
/// # Description
///
/// Returns the number of messages that the kernel has written to the host: inter-kernel
/// communication messages, and the envelopes of bulk transfers and of their cancellations.
/// Comparing two readings tells whether the kernel wrote any message in between.
///
/// # Returns
///
/// The number of messages written so far.
///
pub fn ikc_messages_written() -> usize {
    cfg_if::cfg_if! {
        if #[cfg(feature = "stdio")] {
            // Every message goes through `vmbus_write()`, which counts it.
            crate::PERF_VMBUS_WRITE.load(::core::sync::atomic::Ordering::Relaxed)
        } else {
            // No message can be written without standard input/output.
            0
        }
    }
}

///
/// # Description
///
/// Polls inter-kernel communication messages from the kernel's standard input and dispatches them
/// to the appropriate destination process. A message addressed to the kernel itself carries a
/// request of the host to deliver a signal, which the kernel serves (see [`serve_host_signal`]).
/// Such a request waits, as any other message, while the buffered messages reach their limit: the
/// host bounds that wait, and stops the guest without it for `SIGKILL`.
///
/// # Returns
///
/// `true` if at least one message was received, `false` otherwise.
///
pub fn poll_ikc_messages() -> bool {
    cfg_if::cfg_if! {
        if #[cfg(feature = "stdio")] {
            let mut message_received: bool = false;
            for _ in 0..IKC_POLL_BATCH_SIZE {
                // Check if the number of buffered messages in the kernel is too high. We don't want
                // to keep pushing messages to the kernel and then run out of memory.
                let number_buffered_messages: usize = pm!().number_buffered_messages();
                if number_buffered_messages >= config::kernel::MAX_IKC_MESSAGES {
                    break;
                }

                // The number of messages that are buffered in the kernel is not too high,
                // So attempt to read an inter-kernel communication message from the
                // kernel's standard input.
                match crate::stdio::read() {
                    // No more messages are available.
                    Ok(None) => break,
                    // A message is available.
                    Ok(Some(message)) => {
                        match HostSignalRequest::from_message(&message) {
                            Some(request) => serve_host_signal(request),
                            None => {
                                if let Err(e) =
                                    EventManager::post_message(pm!(), message.destination, message)
                                {
                                    warn!("failed to post message (error={:?})", e);
                                }
                            },
                        }
                        message_received = true;
                    }
                    // Failed to read message.
                    Err(e) => {
                        warn!("failed to read message (error={:?})", e);
                    }
                }
            }
            message_received
        } else {
            // No inter-kernel communication messages are available.
            false
        }
    }
}

///
/// # Description
///
/// Serves a request of the host to deliver a signal to the initial process, and acknowledges it
/// once the signal is delivered, or failed to be.
///
/// # Parameters
///
/// - `request`: Request to serve.
///
#[cfg(feature = "stdio")]
fn serve_host_signal(request: HostSignalRequest) {
    let result: Result<(), Error> = match usize::try_from(request.signal) {
        Ok(signum) => pm!().signal_initial_process(signum),
        Err(_) => Err(Error::new(ErrorCode::InvalidArgument, "invalid signal number")),
    };
    let error: Option<ErrorCode> = match result {
        Ok(()) => {
            info!("delivered signal of the host (id={}, signal={})", request.id, request.signal);
            None
        },
        Err(error) => {
            warn!(
                "failed to deliver signal of the host (id={}, signal={}, error={error:?})",
                request.id, request.signal
            );
            Some(error.code)
        },
    };
    let response: HostSignalResponse = HostSignalResponse {
        id: request.id,
        error,
    };
    if let Err(error) = crate::stdio::write(response.into_message()) {
        error!("failed to acknowledge signal of the host (id={}, error={error:?})", request.id);
    }
}
