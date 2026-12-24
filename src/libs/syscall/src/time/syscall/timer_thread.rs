// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//!
//! # Notification Thread of the Timers That Call a Function
//!
//! A timer whose notification method is `SIGEV_THREAD` calls a function on each expiration. The
//! kernel queues the notifications of these timers instead of posting signals: one notification per
//! timer, oldest first, with the expirations that elapse meanwhile as overruns of the timer. While
//! a process has such timers, a helper thread takes their notifications in turn through the
//! `timer_wait()` kernel call and calls their functions itself, one at a time, with every signal
//! blocked but the one that carries cancellation requests. All these timers thus share one thread:
//! a function that blocks delays the others, whose expirations meanwhile count as overruns, and
//! `sigev_notify_attributes` is accepted, not applied.
//!
//! Each function runs as if it were the start routine of a new thread as far as cancellation goes:
//! with cancellation enabled and deferred, and no request pending, whatever the previous one left.
//! The helper keeps cancellation disabled otherwise, so that it never acts upon a request itself.
//!
//! The first such timer starts the helper, which finishes once the last one is deleted, so that an
//! idle helper does not keep the process alive once the other threads exited: the next helper, or
//! `execv()`, joins it. The helper is detached, so that a function cannot detach it, and the
//! library joins it through the kernel. A function that calls `pthread_exit()`, or that acts upon
//! a cancellation request, finishes the helper too, which first starts another one, so that the
//! other timers go on, and retries while no thread can be created. The child of `fork()` has no
//! timers and no helper: a copy of the helper that a function that forked left there exits once
//! the function returns, and `execv()` reaps it. As the kernel replaces the image of a process that
//! has a single thread only, `execv()` stops the helper first, no helper starts until it returns,
//! and it starts the helper again if the image is not replaced and timers remain.
//!
//! The library also queues notifications for the helper from user space, such as those of the
//! asynchronous I/O requests that call a function once they complete: [`expect()`] starts the
//! helper, as a timer does, and keeps it running until the notifications that it expects were
//! queued and their functions called; [`post()`] queues one, and wakes up the wait of the helper
//! with the `Wake` request of `timer_wait()`, which the kernel reports in its turn with the
//! notifications of the timers, oldest first. The helper then calls the functions of the
//! notifications queued by then, like those of the timers, and finishes if nothing is left to do,
//! so that neither a stream of queued notifications nor timers that keep expiring delay the others
//! indefinitely. The child of `fork()` has none of them either.
//!

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    fork_handlers::{
        lock_masked,
        MaskedGuard,
    },
    pthread,
    rpc::SignalMaskGuard,
};
use ::alloc::collections::VecDeque;
use ::config::{
    kernel::MAX_THREADS,
    memory_layout::USER_THREAD_STACK_SIZE,
};
use ::core::{
    cmp,
    ptr,
    time::Duration,
};
use ::spin::{
    Mutex,
    MutexGuard,
};
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    kcall::{
        pm::{
            __kcall_sigprocmask,
            __kcall_sleep,
        },
        timer::{
            __kcall_timer_create,
            __kcall_timer_delete,
            __kcall_timer_end_wait,
            __kcall_timer_wait,
            __kcall_timer_wake,
        },
    },
    pm::{
        SigSet,
        TimerEvent,
        TimerWaitOutcome,
        SIG_SETMASK,
    },
};
use ::sysapi::{
    ffi::c_void,
    limits::TIMER_MAX,
    signal::{
        sigval,
        SIGEV_THREAD,
    },
    sys_types::{
        clockid_t,
        pthread_t,
    },
};

//==================================================================================================
// Constants
//==================================================================================================

/// Delay before a helper thread that a function finishes first retries to start another one.
const MIN_RETRY_DELAY: Duration = Duration::from_millis(10);

/// Longest delay between these retries, as the delay doubles with each of them.
const MAX_RETRY_DELAY: Duration = Duration::from_secs(1);

//==================================================================================================
// Structures
//==================================================================================================

/// Timer that calls a function on each expiration.
#[derive(Clone, Copy)]
struct ThreadTimer {
    /// Function that the timer calls.
    function: extern "C" fn(sigval),
    /// Argument of the function.
    value: sigval,
    /// Value of the timer in the kernel, which differs from that of any timer that had its
    /// identifier before, so that a notification of a deleted timer never calls a newer function.
    cookie: usize,
}

/// State of the helper thread.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Helper {
    /// No helper runs.
    Stopped,
    /// The helper runs.
    Running(pthread_t),
    /// `execv()` ended the wait of the helper, and joins it once it finishes.
    Stopping(pthread_t),
}

/// `execv()` calls that a thread runs.
#[derive(Clone, Copy)]
struct Exec {
    /// Thread that calls `execv()`.
    thread: pthread_t,
    /// Number of calls of the thread in progress, as a signal handler may call `execv()` again.
    depth: usize,
}

/// Notification that the library queues for the helper thread from user space, such as the
/// completion of an asynchronous I/O request.
#[derive(Clone, Copy)]
pub(crate) struct Notice {
    /// Function to call.
    function: extern "C" fn(sigval),
    /// Argument of the function.
    value: sigval,
}

/// Timers that call a function, and the helper thread that calls them.
struct Notifier {
    /// State of the helper thread.
    helper: Helper,
    /// Helper that finished by itself, which the next helper, `timer_create()` or `execv()` joins.
    finished: Option<pthread_t>,
    /// `execv()` calls in progress, at most one entry per thread: no helper starts until they all
    /// returned.
    execs: [Option<Exec>; MAX_THREADS],
    /// Timers, indexed by identifier minus one.
    timers: [Option<ThreadTimer>; TIMER_MAX],
    /// Cookie of the next timer.
    next_cookie: usize,
    /// Notifications that the library queued from user space, oldest first.
    notices: VecDeque<Notice>,
    /// Number of notifications that the library expects to queue, for which `notices` has room.
    expected: usize,
}

// SAFETY: the library never dereferences the value of a timer, which it only passes back to the
// function of the timer, as `timer_create()` requires.
unsafe impl Send for ThreadTimer {}

// SAFETY: the library never dereferences the value of a notification, which it only passes back to
// the function of the notification.
unsafe impl Send for Notice {}

//==================================================================================================
// Global Variables
//==================================================================================================

/// Timers that call a function, and their helper thread. `fork()` takes this lock first (see
/// `crate::fork_handlers`), as its holders create the helper thread and timers.
static NOTIFIER: Mutex<Notifier> = Mutex::new(Notifier {
    helper: Helper::Stopped,
    finished: None,
    execs: [None; MAX_THREADS],
    timers: [None; TIMER_MAX],
    next_cookie: 1,
    notices: VecDeque::new(),
    expected: 0,
});

//==================================================================================================
// Implementations
//==================================================================================================

impl Notice {
    ///
    /// # Description
    ///
    /// Creates a notification that calls `function` with `value`.
    ///
    /// # Parameters
    ///
    /// - `function`: Function to call.
    /// - `value`: Argument of the function.
    ///
    /// # Returns
    ///
    /// The notification.
    ///
    pub(crate) const fn new(function: extern "C" fn(sigval), value: sigval) -> Self {
        Self { function, value }
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Creates a per-process timer that calls a function on each expiration, and starts the helper
/// thread that calls the functions of these timers if it does not run, unless `execv()` runs.
///
/// # Parameters
///
/// - `clock_id`: Clock that the timer measures, as the kernel takes it.
/// - `function`: Function that the timer calls.
/// - `value`: Argument of the function.
///
/// # Returns
///
/// Upon success, the identifier of the timer is returned. Upon failure, an error is returned
/// instead.
///
/// # Errors
///
/// - [`ErrorCode::TryAgain`] if the helper thread cannot be created, or if the calling process
///   already has `TIMER_MAX` timers.
///
pub(crate) fn create_timer(
    clock_id: clockid_t,
    function: extern "C" fn(sigval),
    value: sigval,
) -> Result<u32, Error> {
    let _signal_mask: Option<SignalMaskGuard> = SignalMaskGuard::block_all().ok();
    let mut notifier: MaskedGuard<'_, Notifier> = reap_finished(lock_masked(&NOTIFIER));
    // While `execv()` runs, no helper starts, not even from a signal handler, as the kernel would
    // then not replace the image: `execv()` starts it if it fails.
    if notifier.helper == Helper::Stopped && !executing(&notifier) {
        notifier.helper = Helper::Running(start_helper()?);
    }
    let cookie: usize = notifier.next_cookie;
    let event: TimerEvent<sigval> = TimerEvent {
        notify: SIGEV_THREAD,
        signo: 0,
        value: sigval {
            sival_ptr: ptr::without_provenance_mut(cookie),
        },
    };
    let timer_id: u32 = match __kcall_timer_create(clock_id, Some(&event)) {
        Ok(timer_id) => timer_id,
        Err(error) => {
            finish_if_idle(&notifier);
            return Err(error);
        },
    };
    notifier.next_cookie = cookie.wrapping_add(1);
    if let Some(slot) = slot(&mut notifier, timer_id) {
        *slot = Some(ThreadTimer {
            function,
            value,
            cookie,
        });
    }
    Ok(timer_id)
}

///
/// # Description
///
/// Deletes a per-process timer. If it calls a function, a notification of the timer that awaits
/// being taken is discarded, but the helper thread may be running the function. Deleting the last
/// timer that calls a function finishes the helper.
///
/// # Parameters
///
/// - `timer_id`: Identifier of the timer.
///
/// # Returns
///
/// Upon success, empty is returned. Upon failure, an error is returned instead.
///
/// # Errors
///
/// - [`ErrorCode::InvalidArgument`] if `timer_id` names no timer of the calling process.
///
pub(crate) fn delete_timer(timer_id: u32) -> Result<(), Error> {
    let mut notifier: MaskedGuard<'_, Notifier> = lock_masked(&NOTIFIER);
    __kcall_timer_delete(timer_id)?;
    if let Some(slot) = slot(&mut notifier, timer_id) {
        *slot = None;
    }
    finish_if_idle(&notifier);
    Ok(())
}

///
/// # Description
///
/// Expects `count` notifications that the library queues later with [`post()`]: starts the helper
/// thread if it does not run, unless `execv()` runs, and makes room for them, so that queuing them
/// allocates nothing. The helper runs until they were all queued and their functions called, unless
/// [`forget_expected()`] forgets them.
///
/// # Parameters
///
/// - `count`: Number of notifications.
///
/// # Returns
///
/// Upon success, empty is returned. Upon failure, an error is returned instead.
///
/// # Errors
///
/// - [`ErrorCode::TryAgain`] if the helper thread cannot be created, or if there is no room for the
///   notifications.
///
pub(crate) fn expect(count: usize) -> Result<(), Error> {
    if count == 0 {
        return Ok(());
    }
    let _signal_mask: Option<SignalMaskGuard> = SignalMaskGuard::block_all().ok();
    let mut notifier: MaskedGuard<'_, Notifier> = reap_finished(lock_masked(&NOTIFIER));
    let expected: usize = notifier.expected.saturating_add(count);
    if let Err(_error) = notifier.notices.try_reserve(expected) {
        let reason: &str = "no room for notifications";
        ::syslog::warn!("expect(): {reason} ({_error:?})");
        return Err(Error::new(ErrorCode::TryAgain, reason));
    }
    if notifier.helper == Helper::Stopped && !executing(&notifier) {
        notifier.helper = Helper::Running(start_helper()?);
    }
    notifier.expected = expected;
    Ok(())
}

///
/// # Description
///
/// Forgets `count` notifications that [`expect()`] expected, which the library does not queue, and
/// finishes the helper thread if nothing is left for it to do.
///
/// # Parameters
///
/// - `count`: Number of notifications.
///
pub(crate) fn forget_expected(count: usize) {
    if count == 0 {
        return;
    }
    let mut notifier: MaskedGuard<'_, Notifier> = lock_masked(&NOTIFIER);
    notifier.expected = notifier.expected.saturating_sub(count);
    finish_if_idle(&notifier);
}

///
/// # Description
///
/// Queues a notification that [`expect()`] expected, and wakes up the wait of the helper thread, or
/// else of the next one, which calls its function in its turn with the notifications of the timers.
///
/// # Parameters
///
/// - `notice`: Notification.
///
pub(crate) fn post(notice: Notice) {
    let mut notifier: MaskedGuard<'_, Notifier> = lock_masked(&NOTIFIER);
    notifier.expected = notifier.expected.saturating_sub(1);
    // `expect()` made room for the notification, so this allocates nothing.
    notifier.notices.push_back(notice);
    if let Err(_error) = __kcall_timer_wake() {
        ::syslog::warn!("post(): failed to wake the helper ({_error:?})");
    }
}

///
/// # Description
///
/// Stops the helper thread before `execv()`, as the kernel replaces the image of a process that has
/// a single thread only, and joins a helper that finished before, but not itself. The helper first
/// finishes the function that it runs, if any. A helper that calls `execv()` itself goes on. No
/// helper starts from then on, not even from a signal handler that creates a timer, until
/// [`restart_helper()`], which `execv()` must call if the image is not replaced.
///
pub(crate) fn stop_helper() {
    let me: pthread_t = pthread::pthread_self();
    let _signal_mask: Option<SignalMaskGuard> = SignalMaskGuard::block_all().ok();
    begin_exec(&mut lock_masked(&NOTIFIER), me);
    loop {
        let (helper, finished): (Option<pthread_t>, Option<pthread_t>) = {
            let mut notifier: MaskedGuard<'_, Notifier> = lock_masked(&NOTIFIER);
            // A finished helper must not wait for its replacement, which joins it, nor join itself.
            if notifier.finished == Some(me) {
                return;
            }
            let helper: Option<pthread_t> = match notifier.helper {
                Helper::Running(helper) if helper != me => {
                    notifier.helper = Helper::Stopping(helper);
                    Some(helper)
                },
                _ => None,
            };
            // The running helper joins the helper that finished as it starts.
            (helper, notifier.finished.take_if(|_| helper.is_none()))
        };
        // The lock is released while the helpers finish, as they take it meanwhile.
        if let Some(finished) = finished {
            join(finished);
            continue;
        }
        let Some(helper) = helper else {
            return;
        };
        if let Err(_error) = __kcall_timer_end_wait() {
            ::syslog::warn!("stop_helper(): failed to end the wait of the helper ({_error:?})");
            lock_masked(&NOTIFIER).helper = Helper::Running(helper);
            return;
        }
        join(helper);
        lock_masked(&NOTIFIER).helper = Helper::Stopped;
        return;
    }
}

///
/// # Description
///
/// Ends the `execv()` call that [`stop_helper()`] began, once it did not replace the image, and
/// starts the helper thread again if no other `execv()` call runs, no helper runs, and timers that
/// call a function, or notifications, remain. The signal mask of the caller is preserved.
///
pub(crate) fn restart_helper() {
    let _signal_mask: Option<SignalMaskGuard> = SignalMaskGuard::block_all().ok();
    let mut notifier: MaskedGuard<'_, Notifier> = lock_masked(&NOTIFIER);
    end_exec(&mut notifier, pthread::pthread_self());
    let mut notifier: MaskedGuard<'_, Notifier> = reap_finished(notifier);
    if notifier.helper == Helper::Stopped && !executing(&notifier) && has_clients(&notifier) {
        // If it cannot start, the next timer that calls a function starts it.
        if let Ok(helper) = start_helper() {
            notifier.helper = Helper::Running(helper);
        }
    }
}

///
/// # Description
///
/// Locks the timers that call a function before the calling process is duplicated. This is the
/// `prepare` fork handler of the timers.
///
pub(crate) fn lock_for_fork() {
    crate::fork_handlers::lock_for_fork(&NOTIFIER);
}

///
/// # Description
///
/// Unlocks the timers that call a function in the parent. This is the `parent` fork handler of the
/// timers.
///
/// # Safety
///
/// [`lock_for_fork()`] must have locked the timers in the calling process.
///
pub(crate) unsafe fn unlock_after_fork() {
    // SAFETY: the caller guarantees that `lock_for_fork()` locked the timers.
    unsafe { crate::fork_handlers::unlock_after_fork(&NOTIFIER) };
}

///
/// # Description
///
/// Forgets the timers, the notifications, the helper threads and the `execv()` calls of the other
/// threads in the child, which has none of them, and unlocks the timers. The thread of the child
/// goes on with its own `execv()` calls, if a signal handler forked during one. This is the `child`
/// fork handler of the timers.
///
/// # Safety
///
/// [`lock_for_fork()`] must have locked the timers in the parent of the calling process.
///
pub(crate) unsafe fn reset_in_child() {
    // SAFETY: the caller guarantees that `lock_for_fork()` locked the timers in the parent, and the
    // child has a single thread.
    unsafe { crate::fork_handlers::unlock_after_fork(&NOTIFIER) };
    let me: pthread_t = pthread::pthread_self();
    let mut notifier: MutexGuard<'_, Notifier> = NOTIFIER.lock();
    notifier.helper = Helper::Stopped;
    notifier.finished = None;
    for exec in notifier.execs.iter_mut() {
        if exec.is_some_and(|exec| exec.thread != me) {
            *exec = None;
        }
    }
    notifier.timers = [None; TIMER_MAX];
    notifier.notices.clear();
    notifier.expected = 0;
}

/// Starts the helper thread, failing with [`ErrorCode::TryAgain`] if it cannot be created. The
/// helper is detached, so that a function that it calls cannot detach it: the library joins it.
fn start_helper() -> Result<pthread_t, Error> {
    let thread: pthread_t =
        pthread::pthread_create(helper, 0, USER_THREAD_STACK_SIZE).map_err(|_error| {
            ::syslog::warn!("start_helper(): failed to create the helper thread ({_error:?})");
            Error::new(ErrorCode::TryAgain, "failed to create the helper thread of timers")
        })?;
    // The helper calls no function before its creator, which holds the lock of the timers, is done.
    if let Err(_error) = pthread::pthread_detach(thread) {
        ::syslog::warn!("start_helper(): failed to detach the helper thread ({_error:?})");
    }
    Ok(thread)
}

/// Ends the wait of the helper once no timer that calls a function, and no notification, remains,
/// so that it finishes.
fn finish_if_idle(notifier: &Notifier) {
    if matches!(notifier.helper, Helper::Running(_)) && !has_clients(notifier) {
        if let Err(_error) = __kcall_timer_end_wait() {
            ::syslog::warn!("finish_if_idle(): failed to end the wait of the helper ({_error:?})");
        }
    }
}

/// Reports whether a timer that calls a function remains.
fn has_timers(notifier: &Notifier) -> bool {
    notifier.timers.iter().any(Option::is_some)
}

/// Reports whether the helper has something left to do: a timer that calls a function, or a
/// notification that the library queued or expects.
fn has_clients(notifier: &Notifier) -> bool {
    has_timers(notifier) || (notifier.expected != 0) || !notifier.notices.is_empty()
}

/// Reports whether an `execv()` call is in progress, during which no helper starts.
fn executing(notifier: &Notifier) -> bool {
    notifier.execs.iter().any(Option::is_some)
}

/// Records that the thread `me` begins an `execv()` call.
fn begin_exec(notifier: &mut Notifier, me: pthread_t) {
    let exec: Option<&mut Exec> = notifier
        .execs
        .iter_mut()
        .flatten()
        .find(|exec| exec.thread == me);
    match exec {
        Some(exec) => exec.depth = exec.depth.saturating_add(1),
        // A process has at most `MAX_THREADS` threads, so an entry is free.
        None => match notifier.execs.iter_mut().find(|exec| exec.is_none()) {
            Some(free) => {
                *free = Some(Exec {
                    thread: me,
                    depth: 1,
                })
            },
            None => ::syslog::warn!("begin_exec(): too many execv() calls in progress"),
        },
    }
}

/// Records that the thread `me` ends an `execv()` call that [`begin_exec()`] recorded.
fn end_exec(notifier: &mut Notifier, me: pthread_t) {
    let entry: Option<&mut Option<Exec>> = notifier
        .execs
        .iter_mut()
        .find(|exec| exec.is_some_and(|exec| exec.thread == me));
    if let Some(entry) = entry {
        *entry = entry.and_then(|exec| {
            let depth: usize = exec.depth.saturating_sub(1);
            (depth > 0).then_some(Exec { depth, ..exec })
        });
    }
}

/// Joins the helper that finished, unless another one runs or it is the caller (from a destructor
/// of thread-specific data), without the lock, so that it frees its thread before another starts.
/// The caller blocks signals until then, so that no handler sees it neither recorded nor joined.
fn reap_finished(mut notifier: MaskedGuard<'static, Notifier>) -> MaskedGuard<'static, Notifier> {
    let me: pthread_t = pthread::pthread_self();
    while notifier.helper == Helper::Stopped {
        let Some(finished) = notifier.finished.take_if(|finished| *finished != me) else {
            break;
        };
        drop(notifier);
        join(finished);
        notifier = lock_masked(&NOTIFIER);
    }
    notifier
}

/// Returns the entry of the timer `timer_id` in the table of `notifier`, if it names one.
fn slot(notifier: &mut Notifier, timer_id: u32) -> Option<&mut Option<ThreadTimer>> {
    let index: usize = usize::try_from(timer_id).ok()?.checked_sub(1)?;
    notifier.timers.get_mut(index)
}

/// Joins a helper that finished or is about to, through the kernel, as the helper is detached. Its
/// callers block signals, so that no handler runs.
fn join(thread: pthread_t) {
    if let Err(_error) = pthread::join_detached(thread) {
        ::syslog::warn!("join(): failed to join a helper thread ({_error:?})");
    }
}

/// Blocks every signal that the calling thread could catch.
fn block_signals() {
    let blocked: SigSet = !0;
    // SAFETY: `blocked` is a valid signal set, and no previous mask is requested.
    if let Err(_error) = unsafe { __kcall_sigprocmask(SIG_SETMASK, &blocked, ptr::null_mut()) } {
        ::syslog::warn!("block_signals(): failed to block signals ({_error:?})");
    }
}

/// Helper thread, which takes the notifications of the timers that call a function, and those that
/// the library queued, and calls their functions, until it finishes.
extern "C" fn helper(_arg: usize) -> usize {
    // No handler can run on the helper, which thus takes the lock of the timers directly, and the
    // helper never acts upon a cancellation request itself.
    block_signals();
    pthread::disable_cancellation();
    let me: pthread_t = pthread::pthread_self();
    // The helper that this one replaces stays recorded until it is joined (see `stop_helper()`).
    let finished: Option<pthread_t> = NOTIFIER.lock().finished;
    if let Some(finished) = finished {
        join(finished);
        NOTIFIER.lock().finished = None;
    }
    // The notifications that the library queued while no helper called them take their turn with
    // those of the timers, as if the helper was woken up, so that helpers that replace one another
    // cannot keep calling them first. A helper that has nothing to do finishes at once, as if its
    // wait ended.
    if !NOTIFIER.lock().notices.is_empty() {
        if let Err(_error) = __kcall_timer_wake() {
            ::syslog::warn!("helper(): failed to wake itself up ({_error:?})");
        }
    }
    let mut ended: bool = true;
    loop {
        if !keeps_running(me, ended) {
            break;
        }
        let mut value: sigval = sigval {
            sival_ptr: ptr::null_mut(),
        };
        ended = match __kcall_timer_wait(&mut value) {
            Ok(TimerWaitOutcome::Notified(timer_id)) => {
                // SAFETY: the kernel wrote the whole value, the cookie of the timer.
                let cookie: usize = unsafe { value.sival_ptr }.addr();
                if let Some(timer) = find_timer(timer_id, cookie) {
                    call(timer.function, timer.value);
                }
                false
            },
            // The library queued notifications. As no end of the wait follows the last of them,
            // the helper then finishes if it has nothing else to do, as if its wait ended.
            Ok(TimerWaitOutcome::Woken) => {
                call_notices(me);
                true
            },
            Ok(TimerWaitOutcome::Ended) => true,
            // No caught signal interrupts the wait, as all are blocked, but a retry is harmless.
            Err(error) if error.code == ErrorCode::Interrupted => false,
            // The next timer that calls a function starts another helper.
            Err(_error) => {
                ::syslog::error!("helper(): failed to wait for timer notifications ({_error:?})");
                finish(&mut NOTIFIER.lock(), me);
                break;
            },
        };
    }
    0
}

/// Returns the timer of a notification, unless the timer was deleted, which discards it.
fn find_timer(timer_id: u32, cookie: usize) -> Option<ThreadTimer> {
    let mut notifier: MutexGuard<'_, Notifier> = NOTIFIER.lock();
    slot(&mut notifier, timer_id)
        .and_then(|slot| *slot)
        .filter(|timer| timer.cookie == cookie)
}

/// Takes the oldest notification that the library queued, while `me` is the running helper.
fn take_notice(me: pthread_t) -> Option<Notice> {
    let mut notifier: MutexGuard<'_, Notifier> = NOTIFIER.lock();
    if notifier.helper != Helper::Running(me) {
        return None;
    }
    notifier.notices.pop_front()
}

/// Calls the functions of the notifications that the library queued by now, while `me` is the
/// running helper. Those that they queue meanwhile wait for the next wake-up of the helper, which
/// comes in its turn with the notifications of the timers.
fn call_notices(me: pthread_t) {
    let count: usize = NOTIFIER.lock().notices.len();
    for _ in 0..count {
        let Some(notice) = take_notice(me) else {
            break;
        };
        call(notice.function, notice.value);
    }
}

/// Calls `function` with `value` with the cancellation state of a new thread, then disables
/// cancellation and blocks every signal again, as the function may unblock some. If the function
/// calls `pthread_exit()`, or acts upon a cancellation request, a new helper takes over (see
/// [`hand_over()`]).
fn call(function: extern "C" fn(sigval), value: sigval) {
    pthread::pthread_cleanup_push(Some(hand_over), ptr::null_mut());
    pthread::reset_cancellation();
    function(value);
    pthread::disable_cancellation();
    pthread::pthread_cleanup_pop(false);
    block_signals();
}

/// Cleanup handler that runs if a function exits the helper thread, with `pthread_exit()` or by
/// acting upon a cancellation request, which then finishes: a new helper takes over and joins it,
/// unless `execv()` runs, which starts it if it fails. As the finishing helper holds a thread until
/// it terminates, it retries while no thread is left for the new one.
extern "C" fn hand_over(_arg: *mut c_void) {
    // The helper terminates, so no handler runs on it anymore, and it takes the lock directly.
    block_signals();
    let me: pthread_t = pthread::pthread_self();
    let mut delay: Duration = MIN_RETRY_DELAY;
    loop {
        {
            let mut notifier: MutexGuard<'_, Notifier> = NOTIFIER.lock();
            if notifier.helper != Helper::Running(me)
                || executing(&notifier)
                || !has_clients(&notifier)
            {
                finish(&mut notifier, me);
                return;
            }
            if let Ok(helper) = start_helper() {
                finish(&mut notifier, me);
                notifier.helper = Helper::Running(helper);
                return;
            }
        }
        if let Err(_error) = __kcall_sleep(delay, None) {
            ::syslog::warn!("hand_over(): failed to sleep ({_error:?})");
        }
        delay = cmp::min(delay.saturating_mul(2), MAX_RETRY_DELAY);
    }
}

/// Reports whether the helper thread `me` goes on once it took a notification of a timer, or once
/// its wait `ended`, which includes a wake-up once it called the notifications that the library
/// queued. It finishes once `execv()` stopped it and its wait ended, once nothing is left for it to
/// do, and if it is a copy that a function that forked left in a child of `fork()`.
fn keeps_running(me: pthread_t, ended: bool) -> bool {
    let mut notifier: MutexGuard<'_, Notifier> = NOTIFIER.lock();
    match notifier.helper {
        Helper::Running(helper) if helper == me => {
            !(ended && !has_clients(&notifier) && finish(&mut notifier, me))
        },
        Helper::Stopping(helper) if helper == me => !ended,
        _ => false,
    }
}

/// Records that the running helper `me` finishes by itself, so that the next helper, or `execv()`,
/// joins it. Returns whether `me` is the running helper.
fn finish(notifier: &mut Notifier, me: pthread_t) -> bool {
    if notifier.helper != Helper::Running(me) {
        return false;
    }
    notifier.helper = Helper::Stopped;
    notifier.finished = Some(me);
    true
}
