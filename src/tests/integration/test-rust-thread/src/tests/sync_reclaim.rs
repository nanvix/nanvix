// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::runtime::{
    KernelThread,
    deadline_from_now,
    monotonic_now,
    raw_pointer_address,
};
use ::alloc::{
    vec,
    vec::Vec,
};
use ::config::kernel::{
    COND_OPEN_MAX,
    MUTEX_OPEN_MAX,
};
use ::core::{
    hint,
    ptr,
    sync::atomic::{
        AtomicBool,
        AtomicU32,
        AtomicU64,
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
    kcall::{
        pm,
        sched::__kcall_sched_yield,
    },
    pm::{
        ConditionAddress,
        MutexAddress,
        SigAction,
        SigSet,
        ThreadIdentifier,
    },
    time::SystemTime,
};
use ::sysapi::{
    signal::SIGUSR1,
    sys_types::{
        pthread_cond_t,
        pthread_condattr_t,
        pthread_mutex_t,
        pthread_mutexattr_t,
    },
};
use ::syscall::pthread::{
    pthread_cond_broadcast,
    pthread_cond_destroy,
    pthread_cond_init,
    pthread_cond_signal,
    pthread_cond_timedwait,
    pthread_mutex_destroy,
    pthread_mutex_init,
    pthread_mutex_lock,
    pthread_mutex_trylock,
    pthread_mutex_unlock,
};

//==================================================================================================
// Constants
//==================================================================================================

/// Mutex and condition-variable pairs that the POSIX loop creates: more than either table holds.
const OBJECTS: usize = MUTEX_OPEN_MAX + COND_OPEN_MAX + 1;
/// Fresh condition variables that each way out of a condition wait is repeated on.
const WAITS_PER_EXIT: usize = COND_OPEN_MAX + 1;
/// Ways out of a condition wait: signal, broadcast, and timeout.
const WAITS: usize = 3 * WAITS_PER_EXIT;
/// Fresh mutexes whose contended lock attempt is interrupted: more than the mutex table holds.
const INTERRUPTED_LOCKS: usize = MUTEX_OPEN_MAX + 1;
/// Fresh mutexes whose contended lock attempt times out.
const TIMED_OUT_LOCKS: usize = 3;
/// Fresh mutexes whose contended lock attempt fails.
const CONTENDED_LOCKS: usize = INTERRUPTED_LOCKS + TIMED_OUT_LOCKS;
/// Timeout of each condition wait that is never signaled.
const WAIT_TIMEOUT: Duration = Duration::from_millis(1);
/// Timeout of each contended lock attempt that times out.
const LOCK_TIMEOUT: Duration = Duration::from_millis(10);

//==================================================================================================
// Globals
//==================================================================================================

static WAIT_MUTEX_KEYS: [u8; WAITS] = [0; WAITS];
static WAIT_COND_KEYS: [u8; WAITS] = [0; WAITS];
static CONTENDED_KEYS: [u8; CONTENDED_LOCKS] = [0; CONTENDED_LOCKS];
static SPARE_KEYS: [u8; MUTEX_OPEN_MAX] = [0; MUTEX_OPEN_MAX];
static WAITING: AtomicUsize = AtomicUsize::new(0);
static FINISHED: AtomicUsize = AtomicUsize::new(0);
static WAITER: AtomicU32 = AtomicU32::new(0);
static HANDLED: AtomicBool = AtomicBool::new(false);
static DEADLINE_SECONDS: AtomicU64 = AtomicU64::new(0);
static DEADLINE_NANOSECONDS: AtomicU32 = AtomicU32::new(0);

//==================================================================================================
// Structures
//==================================================================================================

/// Way out of a condition wait.
#[derive(Clone, Copy, PartialEq, Eq)]
enum WaitExit {
    /// The wait is signaled.
    Signal,
    /// The wait is broadcast.
    Broadcast,
    /// The wait times out.
    Timeout,
}

impl WaitExit {
    /// Returns the way out of the condition wait with the given index.
    fn of(index: usize) -> Self {
        match index / WAITS_PER_EXIT {
            0 => Self::Signal,
            1 => Self::Broadcast,
            _ => Self::Timeout,
        }
    }
}

//==================================================================================================
// Helpers
//==================================================================================================

fn key(keys: &[u8], index: usize) -> usize {
    raw_pointer_address(ptr::from_ref(&keys[index]).cast_mut())
}

fn wait_mutex(index: usize) -> MutexAddress {
    MutexAddress::from(key(&WAIT_MUTEX_KEYS, index))
}

fn wait_cond(index: usize) -> ConditionAddress {
    ConditionAddress::from(key(&WAIT_COND_KEYS, index))
}

fn contended_mutex(index: usize) -> MutexAddress {
    MutexAddress::from(key(&CONTENDED_KEYS, index))
}

fn spare_mutex(index: usize) -> MutexAddress {
    MutexAddress::from(key(&SPARE_KEYS, index))
}

fn waiter_tid() -> Result<ThreadIdentifier, Error> {
    ThreadIdentifier::try_from(WAITER.load(Ordering::SeqCst))
}

fn publish_waiter() -> Result<(), Error> {
    WAITER.store(u32::try_from(pm::__kcall_gettid()?)?, Ordering::SeqCst);
    Ok(())
}

/// Waits until a freshly spawned waiter has published its identifier and blocked.
fn wait_for_waiter() -> Result<(), Error> {
    while WAITER.load(Ordering::SeqCst) == 0 {
        __kcall_sched_yield()?;
    }
    // Let the waiter block on the mutex.
    __kcall_sched_yield()
}

extern "C" fn handler(_signum: i32) {
    HANDLED.store(true, Ordering::SeqCst);
}

//==================================================================================================
// POSIX Objects
//==================================================================================================

/// Creates, uses, and destroys more mutexes and condition variables than the kernel tables hold,
/// each at a fresh address, through the POSIX interface.
fn test_posix_objects() -> Result<(), Error> {
    let mut mutexes: Vec<pthread_mutex_t> = vec![0; OBJECTS];
    let mut conds: Vec<pthread_cond_t> = vec![0; OBJECTS];
    let mutex_attr: pthread_mutexattr_t = pthread_mutexattr_t::default();
    let cond_attr: pthread_condattr_t = pthread_condattr_t::default();
    for (mutex, cond) in mutexes.iter_mut().zip(conds.iter_mut()) {
        pthread_mutex_init(mutex, &mutex_attr)?;
        pthread_cond_init(cond, &cond_attr)?;
        pthread_mutex_lock(mutex)?;
        match pthread_mutex_trylock(mutex) {
            Err(error) => {
                assert_eq!(error.code, ErrorCode::ResourceBusy, "unexpected trylock error")
            },
            Ok(()) => panic!("trylock acquired a mutex that the caller holds"),
        }
        // An expired wait still creates the kernel condition variable and releases the mutex.
        match pthread_cond_timedwait(cond, mutex, Some(SystemTime::EPOCH)) {
            Err(error) => {
                assert_eq!(error.code, ErrorCode::OperationTimedOut, "unexpected wait error")
            },
            Ok(()) => panic!("an expired condition wait succeeded"),
        }
        pthread_cond_signal(cond)?;
        pthread_cond_broadcast(cond)?;
        pthread_mutex_unlock(mutex)?;
        pthread_cond_destroy(cond)?;
        pthread_mutex_destroy(mutex)?;
    }
    Ok(())
}

//==================================================================================================
// Condition Waits
//==================================================================================================

extern "C" fn cond_waiter(index: usize) -> usize {
    cond_waiter_impl(index).unwrap_or_else(|error| panic!("condition waiter failed: {error:?}"));
    0
}

fn cond_waiter_impl(index: usize) -> Result<(), Error> {
    pm::__kcall_lock_mutex(wait_mutex(index), None)?;
    if WaitExit::of(index) == WaitExit::Timeout {
        let deadline: SystemTime = deadline_from_now(WAIT_TIMEOUT)?;
        match pm::__kcall_wait_cond(wait_cond(index), wait_mutex(index), Some(deadline)) {
            Err(error) => {
                assert_eq!(error.code, ErrorCode::OperationTimedOut, "unexpected wait error")
            },
            Ok(()) => panic!("a condition wait that nobody signaled succeeded"),
        }
    } else {
        WAITING.store(index + 1, Ordering::SeqCst);
        pm::__kcall_wait_cond(wait_cond(index), wait_mutex(index), None)?;
    }
    pm::__kcall_unlock_mutex(wait_mutex(index))?;
    FINISHED.store(index + 1, Ordering::SeqCst);
    Ok(())
}

/// Ends condition waits on fresh objects through a signal, a broadcast, and a timeout, each on more
/// condition variables than the kernel table holds.
fn test_cond_waits() -> Result<(), Error> {
    for index in 0..WAITS {
        let exit: WaitExit = WaitExit::of(index);
        let waiter: KernelThread = KernelThread::spawn(cond_waiter, index)?;
        if exit == WaitExit::Timeout {
            // Keep scheduling so that the waiter's alarm is serviced promptly.
            while FINISHED.load(Ordering::SeqCst) != index + 1 {
                __kcall_sched_yield()?;
            }
        } else {
            while WAITING.load(Ordering::SeqCst) != index + 1 {
                __kcall_sched_yield()?;
            }
            // The waiter releases the mutex only once it sleeps on the condition variable.
            pm::__kcall_lock_mutex(wait_mutex(index), None)?;
            let broadcast: bool = exit == WaitExit::Broadcast;
            let awakened: usize = pm::__kcall_signal_cond(wait_cond(index), broadcast)?;
            assert_eq!(awakened, 1, "the waiter was not asleep");
            pm::__kcall_unlock_mutex(wait_mutex(index))?;
        }
        assert_eq!(waiter.join()?, 0, "condition waiter failed");
    }
    Ok(())
}

//==================================================================================================
// Failed Lock Attempts
//==================================================================================================

extern "C" fn interrupted_waiter(index: usize) -> usize {
    interrupted_waiter_impl(index)
        .unwrap_or_else(|error| panic!("interrupted lock waiter failed: {error:?}"));
    0
}

fn interrupted_waiter_impl(index: usize) -> Result<(), Error> {
    publish_waiter()?;
    match pm::__kcall_lock_mutex(contended_mutex(index), None) {
        Err(error) => assert_eq!(error.code, ErrorCode::Interrupted, "unexpected lock error"),
        Ok(()) => panic!("an interrupted lock attempt acquired the mutex"),
    }
    Ok(())
}

fn interrupt_locks() -> Result<(), Error> {
    for index in 0..INTERRUPTED_LOCKS {
        WAITER.store(0, Ordering::SeqCst);
        HANDLED.store(false, Ordering::SeqCst);
        pm::__kcall_lock_mutex(contended_mutex(index), None)?;
        let waiter: KernelThread = KernelThread::spawn(interrupted_waiter, index)?;
        wait_for_waiter()?;
        pm::__kcall_kill_thread(waiter_tid()?, SIGUSR1)?;
        // Release the mutex before the interrupted waiter resumes, while its failed attempt still
        // references the mutex.
        pm::__kcall_unlock_mutex(contended_mutex(index))?;
        assert_eq!(waiter.join()?, 0, "interrupted lock waiter failed");
        assert!(HANDLED.load(Ordering::SeqCst), "the interrupting signal was not handled");
    }
    Ok(())
}

/// Interrupts contended lock attempts on more fresh mutexes than the kernel table holds.
fn test_interrupted_locks() -> Result<(), Error> {
    // Install the handler without SA_RESTART, so the interrupted attempts fail instead of restarting.
    #[allow(clippy::as_conversions)]
    let action: SigAction = SigAction {
        sa_handler: raw_pointer_address((handler as *const ()).cast_mut()),
        ..SigAction::default()
    };
    let mut previous: SigAction = SigAction::default();
    // SAFETY: both action buffers remain valid throughout the kernel call.
    unsafe { pm::__kcall_sigaction(SIGUSR1, &action, &mut previous)? };
    let mut old_mask: SigSet = 0;
    pm::__kcall_sigcheckpoint(None, Some(&mut old_mask))?;
    pm::__kcall_sigcheckpoint(Some(&(old_mask & !(1 << (SIGUSR1 - 1)))), None)?;
    let result: Result<(), Error> = interrupt_locks();
    pm::__kcall_sigcheckpoint(Some(&old_mask), None)?;
    // SAFETY: the saved action is valid and no output buffer is requested.
    unsafe { pm::__kcall_sigaction(SIGUSR1, &previous, ptr::null_mut())? };
    result
}

extern "C" fn timed_waiter(index: usize) -> usize {
    timed_waiter_impl(index).unwrap_or_else(|error| panic!("timed lock waiter failed: {error:?}"));
    0
}

fn timed_waiter_impl(index: usize) -> Result<(), Error> {
    let deadline: SystemTime = SystemTime::new(
        DEADLINE_SECONDS.load(Ordering::SeqCst),
        DEADLINE_NANOSECONDS.load(Ordering::SeqCst),
    )
    .ok_or_else(|| Error::new(ErrorCode::InvalidArgument, "invalid lock deadline"))?;
    publish_waiter()?;
    match pm::__kcall_lock_mutex(contended_mutex(index), Some(deadline)) {
        Err(error) => assert_eq!(error.code, ErrorCode::OperationTimedOut, "unexpected lock error"),
        Ok(()) => panic!("a timed-out lock attempt acquired the mutex"),
    }
    Ok(())
}

/// Times out contended lock attempts on fresh mutexes.
fn test_timed_out_locks() -> Result<(), Error> {
    for index in INTERRUPTED_LOCKS..INTERRUPTED_LOCKS + TIMED_OUT_LOCKS {
        WAITER.store(0, Ordering::SeqCst);
        let deadline: SystemTime = deadline_from_now(LOCK_TIMEOUT)?;
        DEADLINE_SECONDS.store(deadline.seconds(), Ordering::SeqCst);
        DEADLINE_NANOSECONDS.store(deadline.nanoseconds(), Ordering::SeqCst);
        pm::__kcall_lock_mutex(contended_mutex(index), None)?;
        let waiter: KernelThread = KernelThread::spawn(timed_waiter, index)?;
        wait_for_waiter()?;
        // Pass the deadline without giving up the processor, so the waiter's alarm stays pending.
        while monotonic_now()? <= deadline {
            hint::spin_loop();
        }
        // Scheduling times the attempt out. This thread was admitted first, so it runs again and
        // releases the mutex before the waiter resumes, while the failed attempt still references
        // the mutex.
        __kcall_sched_yield()?;
        pm::__kcall_unlock_mutex(contended_mutex(index))?;
        assert_eq!(waiter.join()?, 0, "timed lock waiter failed");
    }
    Ok(())
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Checks that the kernel frees mutex and condition-variable objects that nothing references, so a
/// program can keep creating and destroying them at fresh addresses.
pub fn run() -> Result<(), Error> {
    test_posix_objects()?;
    test_cond_waits()?;
    test_interrupted_locks()?;
    test_timed_out_locks()?;

    // Every slot must be free again: holding all of them at once detects a single leaked entry.
    for index in 0..MUTEX_OPEN_MAX {
        pm::__kcall_lock_mutex(spare_mutex(index), None)?;
    }
    for index in 0..MUTEX_OPEN_MAX {
        pm::__kcall_unlock_mutex(spare_mutex(index))?;
    }
    Ok(())
}
