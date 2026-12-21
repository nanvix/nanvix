// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! # Thread-Creation Argument Validation Regression Tests
//!
//! The `create_thread()` and `duplicate()` kernel calls used to copy their argument from user
//! space straight into a `ThreadCreateArgs`, whose thread data area is an `Option`. A process could
//! thus set the discriminant of this `Option` to a value that encodes neither `None` nor `Some`,
//! and make the kernel hold an invalid value, which is undefined behavior. These kernel calls now
//! copy a `RawThreadCreateArgs`, which encodes the thread data area as a flag and an address, and
//! fail with `EINVAL` if the flag is invalid.
//!
//! The tests below verify that:
//!
//! 1. `create_thread()` fails with `EINVAL` on arguments whose flag is invalid, and creates a
//!    thread that runs on the same arguments with either valid flag, so the flag is the only reason
//!    for the error, and the kernel keeps working.
//! 2. `duplicate()` fails with `EINVAL` on arguments whose flag is invalid.

//==================================================================================================
// Imports
//==================================================================================================

use ::alloc::{
    alloc::Layout,
    boxed::Box,
};
use ::arch::mem::PAGE_SIZE;
use ::config::memory_layout::USER_THREAD_STACK_SIZE;
use ::core::sync::atomic::{
    AtomicUsize,
    Ordering,
};
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    kcall::{
        pm,
        sched,
    },
    mm::VirtualAddress,
    number::KcallNumber,
    pm::{
        ProcessIdentifier,
        RawThreadCreateArgs,
        ThreadCreateArgs,
        ThreadIdentifier,
    },
};

//==================================================================================================
// Constants
//==================================================================================================

/// Ordering used for all atomic operations.
const ORDER: Ordering = Ordering::SeqCst;

/// Flags of the thread data area that encode neither its absence nor its presence.
const INVALID_FLAGS: [u32; 2] = [2, u32::MAX];

/// Flags of the thread data area that encode its absence and its presence.
const VALID_FLAGS: [u32; 2] = [
    RawThreadCreateArgs::USER_TDA_ABSENT,
    RawThreadCreateArgs::USER_TDA_PRESENT,
];

/// Number of words of the thread data area handed to the kernel.
const TDA_WORDS: usize = 16;

/// Exit status of the worker threads.
const WORKER_STATUS: usize = 0x5eed;

/// Exit status of a child process, which exists only if `duplicate()` accepts an invalid flag.
const CHILD_STATUS: i32 = 1;

//==================================================================================================
// Global State
//==================================================================================================

/// Number of runs of the worker threads.
static WORKER_RUNS: AtomicUsize = AtomicUsize::new(0);

//==================================================================================================
// External Symbols
//==================================================================================================

unsafe extern "C" {
    /// Entry stub of new threads, which `__kcall_create_thread()` sets as the user function of the
    /// arguments that it hands to the kernel: it calls the function in the first argument of the
    /// thread with its second argument, and exits the thread with the result.
    fn _do_start_thread() -> !;
}

//==================================================================================================
// Helper Structures
//==================================================================================================

/// User stack, released when dropped.
struct Stack {
    /// Lowest address of the stack.
    base: *mut u8,
    /// Layout of the stack.
    layout: Layout,
}

impl Stack {
    /// Allocates a stack for a thread.
    fn new() -> Result<Self, Error> {
        let layout: Layout = Layout::from_size_align(USER_THREAD_STACK_SIZE, PAGE_SIZE)
            .map_err(|_| Error::new(ErrorCode::InvalidArgument, "bad stack layout"))?;
        // SAFETY: the layout has a non-zero size.
        let base: *mut u8 = unsafe { ::alloc::alloc::alloc(layout) };
        if base.is_null() {
            return Err(Error::new(ErrorCode::OutOfMemory, "failed to allocate a stack"));
        }
        Ok(Self { base, layout })
    }

    /// Returns the lowest address of the stack.
    fn base(&self) -> VirtualAddress {
        VirtualAddress::from_raw_value(self.base.addr())
    }
}

impl Drop for Stack {
    fn drop(&mut self) {
        // SAFETY: the stack was allocated with this layout, and no thread of this process uses it
        // any more: the tests join every thread that they create before they drop its stack.
        unsafe { ::alloc::alloc::dealloc(self.base, self.layout) };
    }
}

//==================================================================================================
// Helper Functions
//==================================================================================================

/// Converts the address of `args` into a kernel-call argument.
fn to_argument(args: &RawThreadCreateArgs) -> Result<u32, Error> {
    let address: usize = (args as *const RawThreadCreateArgs).addr();
    u32::try_from(address).map_err(|_| Error::new(ErrorCode::ValueOutOfRange, "address too large"))
}

/// Converts the result of a raw kernel call into a [`Result`].
fn to_result(result: i64) -> Result<i64, Error> {
    if result < 0 {
        Err(Error::new(ErrorCode::try_from(result)?, "kernel call failed"))
    } else {
        Ok(result)
    }
}

/// Issues the create-thread kernel call on `args`.
fn create_thread_raw(args: &RawThreadCreateArgs) -> Result<ThreadIdentifier, Error> {
    // The kernel call is issued directly, because its wrapper only encodes valid arguments, while
    // the tests deliberately hand the kernel arguments whose flag is invalid.
    let result: i64 = ::sys::kcall1!(KcallNumber::CreateThread.into(), to_argument(args)?);
    ThreadIdentifier::try_from(to_result(result)?)
}

/// Issues the duplicate kernel call on `args`.
fn duplicate_raw(args: &RawThreadCreateArgs) -> Result<ProcessIdentifier, Error> {
    // The kernel call is issued directly, for the same reason as in `create_thread_raw()`.
    let result: i64 = ::sys::kcall1!(KcallNumber::Duplicate.into(), to_argument(args)?);
    ProcessIdentifier::try_from(to_result(result)?)
}

/// Joins worker thread `tid`, and checks its exit status.
fn join_worker(tid: ThreadIdentifier) -> Result<(), Error> {
    let mut status: usize = 0;
    pm::__kcall_join_thread(tid, &mut status)?;
    if status != WORKER_STATUS {
        return Err(Error::new(ErrorCode::InvalidArgument, "unexpected exit status of a worker"));
    }
    Ok(())
}

/// Builds arguments that are valid except for, maybe, their flag of the thread data area: the
/// thread starts at `user_fn` with argument `user_fn_arg0`, on `stack`, with the thread data area
/// `tda`. The tests give the kernel these arguments with an invalid flag, and since the address of
/// the thread data area is valid, the kernel would accept them if it took that flag for either
/// valid one.
fn valid_args(
    user_fn: usize,
    user_fn_arg0: usize,
    stack: &Stack,
    tda: &[usize; TDA_WORDS],
) -> RawThreadCreateArgs {
    RawThreadCreateArgs::from(&ThreadCreateArgs {
        user_fn: VirtualAddress::from_raw_value(user_fn),
        user_fn_arg0,
        user_fn_arg1: 0,
        user_stack_base: stack.base(),
        user_stack_size: USER_THREAD_STACK_SIZE,
        user_tda: Some(VirtualAddress::from_raw_value(tda.as_ptr().addr())),
    })
}

/// Reports that a kernel call of test `test` did not fail with `EINVAL` on flag `flag`.
fn fail<T: ::core::fmt::Debug>(
    test: &str,
    flag: u32,
    result: &Result<T, Error>,
) -> Result<(), Error> {
    ::syslog::error!(
        "test-kernel: thread_create_args: {test}: FAIL - no EINVAL for flag {flag:#x} \
         (result={result:?})"
    );
    Err(Error::new(ErrorCode::InvalidArgument, "an invalid flag was accepted"))
}

//==================================================================================================
// Thread and Child Entry Points
//==================================================================================================

/// Worker thread, which counts its runs.
extern "C" fn worker(_arg: usize) -> usize {
    WORKER_RUNS.fetch_add(1, ORDER);
    WORKER_STATUS
}

/// Entry point of the child process that `duplicate()` creates if it accepts an invalid flag: the
/// child exits at once.
extern "C" fn child_entry(_arg: usize) -> usize {
    let _ = pm::__kcall_exit(CHILD_STATUS);
    loop {
        let _ = sched::__kcall_sched_yield();
    }
}

//==================================================================================================
// Test Cases
//==================================================================================================

/// Verifies that `create_thread()` fails with `EINVAL` on arguments whose flag of the thread data
/// area is invalid, and creates a thread that runs on the same arguments with either valid flag.
fn test_create_thread_rejects_invalid_flag() -> Result<(), Error> {
    const TEST: &str = "create_thread_rejects_invalid_flag";
    let stack: Stack = Stack::new()?;
    let tda: Box<[usize; TDA_WORDS]> = Box::new([0; TDA_WORDS]);
    let args: RawThreadCreateArgs = valid_args(
        _do_start_thread as *const () as usize,
        worker as *const () as usize,
        &stack,
        &tda,
    );

    for has_user_tda in INVALID_FLAGS {
        let result: Result<ThreadIdentifier, Error> = create_thread_raw(&RawThreadCreateArgs {
            has_user_tda,
            ..args
        });
        match &result {
            Err(error) if error.code == ErrorCode::InvalidArgument => {},
            _ => {
                // Join a thread that the kernel created, so that it no longer uses the stack.
                if let Ok(tid) = &result {
                    join_worker(*tid)?;
                }
                return fail(TEST, has_user_tda, &result);
            },
        }
    }

    // Only the flag differs from arguments that the kernel accepts.
    WORKER_RUNS.store(0, ORDER);
    for has_user_tda in VALID_FLAGS {
        let tid: ThreadIdentifier = create_thread_raw(&RawThreadCreateArgs {
            has_user_tda,
            ..args
        })?;
        join_worker(tid)?;
    }
    if WORKER_RUNS.load(ORDER) != VALID_FLAGS.len() {
        ::syslog::error!("test-kernel: thread_create_args: {TEST}: FAIL - a worker did not run");
        return Err(Error::new(ErrorCode::InvalidArgument, "a worker did not run"));
    }

    Ok(())
}

/// Verifies that `duplicate()` fails with `EINVAL` on arguments whose flag of the thread data area
/// is invalid.
fn test_duplicate_rejects_invalid_flag() -> Result<(), Error> {
    const TEST: &str = "duplicate_rejects_invalid_flag";
    let stack: Stack = Stack::new()?;
    let tda: Box<[usize; TDA_WORDS]> = Box::new([0; TDA_WORDS]);
    let args: RawThreadCreateArgs = valid_args(child_entry as *const () as usize, 0, &stack, &tda);

    for has_user_tda in INVALID_FLAGS {
        let result: Result<ProcessIdentifier, Error> = duplicate_raw(&RawThreadCreateArgs {
            has_user_tda,
            ..args
        });
        match &result {
            Err(error) if error.code == ErrorCode::InvalidArgument => {},
            // A child that the kernel created exits at once.
            _ => return fail(TEST, has_user_tda, &result),
        }
    }

    Ok(())
}

//==================================================================================================
// Public Interface
//==================================================================================================

///
/// # Description
///
/// Runs all thread-creation argument validation regression tests.
///
/// # Returns
///
/// Upon successful completion, empty is returned. Otherwise, an error is returned instead.
///
/// # Errors
///
/// Returns the first error encountered by any test case.
///
pub fn run() -> Result<(), Error> {
    ::syslog::info!(
        "test-kernel: thread_create_args: starting thread-creation argument validation tests"
    );

    test_create_thread_rejects_invalid_flag()?;
    ::syslog::info!("test-kernel: thread_create_args: PASS - create_thread_rejects_invalid_flag");

    test_duplicate_rejects_invalid_flag()?;
    ::syslog::info!("test-kernel: thread_create_args: PASS - duplicate_rejects_invalid_flag");

    ::syslog::info!("test-kernel: thread_create_args: all tests passed");

    Ok(())
}
