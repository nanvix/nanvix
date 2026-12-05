// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::runtime::{
    deadline_from_now,
    raw_entry_address,
    raw_pointer_address,
};
use ::config::memory_layout::USER_THREAD_STACK_SIZE;
use ::core::{
    ptr,
    sync::atomic::{
        AtomicUsize,
        Ordering,
    },
    time::Duration,
};
use ::sys::{
    error::Error,
    kcall::{
        pm,
        sched::__kcall_sched_yield,
    },
    pm::{
        MutexAddress,
        ThreadCreateArgs,
        ThreadIdentifier,
    },
    time::SystemTime,
};
use ::syscall::safe::mem::stack::Stack;

//==================================================================================================
// Constants
//==================================================================================================

/// Rounds of the test, each on a fresh mutex. A round exercises the reap in the lock attempt only
/// if the main thread resumes before the kernel loop once the holder exits, which the scheduler
/// guarantees only if the guest clock advances between their admissions. The clock of the Windows
/// Hypervisor Platform backend has a resolution of about a millisecond, so many rounds miss there.
const ROUNDS: usize = 32;
/// Timeout of each lock attempt, so that an attempt that sleeps on a free mutex fails the test
/// instead of hanging it.
const LOCK_TIMEOUT: Duration = Duration::from_secs(5);

//==================================================================================================
// Globals
//==================================================================================================

/// Keys of the mutexes, one per round. The kernel keys a mutex by its user address, so only the
/// address of each element matters.
static MUTEX_KEYS: [u8; ROUNDS] = [0; ROUNDS];
/// One plus the index of the latest round whose holder locked its mutex and is about to exit.
static EXITING: AtomicUsize = AtomicUsize::new(0);

//==================================================================================================
// Helpers
//==================================================================================================

fn mutex(index: usize) -> MutexAddress {
    MutexAddress::from(raw_pointer_address(ptr::from_ref(&MUTEX_KEYS[index]).cast_mut()))
}

/// Locks the mutex of round `index` and exits without unlocking it.
extern "C" fn holder(index: usize) -> usize {
    if let Err(error) = pm::__kcall_lock_mutex(mutex(index), None) {
        panic!("mutex holder failed to lock (round={index}, error={error:?})");
    }
    EXITING.store(index + 1, Ordering::SeqCst);
    0
}

/// Spawns the holder of round `index` as a detached thread that runs on `stack`.
fn spawn_holder(index: usize, stack: &Stack) -> Result<(), Error> {
    let mut args: ThreadCreateArgs = ThreadCreateArgs {
        user_fn: ThreadCreateArgs::NULL_USER_FN,
        user_fn_arg0: raw_entry_address(holder),
        user_fn_arg1: index,
        user_stack_base: stack.base(),
        user_stack_size: stack.size(),
        user_tda: None,
    };
    let tid: ThreadIdentifier = pm::__kcall_create_thread(&mut args)?;
    pm::__kcall_detach_thread(tid)
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Checks that a thread locks a mutex whose holder exited without unlocking it.
///
/// The holder is a detached thread, so the kernel reaps it, which releases the mutex, only at the
/// next kernel path that reaps deferred zombies. Each round observes the exit of the holder and
/// locks the mutex at once, so the lock attempt is usually that path. The attempt must then acquire
/// the mutex rather than sleep on it after the reap released it.
pub fn run() -> Result<(), Error> {
    for index in 0..ROUNDS {
        let stack: Stack = Stack::new(USER_THREAD_STACK_SIZE)?;
        spawn_holder(index, &stack)?;
        // Let the holder run. It locks the mutex and exits. Threads run in admission order, and the
        // kernel loop yields after this thread does, so this thread usually resumes before the
        // kernel loop reaps the holder.
        while EXITING.load(Ordering::SeqCst) != index + 1 {
            __kcall_sched_yield()?;
        }
        let deadline: SystemTime = deadline_from_now(LOCK_TIMEOUT)?;
        if let Err(error) = pm::__kcall_lock_mutex(mutex(index), Some(deadline)) {
            panic!("failed to lock a mutex whose holder exited (round={index}, error={error:?})");
        }
        pm::__kcall_unlock_mutex(mutex(index))?;
        // Only the reap of the holder released the mutex, so the holder no longer runs on its stack.
        drop(stack);
    }
    Ok(())
}
