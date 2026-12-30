// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::manager::{
    LogLevel,
    ProcessManager,
    Runtime,
};
use ::core::fmt;
use ::sys::{
    error::Error,
    event::{
        Event,
        EventCtrlRequest,
        SchedulingEvent,
    },
    ipc::Message,
    pm::{
        sigval,
        Capability,
        ProcessIdentifier,
        SigQueueRequest,
    },
};

//==================================================================================================
// Structures
//==================================================================================================

/// Runtime that carries out the side effects of the process-management core through kernel calls,
/// and logs its diagnostics to the guest logger.
struct KernelRuntime;

///
/// # Description
///
/// Process manager daemon. It is the runtime adapter of the process-management core: it holds the
/// kernel resources of the daemon, receives IPC messages and kernel events and hands them to the
/// core, and carries out the side effects of the core through kernel calls and the guest logger.
///
pub struct ProcessDaemon {
    /// Process-management core.
    manager: ProcessManager<KernelRuntime>,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl Runtime for KernelRuntime {
    fn send(&self, message: &Message) -> Result<(), Error> {
        ::sys::kcall::ipc::__kcall_send(message)
    }

    fn kill(&self, pid: ProcessIdentifier, signum: i32) -> Result<(), Error> {
        ::sys::kcall::pm::__kcall_kill(pid, signum)
    }

    fn sigqueue(&self, request: &SigQueueRequest) -> Result<(), Error> {
        // The kernel call takes the value as the C `union sigval` that it holds.
        ::sys::kcall::pm::__kcall_sigqueue(&SigQueueRequest {
            target: request.target,
            sender: request.sender,
            signo: request.signo,
            code: request.code,
            value: sigval {
                sival_ptr: ::core::ptr::without_provenance_mut(request.value),
            },
        })
    }

    fn add_children_cpu_time(&self, pid: ProcessIdentifier, cpu_time_ns: u64) -> Result<(), Error> {
        ::sys::kcall::pm::__kcall_add_children_cputime(pid, cpu_time_ns)
    }

    fn log(&self, level: LogLevel, args: fmt::Arguments<'_>) {
        match level {
            LogLevel::Debug => ::syslog::debug!("{args}"),
            LogLevel::Info => ::syslog::info!("{args}"),
            LogLevel::Warn => ::syslog::warn!("{args}"),
            LogLevel::Error => ::syslog::error!("{args}"),
        }
    }
}

impl ProcessDaemon {
    /// Initializes the process manager daemon.
    pub fn init() -> Result<Self, Error> {
        ::syslog::info!("running process manager daemon...");
        let mypid: ProcessIdentifier = ::sys::kcall::pm::getpid()?;
        assert_eq!(mypid, ProcessIdentifier::PROCD, "process daemon has unexpected pid");

        // Acquire process management capabilities.
        ::syslog::info!("acquiring process management capabilities...");
        ::sys::kcall::pm::__kcall_capctl(Capability::ProcessManagement, true)?;

        // Subscribe to scheduling events, which are the process and thread lifecycle events that the
        // kernel publishes. Scheduling events are owned as a single class: a single registration
        // claims ownership of every scheduling event. The kernel publishes a creation event whenever
        // a process forks a child, which the daemon uses to record the parent/child relationship
        // without the parent having to register the child explicitly; a thread-termination event
        // whenever a thread terminates, which releases the waits that the thread left blocked; and a
        // process-termination event once the last thread of a process terminates.
        ::syslog::info!("subscribing to scheduling events...");
        ::sys::kcall::event::__kcall_evctrl(
            Event::Scheduling(SchedulingEvent::ProcessTermination),
            EventCtrlRequest::Register,
        )?;

        Ok(Self {
            manager: ProcessManager::new(KernelRuntime),
        })
    }

    /// Runs the process manager daemon.
    /// Returns the exit status of the non-daemon process that triggered shutdown.
    pub fn run(&mut self) -> i32 {
        loop {
            match ::sys::kcall::ipc::__kcall_recv() {
                Ok(message) => {
                    if let Some(status) = self.manager.handle_message(message) {
                        return status;
                    }
                },
                Err(e) => ::syslog::error!("failed to receive exception message (error={:?})", e),
            }
        }
    }

    /// Shuts the system down: asks every system daemon to shut down, and returns once all of them
    /// have terminated.
    pub fn shutdown(&mut self) {
        ::syslog::info!("shutting down process manager daemon...");
        self.manager
            .begin_shutdown()
            .expect("failed to broadcast shutdown message");

        // Wait for memory daemon to terminate.
        while !self.manager.is_shutdown_complete() {
            match ::sys::kcall::ipc::__kcall_recv() {
                Ok(message) => self.manager.handle_shutdown_message(&message),
                Err(e) => ::syslog::error!("failed to receive exception message (error={:?})", e),
            }
        }
    }
}

impl Drop for ProcessDaemon {
    fn drop(&mut self) {
        // Unsubscribe from scheduling events. Scheduling events are owned as a single class, so a
        // single unregistration relinquishes ownership of every scheduling event (mirroring the
        // single registration performed in `init()`).
        ::syslog::info!("unsubscribing from scheduling events...");
        if let Err(e) = ::sys::kcall::event::__kcall_evctrl(
            Event::Scheduling(SchedulingEvent::ProcessTermination),
            EventCtrlRequest::Unregister,
        ) {
            ::syslog::error!("failed to unsubscribe from scheduling events (error={:?})", e);
        }

        ::syslog::info!("shutting down process manager daemon...");
        if let Err(e) = ::sys::kcall::pm::__kcall_capctl(Capability::ProcessManagement, false) {
            ::syslog::error!("failed to release process management capabilities (error={:?})", e);
        }
    }
}
