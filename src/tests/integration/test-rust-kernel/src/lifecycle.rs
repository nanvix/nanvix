// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! # Lifecycle Record Tests
//!
//! Every thread that terminates commits a thread-termination lifecycle record. With procd, the
//! kernel holds one of its `MAX_THREADS - 1` thread-lifecycle reservations for each record until
//! procd, which owns the scheduling events, receives it. A program that runs as a bare ELF boots
//! without procd, so no process could ever receive these records: the kernel releases each record
//! as it commits instead, and refuses to let a process own the scheduling events. Thread creation
//! used to fail there with `ENOMEM` once the reservations were exhausted, after 30 threads were
//! created and joined.
//!
//! The tests below check that:
//!
//! 1. Twice as many threads as the system may run at once can be created and joined, one after
//!    another, with procd and without it.
//! 2. Without procd, registering for the scheduling events fails with `ENOTSUP`, even for a process
//!    that holds the process-management capability.

//==================================================================================================
// Imports
//==================================================================================================

use ::alloc::alloc::{
    alloc,
    dealloc,
    Layout,
};
use ::arch::mem::PAGE_SIZE;
use ::config::memory_layout::USER_THREAD_STACK_SIZE;
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    event::{
        Event,
        EventCtrlRequest,
        SchedulingEvent,
    },
    kcall::{
        event,
        pm,
    },
    mm::VirtualAddress,
    pm::{
        Capability,
        ProcessIdentifier,
        ThreadCreateArgs,
        ThreadIdentifier,
    },
};

//==================================================================================================
// Constants
//==================================================================================================

/// Number of threads that the test creates and joins: twice the maximum number of threads, which
/// exceeds the number of thread-lifecycle reservations of the kernel.
const NUMBER_OF_THREADS: usize = 2 * ::config::kernel::MAX_THREADS;

//==================================================================================================
// Helper Functions
//==================================================================================================

/// Entry point of the test threads, which exit with their argument as status.
extern "C" fn exit_with_argument(argument: usize) -> usize {
    argument
}

//==================================================================================================
// Test Cases
//==================================================================================================

/// Creates and joins [`NUMBER_OF_THREADS`] threads, one after another, and checks that every
/// creation succeeds and that every thread exits with the status that it was given.
fn test_create_and_join_beyond_lifecycle_reservations() -> Result<(), Error> {
    let layout: Layout = Layout::from_size_align(USER_THREAD_STACK_SIZE, PAGE_SIZE)
        .map_err(|_| Error::new(ErrorCode::InvalidArgument, "invalid stack layout"))?;
    // SAFETY: the layout is nonzero and page-aligned.
    let stack: *mut u8 = unsafe { alloc(layout) };
    if stack.is_null() {
        return Err(Error::new(ErrorCode::OutOfMemory, "failed to allocate thread stack"));
    }

    // Each thread is joined before the next one is created, so they all run on the same stack.
    for index in 0..NUMBER_OF_THREADS {
        let mut args: ThreadCreateArgs = ThreadCreateArgs {
            user_fn: ThreadCreateArgs::NULL_USER_FN,
            user_fn_arg0: (exit_with_argument as *const ()).addr(),
            user_fn_arg1: index,
            user_stack_base: VirtualAddress::from_raw_value(stack.addr()),
            user_stack_size: USER_THREAD_STACK_SIZE,
            user_tda: None,
        };
        let tid: ThreadIdentifier = match pm::__kcall_create_thread(&mut args) {
            Ok(tid) => tid,
            Err(error) => {
                ::syslog::error!(
                    "test-kernel: lifecycle: FAIL - failed to create thread {} of {} (error={:?})",
                    index + 1,
                    NUMBER_OF_THREADS,
                    error
                );
                // SAFETY: the previous threads were joined and no thread was created, so the stack
                // is not in use.
                unsafe { dealloc(stack, layout) };
                return Err(error);
            },
        };

        // On failure, the stack is leaked, because the thread may still use it.
        let mut status: usize = 0;
        pm::__kcall_join_thread(tid, &mut status)?;
        if status != index {
            ::syslog::error!(
                "test-kernel: lifecycle: FAIL - thread {} exited with status {}",
                index + 1,
                status
            );
            return Err(Error::new(ErrorCode::InvalidArgument, "unexpected thread exit status"));
        }
    }

    // SAFETY: every thread was joined, so the stack is no longer in use.
    unsafe { dealloc(stack, layout) };
    Ok(())
}

/// Checks that, without procd, registering for the scheduling events fails with `ENOTSUP`, even
/// though this process holds the process-management capability.
fn test_scheduling_events_cannot_be_owned_without_procd() -> Result<(), Error> {
    pm::__kcall_capctl(Capability::ProcessManagement, true)?;
    let scheduling_event: Event = Event::Scheduling(SchedulingEvent::ProcessTermination);
    let registered: Result<(), Error> =
        event::__kcall_evctrl(scheduling_event, EventCtrlRequest::Register);
    let unregistered: Result<(), Error> = match registered {
        // Give the scheduling events back, so that the next tests receive only their own messages.
        Ok(()) => event::__kcall_evctrl(scheduling_event, EventCtrlRequest::Unregister),
        Err(_) => Ok(()),
    };
    let released: Result<(), Error> = pm::__kcall_capctl(Capability::ProcessManagement, false);

    match registered {
        Err(error) if error.code == ErrorCode::OperationNotSupported => unregistered.and(released),
        Err(error) => {
            ::syslog::error!(
                "test-kernel: lifecycle: FAIL - scheduling-event registration failed with an \
                 unexpected error (error={:?})",
                error
            );
            Err(error)
        },
        Ok(()) => {
            ::syslog::error!(
                "test-kernel: lifecycle: FAIL - scheduling events were registered without procd"
            );
            unregistered.and(released)?;
            Err(Error::new(
                ErrorCode::OperationNotPermitted,
                "scheduling events were registered without procd",
            ))
        },
    }
}

//==================================================================================================
// Public Interface
//==================================================================================================

///
/// # Description
///
/// Runs the lifecycle record tests.
///
/// # Returns
///
/// Upon successful completion, empty is returned. Otherwise, an error is returned instead.
///
/// # Errors
///
/// Returns the error of the first thread that could not be created or joined, an error if a thread
/// exited with an unexpected status, or an error if the kernel did not refuse the registration for
/// the scheduling events without procd.
///
pub fn run() -> Result<(), Error> {
    test_create_and_join_beyond_lifecycle_reservations()?;
    ::syslog::info!(
        "test-kernel: lifecycle: PASS - created and joined {} threads",
        NUMBER_OF_THREADS
    );

    // The kernel assigns process identifiers in spawn order, and spawns procd first when the image
    // has it. As a bare ELF, this program is the only process that the kernel spawns, so it takes
    // the identifier of procd instead. With procd, which owns the scheduling events, there is
    // nothing to check.
    if pm::getpid_uncached()? == ProcessIdentifier::PROCD {
        test_scheduling_events_cannot_be_owned_without_procd()?;
        ::syslog::info!("test-kernel: lifecycle: PASS - scheduling events need procd");
    }

    Ok(())
}
