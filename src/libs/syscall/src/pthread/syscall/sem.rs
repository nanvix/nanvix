// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use ::core::mem::MaybeUninit;
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    time::SystemTime,
};
use ::sysapi::{
    ffi::{
        c_int,
        c_uint,
    },
    pthread::{
        PTHREAD_COND_INITIALIZER,
        PTHREAD_MUTEX_INITIALIZER,
    },
    sys_types::{
        pthread_condattr_t,
        pthread_mutexattr_t,
        sem_t,
    },
};

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Initializes an unnamed semaphore built on top of the kernel mutex and condition variable
/// primitives.
///
/// # Parameters
///
/// - `sem`: Semaphore to initialize.
/// - `value`: Initial value of the semaphore.
///
/// # Returns
///
/// Upon success, an empty result is returned. Upon failure, an error is returned instead.
///
pub fn sem_init(sem: &mut sem_t, value: c_uint) -> Result<(), Error> {
    // SAFETY: `sem_init_uninit()` only writes an initialized semaphore through the reference, so
    // `sem` remains initialized.
    let sem: &mut MaybeUninit<sem_t> =
        unsafe { &mut *(sem as *mut sem_t).cast::<MaybeUninit<sem_t>>() };
    sem_init_uninit(sem, value)
}

///
/// # Description
///
/// Initializes an unnamed semaphore whose memory may be uninitialized, as [`sem_init()`] does.
///
/// # Parameters
///
/// - `sem`: Semaphore to initialize.
/// - `value`: Initial value of the semaphore.
///
/// # Returns
///
/// Upon success, an empty result is returned. Upon failure, an error is returned instead.
///
pub fn sem_init_uninit(sem: &mut MaybeUninit<sem_t>, value: c_uint) -> Result<(), Error> {
    // Reject values that cannot be represented by the semaphore counter.
    if value > c_int::MAX as c_uint {
        let reason: &str = "semaphore value exceeds maximum";
        ::syslog::warn!("sem_init(): {} (value={})", reason, value);
        return Err(Error::new(ErrorCode::InvalidArgument, reason));
    }

    // Initialize the semaphore state, giving the embedded mutex and condition variable the values
    // of their static initializers. The semaphore may be uninitialized, so write it as a whole.
    let sem: &mut sem_t = sem.write(sem_t {
        count: value as c_int,
        lock: PTHREAD_MUTEX_INITIALIZER,
        cond: PTHREAD_COND_INITIALIZER,
    });

    // Register the internal mutex and condition variable, keyed by their addresses.
    super::pthread_mutex_init(&mut sem.lock, &pthread_mutexattr_t::default())?;
    super::pthread_cond_init(&mut sem.cond, &pthread_condattr_t::default())?;

    Ok(())
}

///
/// # Description
///
/// Destroys an unnamed semaphore, releasing its internal mutex and condition variable.
///
/// # Parameters
///
/// - `sem`: Semaphore to destroy.
///
/// # Returns
///
/// Upon success, an empty result is returned. Upon failure, an error is returned instead.
///
pub fn sem_destroy(sem: &mut sem_t) -> Result<(), Error> {
    super::pthread_cond_destroy(&mut sem.cond)?;
    super::pthread_mutex_destroy(&mut sem.lock)?;
    Ok(())
}

///
/// # Description
///
/// Unlocks a semaphore, incrementing its value and waking up a blocked waiter, if any.
///
/// # Parameters
///
/// - `sem`: Semaphore to unlock.
///
/// # Returns
///
/// Upon success, an empty result is returned. Upon failure, an error is returned instead.
///
pub fn sem_post(sem: &mut sem_t) -> Result<(), Error> {
    super::pthread_mutex_lock(&mut sem.lock)?;

    // Refuse to overflow the semaphore value.
    if sem.count == c_int::MAX {
        let _ = super::pthread_mutex_unlock(&mut sem.lock);
        let reason: &str = "semaphore value would overflow";
        ::syslog::warn!("sem_post(): {}", reason);
        return Err(Error::new(ErrorCode::ValueOverflow, reason));
    }

    // Increment the value and wake up a single waiter.
    sem.count += 1;
    let signal_result: Result<(), Error> = super::pthread_cond_signal(&sem.cond);

    let unlock_result: Result<(), Error> = super::pthread_mutex_unlock(&mut sem.lock);

    signal_result.and(unlock_result)
}

///
/// # Description
///
/// Locks a semaphore, blocking the calling thread until its value becomes positive and then
/// decrementing it. A caught signal that interrupts the wait makes the call fail, unless a post
/// woke the thread up first, as in [`sem_timedwait`].
///
/// # Parameters
///
/// - `sem`: Semaphore to lock.
///
/// # Returns
///
/// Upon success, an empty result is returned. Upon failure, an error is returned instead.
///
pub fn sem_wait(sem: &mut sem_t) -> Result<(), Error> {
    super::pthread_mutex_lock(&mut sem.lock)?;

    // Wait until the semaphore value is positive.
    while sem.count == 0 {
        if let Err(error) = super::pthread_cond_wait(&sem.cond, &sem.lock) {
            // The kernel takes the mutex back even on errors. Take the semaphore if a post woke
            // this thread up before the error, such as the signal of a cancellation request, so
            // that the post is not lost for other waiters.
            if sem.count > 0 {
                break;
            }
            let _ = super::pthread_mutex_unlock(&mut sem.lock);
            return Err(error);
        }
    }

    // Acquire the semaphore.
    sem.count -= 1;

    super::pthread_mutex_unlock(&mut sem.lock)
}

///
/// # Description
///
/// Locks a semaphore like [`sem_wait`], but fails once the real-time clock reaches `abstime`.
///
/// # Parameters
///
/// - `sem`: Semaphore to lock.
/// - `abstime`: Absolute time at which the wait times out.
///
/// # Returns
///
/// Upon success, an empty result is returned. Upon failure, an error is returned instead.
///
pub fn sem_timedwait(sem: &mut sem_t, abstime: SystemTime) -> Result<(), Error> {
    // Kernel calls take the seconds of a deadline in 32 bits, and no clock reaches a later one.
    let deadline: Option<SystemTime> =
        (abstime.seconds() <= u64::from(u32::MAX)).then_some(abstime);
    super::pthread_mutex_timedlock(&mut sem.lock, deadline)?;

    // Wait until the semaphore value is positive, or until the wait times out.
    while sem.count == 0 {
        if let Err(error) = super::pthread_cond_timedwait(&sem.cond, &sem.lock, deadline) {
            // The kernel takes the mutex back even on errors. Take the semaphore if a post woke
            // this thread up before the error, so that the post is not lost for other waiters.
            if sem.count > 0 {
                break;
            }
            let _ = super::pthread_mutex_unlock(&mut sem.lock);
            return Err(error);
        }
    }

    // Acquire the semaphore.
    sem.count -= 1;

    super::pthread_mutex_unlock(&mut sem.lock)
}

///
/// # Description
///
/// Locks a semaphore if its value is positive, without blocking.
///
/// # Parameters
///
/// - `sem`: Semaphore to lock.
///
/// # Returns
///
/// Upon success, an empty result is returned. Upon failure, an error is returned instead.
///
pub fn sem_trywait(sem: &mut sem_t) -> Result<(), Error> {
    super::pthread_mutex_lock(&mut sem.lock)?;
    let result: Result<(), Error> = if sem.count > 0 {
        sem.count -= 1;
        Ok(())
    } else {
        Err(Error::new(ErrorCode::TryAgain, "semaphore is locked"))
    };
    super::pthread_mutex_unlock(&mut sem.lock)?;
    result
}

///
/// # Description
///
/// Returns the value of a semaphore.
///
/// # Parameters
///
/// - `sem`: Semaphore to query.
///
/// # Returns
///
/// Upon success, the value of the semaphore is returned. Upon failure, an error is returned
/// instead.
///
pub fn sem_getvalue(sem: &mut sem_t) -> Result<c_int, Error> {
    super::pthread_mutex_lock(&mut sem.lock)?;
    let value: c_int = sem.count;
    super::pthread_mutex_unlock(&mut sem.lock)?;
    Ok(value)
}
