// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use super::{
    common::StressError,
    large_thread_stacks::{
        LARGE_STACK_SIZE,
        fill_stack,
        stack_base,
    },
};
use ::core::{
    sync::atomic::{
        AtomicUsize,
        Ordering,
    },
    time::Duration,
};
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    kcall::pm::__kcall_sleep,
};
use ::sysapi::sys_types::pthread_t;
use ::syscall::pthread::{
    pthread_create,
    pthread_detach,
    pthread_self,
};

//==================================================================================================
// Constants
//==================================================================================================

/// Number of workers, which run one after another. If their stacks were not released, they would
/// not fit in physical memory.
const WORKERS: usize = 64;

/// Maximum number of distinct stacks that the workers may get. Each worker completes its work
/// before the next one starts, so the workers reuse the stacks of the ones that terminated.
const MAX_STACKS: usize = 8;

/// Interval at which the main thread polls the progress of the workers.
const POLL_INTERVAL: Duration = Duration::from_micros(100);

/// Maximum number of polls of the progress of a worker.
const MAX_POLLS: usize = 100_000;

//==================================================================================================
// Globals
//==================================================================================================

/// Number of workers that completed their work.
static DONE: AtomicUsize = AtomicUsize::new(0);

/// Number of workers that failed.
static FAILURES: AtomicUsize = AtomicUsize::new(0);

/// Base addresses of the stacks of the workers.
static STACKS: [AtomicUsize; WORKERS] = [const { AtomicUsize::new(0) }; WORKERS];

//==================================================================================================
// Public Functions
//==================================================================================================

///
/// # Description
///
/// Runs detached workers with large stacks one after another. Half of the workers are detached by
/// the main thread, and the other half detach themselves. The stack of a detached worker is
/// released once the worker terminated, so the workers reuse a few stacks over and over.
///
/// # Returns
///
/// `Ok(())` on success or an error if a thread operation fails or a check does not hold.
///
pub fn run() -> Result<(), StressError> {
    for index in 0..WORKERS {
        let thread: pthread_t = pthread_create(worker, index, LARGE_STACK_SIZE)?;
        if index % 2 == 0 {
            pthread_detach(thread)?;
        }
        wait_done(index + 1)?;
    }

    if FAILURES.load(Ordering::Acquire) != 0 {
        let reason: &str = "detached worker failed";
        return Err(Error::new(ErrorCode::InvalidArgument, reason));
    }

    let mut stacks: [usize; WORKERS] = [0; WORKERS];
    for (stack, base) in stacks.iter_mut().zip(STACKS.iter()) {
        *stack = base.load(Ordering::Acquire);
    }
    stacks.sort_unstable();
    let distinct: usize = 1 + stacks.windows(2).filter(|pair| pair[0] != pair[1]).count();
    if distinct > MAX_STACKS {
        let reason: &str = "thread stacks of detached workers were not reused";
        return Err(Error::new(ErrorCode::InvalidArgument, reason));
    }

    Ok(())
}

//==================================================================================================
// Private Functions
//==================================================================================================

///
/// # Description
///
/// Waits until a number of workers completed their work.
///
/// # Parameters
///
/// - `count`: Number of workers to wait for.
///
/// # Returns
///
/// `Ok(())` on success, or an error if the workers take too long.
///
fn wait_done(count: usize) -> Result<(), StressError> {
    for _ in 0..MAX_POLLS {
        if DONE.load(Ordering::Acquire) >= count {
            return Ok(());
        }
        __kcall_sleep(POLL_INTERVAL, None)?;
    }
    let reason: &str = "detached worker did not complete";
    Err(Error::new(ErrorCode::OperationTimedOut, reason))
}

//==================================================================================================
// Worker Functions
//==================================================================================================

///
/// # Description
///
/// Entry point of the workers. Records its stack, detaches itself if its index is odd, and fills
/// its stack.
///
/// # Parameters
///
/// - `index`: Index of the worker.
///
/// # Returns
///
/// Always zero, since no thread joins a detached worker.
///
extern "C" fn worker(index: usize) -> usize {
    if work(index).is_err() {
        FAILURES.fetch_add(1, Ordering::AcqRel);
    }
    DONE.fetch_add(1, Ordering::AcqRel);
    0
}

///
/// # Description
///
/// Body of the workers.
///
/// # Parameters
///
/// - `index`: Index of the worker.
///
/// # Returns
///
/// `Ok(())` on success, or an error.
///
fn work(index: usize) -> Result<(), Error> {
    let slot: &AtomicUsize = STACKS
        .get(index)
        .ok_or_else(|| Error::new(ErrorCode::InvalidArgument, "invalid worker index"))?;
    slot.store(stack_base(pthread_self())?, Ordering::Release);
    if index % 2 == 1 {
        pthread_detach(pthread_self())?;
    }
    fill_stack();
    Ok(())
}
