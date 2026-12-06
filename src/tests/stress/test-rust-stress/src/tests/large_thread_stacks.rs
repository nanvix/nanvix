// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use super::common::StressError;
use ::config::{
    constants::MEGABYTE,
    memory_layout::{
        USER_HEAP_MIN_GROWTH,
        USER_THREAD_STACK_SIZE,
    },
};
use ::core::{
    hint,
    time::Duration,
};
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    kcall::pm::__kcall_sleep,
};
use ::sysalloc::{
    PAGE_SIZE,
    heap_committed_size,
};
use ::sysapi::sys_types::{
    pthread_attr_t,
    pthread_t,
};
use ::syscall::pthread::{
    pthread_attr_destroy,
    pthread_create,
    pthread_getattr_np,
    pthread_join,
};

//==================================================================================================
// Constants
//==================================================================================================

/// Size of the stacks of the workers, as large as the stack of the main thread.
pub(super) const LARGE_STACK_SIZE: usize = 4 * MEGABYTE;

/// Number of bytes of its stack that a worker fills, to check that its whole stack is usable.
const FILLED_STACK_SIZE: usize = 3 * MEGABYTE;

/// Number of workers that run concurrently in a round.
const WORKERS: usize = 8;

/// Number of rounds of workers with large stacks.
const ROUNDS: usize = 4;

/// Growth of the committed heap tolerated across the rounds: a single growth, for the bookkeeping
/// of the threads. The stacks of a round would need several.
const HEAP_SLACK: usize = USER_HEAP_MIN_GROWTH;

/// Time that a worker sleeps, so that the workers of a round run at the same time.
const WORKER_SLEEP: Duration = Duration::from_micros(500);

/// Tag that workers return, plus their index.
const RETURN_TAG: usize = 0x5a5a_0000;

//==================================================================================================
// Public Functions
//==================================================================================================

///
/// # Description
///
/// Runs rounds of workers whose stacks are as large as the stack of the main thread. The workers of
/// a round run at the same time, and are joined at the end of the round.
///
/// Thread stacks are page-aligned ranges outside of the heap, which are released when their threads
/// are joined. Hence, the committed heap does not grow with the stacks, and every round reuses the
/// stacks of the previous round.
///
/// # Returns
///
/// `Ok(())` on success or an error if a thread operation fails or a check does not hold.
///
pub fn run() -> Result<(), StressError> {
    // Warm up the bookkeeping of threads with default stacks, so that the rounds below reuse the
    // heap memory of the bookkeeping instead of growing the heap.
    run_round(USER_THREAD_STACK_SIZE, idle_worker)?;
    let baseline: usize = heap_committed_size();

    let first: [usize; WORKERS] = run_round(LARGE_STACK_SIZE, filling_worker)?;
    if first.iter().any(|base| !base.is_multiple_of(PAGE_SIZE)) {
        let reason: &str = "thread stacks are not page-aligned";
        return Err(Error::new(ErrorCode::InvalidArgument, reason));
    }
    for _ in 1..ROUNDS {
        if run_round(LARGE_STACK_SIZE, filling_worker)? != first {
            let reason: &str = "thread stacks of a round were not reused";
            return Err(Error::new(ErrorCode::InvalidArgument, reason));
        }
    }

    if heap_committed_size() > baseline + HEAP_SLACK {
        let reason: &str = "thread stacks grew the heap";
        return Err(Error::new(ErrorCode::OutOfMemory, reason));
    }

    Ok(())
}

///
/// # Description
///
/// Returns the base address of the stack of a thread.
///
/// # Parameters
///
/// - `thread`: Identifier of the thread.
///
/// # Returns
///
/// The base address of the stack of the thread, or an error.
///
#[allow(clippy::as_conversions)]
pub(super) fn stack_base(thread: pthread_t) -> Result<usize, Error> {
    let mut attr: pthread_attr_t = pthread_attr_t {
        is_initialized: 0,
        ..Default::default()
    };
    pthread_getattr_np(thread, &mut attr)?;
    let base: usize = attr.stackaddr as usize;
    pthread_attr_destroy(&mut attr)?;
    Ok(base)
}

///
/// # Description
///
/// Fills most of a stack of [`LARGE_STACK_SIZE`] bytes, which faults if part of it is not mapped.
///
pub(super) fn fill_stack() {
    let buffer: [u8; FILLED_STACK_SIZE] = [0xa5; FILLED_STACK_SIZE];
    hint::black_box(&buffer);
}

//==================================================================================================
// Private Functions
//==================================================================================================

///
/// # Description
///
/// Runs a round of workers that run at the same time, and joins them.
///
/// # Parameters
///
/// - `stack_size`: Size of the stacks of the workers.
/// - `worker`: Entry point of the workers.
///
/// # Returns
///
/// The base addresses of the stacks of the workers, sorted, or an error.
///
fn run_round(
    stack_size: usize,
    worker: extern "C" fn(usize) -> usize,
) -> Result<[usize; WORKERS], StressError> {
    let mut threads: [pthread_t; WORKERS] = [0; WORKERS];
    let mut stacks: [usize; WORKERS] = [0; WORKERS];
    let mut result: Result<(), Error> = Ok(());

    let mut spawned: usize = 0;
    for (index, (thread, stack)) in threads.iter_mut().zip(stacks.iter_mut()).enumerate() {
        match pthread_create(worker, index, stack_size) {
            Ok(created) => {
                *thread = created;
                spawned += 1;
            },
            Err(error) => {
                result = Err(error);
                break;
            },
        }
        match stack_base(*thread) {
            Ok(base) => *stack = base,
            Err(error) => {
                result = Err(error);
                break;
            },
        }
    }

    // Join every worker that was spawned, even after a failure, so that no stack is in use when
    // this function returns.
    for (index, thread) in threads.iter().take(spawned).enumerate() {
        match pthread_join(*thread) {
            Ok(retval) if retval == RETURN_TAG + index => {},
            Ok(_) => {
                let reason: &str = "worker returned an unexpected value";
                result = result.and(Err(Error::new(ErrorCode::InvalidArgument, reason)));
            },
            Err(error) => result = result.and(Err(error)),
        }
    }

    result?;
    stacks.sort_unstable();
    Ok(stacks)
}

//==================================================================================================
// Worker Functions
//==================================================================================================

///
/// # Description
///
/// Entry point of the workers of the warm-up round. Sleeps, so that the workers of the round run at
/// the same time.
///
/// # Parameters
///
/// - `index`: Index of the worker.
///
/// # Returns
///
/// [`RETURN_TAG`] plus `index` on success, or zero on failure.
///
extern "C" fn idle_worker(index: usize) -> usize {
    match __kcall_sleep(WORKER_SLEEP, None) {
        Ok(()) => RETURN_TAG + index,
        Err(_) => 0,
    }
}

///
/// # Description
///
/// Entry point of the workers of the rounds with large stacks. Fills its stack, and sleeps, so that
/// the workers of a round run at the same time.
///
/// # Parameters
///
/// - `index`: Index of the worker.
///
/// # Returns
///
/// [`RETURN_TAG`] plus `index` on success, or zero on failure.
///
extern "C" fn filling_worker(index: usize) -> usize {
    fill_stack();
    idle_worker(index)
}
