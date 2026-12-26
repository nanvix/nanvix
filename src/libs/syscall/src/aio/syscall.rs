// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Asynchronous I/O, which a worker thread of the C library runs.
//!
//! `aio_read()` and `aio_write()` queue the request that a control block describes, and a worker
//! thread runs the requests of the process one at a time, in the order in which they were queued,
//! so a request that waits, such as a read from an empty pipe, delays the requests behind it. The
//! worker reads with `pread()` and writes with `pwrite()`, or with `read()` and `write()` on a
//! descriptor that cannot seek (`ESPIPE`), which ignores the offset of the request, and it writes
//! with `write()` to a descriptor opened with `O_APPEND`, so that the writes append in the order of
//! their requests. It then stores the return status and the error status of the request in its
//! control block, from which `aio_return()` and `aio_error()` read them without taking any lock, so
//! that they are async-signal-safe, as POSIX requires.
//!
//! A request that finds no worker running starts one, and the worker exits once it emptied the
//! queue, so that a process keeps no thread for asynchronous I/O while it has no request in
//! progress. A worker that exited still holds its thread until it is joined, so the next request
//! that starts a worker joins it first, and so does `exec()`. The threads that join a worker, or
//! queue a request, block the signals that they could catch meanwhile, so that an `exec()` that a
//! handler calls finds the worker, and the worker blocks them for its whole life, so that no handler
//! of the application runs on it, and the signals that target the process go to the threads of the
//! application.
//!
//! `aio_suspend()` and `close()` check whether the requests that they wait for completed at
//! intervals that grow from [`POLL_MIN`] to [`POLL_MAX`], and sleep in between, as the kernel
//! provides no other wait that a caught signal interrupts: a condition variable would have to be
//! waited for with the signals blocked, as a handler that waits too would otherwise deadlock on its
//! mutex. They hold no lock while they sleep, so the handlers of caught signals run, and interrupt
//! the waits of `aio_suspend()`, which is async-signal-safe.
//!
//! `aio_cancel()` cancels the requests that are queued, which complete with `ECANCELED`, but not
//! the request that the worker runs, which it reports as `AIO_NOTCANCELED`. `close()`, and `dup2()`
//! and `dup3()`, which close their target, cancel the queued requests on the descriptor in the same
//! way, and then wait until the worker completed the request that it runs on the descriptor, if any,
//! so that no request reaches the file that a later `open()` gives the same descriptor. A request
//! that another thread queues on the descriptor while it closes is not ended, as using a descriptor
//! that another thread closes is a race of the application, also with `read()` and `write()`: the
//! request runs once the descriptor is closed, and fails with `EBADF`, unless its number was reused.
//!
//! - The child of `fork()` has no request in progress and no worker. The copies of the control
//!   blocks of the requests that were in progress in its parent stay in progress in the child, as
//!   POSIX leaves them undefined there.
//! - The kernel replaces the image of a process with a single thread only, so `exec()` first waits
//!   until the worker ran every request and exited, before it writes back the shared mappings of
//!   files and reads the executable, which the requests may change. A request that never completes,
//!   such as a read from a pipe that its writers leave empty, thus blocks `exec()`, and `close()` on
//!   its descriptor.
//! - When the process exits, the requests in progress are dropped, and the request that the worker
//!   runs completes or not, as POSIX allows.
//!
//! A process has at most `AIO_MAX` requests in progress, and further ones fail with `EAGAIN`. The
//! completions are not notified: only `SIGEV_NONE` is supported.

//==================================================================================================
// Imports
//==================================================================================================

use crate::rpc::SignalMaskGuard;
use ::alloc::collections::VecDeque;
use ::config::{
    fds::MAX_OPEN_FDS,
    memory_layout::USER_THREAD_STACK_SIZE,
};
use ::core::{
    ptr,
    slice,
    sync::atomic::{
        AtomicI32,
        AtomicU32,
        AtomicUsize,
        Ordering,
    },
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
    kcall::pm::{
        __kcall_getmonotonic,
        __kcall_sigcheckpoint,
        __kcall_sleep,
    },
    time::{
        SystemTime,
        NANOSECONDS_PER_SECOND,
    },
};
use ::sysapi::{
    aio::{
        aiocb,
        AIO_ALLDONE,
        AIO_CANCELED,
        AIO_NOTCANCELED,
    },
    fcntl::{
        file_control_request::F_GETFL,
        file_status_flags::O_APPEND,
    },
    ffi::{
        c_int,
        c_void,
    },
    limits::AIO_MAX,
    signal::SIGEV_NONE,
    sys_resource::{
        rlim_t,
        rlimit,
        RLIMIT_NOFILE,
    },
    sys_types::{
        c_size_t,
        c_ssize_t,
        off_t,
        pthread_t,
    },
    time::timespec,
    unistd::file_seek::SEEK_CUR,
};

//==================================================================================================
// Constants
//==================================================================================================

/// State of a control block whose request is queued, or run by the worker.
const STATE_IN_PROGRESS: c_int = 1;

/// State of a control block whose request completed, and whose return status `aio_return()` did not
/// retrieve yet.
const STATE_COMPLETED: c_int = 2;

/// State of a control block whose request completed, and whose return status `aio_return()`
/// retrieved. A control block in another state, such as one whose private members are zero,
/// describes no request.
const STATE_RETURNED: c_int = 3;

/// Value of [`WORKER`] when no worker is left to join.
const NO_WORKER: pthread_t = pthread_t::MAX;

/// Shortest interval at which a thread that waits for requests checks whether they completed.
const POLL_MIN: Duration = Duration::from_millis(1);

/// Longest interval at which a thread that waits for requests checks whether they completed.
const POLL_MAX: Duration = Duration::from_millis(10);

//==================================================================================================
// Structures
//==================================================================================================

/// Operation of a request.
#[derive(Clone, Copy)]
enum Operation {
    /// Read into the buffer.
    Read,
    /// Write from the buffer.
    Write,
}

/// Request that a control block describes, as it was queued.
#[derive(Clone, Copy)]
struct Request {
    /// Control block, which receives the status of the request.
    control: *mut aiocb,
    /// Operation of the request.
    operation: Operation,
    /// File descriptor.
    fildes: c_int,
    /// File offset.
    offset: off_t,
    /// Location of the buffer.
    buffer: *mut u8,
    /// Length of the transfer, in bytes.
    length: usize,
}

/// Requests in progress.
struct Requests {
    /// Requests that wait for the worker, in the order in which they were queued.
    queue: VecDeque<Request>,
    /// Request that the worker runs, if any.
    current: Option<Request>,
    /// Whether a worker runs the requests. It stops once the queue is empty.
    running: bool,
}

/// Outcome of [`cancel()`].
struct Cancellation {
    /// Whether some requests were canceled.
    canceled: bool,
    /// Whether the worker runs a request that was to be canceled, which it cannot cancel.
    running: bool,
}

//==================================================================================================
// Global Variables
//==================================================================================================

/// Requests in progress. `fork()` takes the lock, so the threads that hold it block the signals that
/// they could catch, as `crate::fork_handlers::lock_masked()` does, and the worker blocks them for
/// its whole life.
static REQUESTS: Mutex<Requests> = Mutex::new(Requests {
    queue: VecDeque::new(),
    current: None,
    running: false,
});

/// Number of requests in progress: queued, or run by the worker. Only the threads that hold the lock
/// of the requests change it, and they lower it with release ordering once they completed the
/// requests. `close()`, `dup2()`, and `dup3()` read it with acquire ordering, without the lock, to
/// return at once while no request is in progress, so they observe the completions.
static IN_PROGRESS: AtomicUsize = AtomicUsize::new(0);

/// Worker that runs, or that exited and that no thread joined yet, or [`NO_WORKER`]. The thread that
/// swaps a worker out of it joins the worker.
static WORKER: AtomicU32 = AtomicU32::new(NO_WORKER);

//==================================================================================================
// Implementations
//==================================================================================================

impl Request {
    /// Reads and checks the request of `operation` that the control block `control` describes.
    ///
    /// # Safety
    ///
    /// `control` must be null or point to a control block whose members that the request uses are
    /// set: the descriptor, the offset, the buffer, the length, the priority offset, and the method
    /// of the notification.
    unsafe fn read(control: *mut aiocb, operation: Operation) -> Result<Self, Error> {
        if control.is_null() {
            return Err(invalid("control block is null"));
        }

        // A caller may leave unset the members that the request does not use, such as the operation
        // of `lio_listio()` and the members of a `SIGEV_NONE` notification other than its method, so
        // read the members that it uses without forming a reference to the control block.
        // SAFETY: the caller guarantees that `control` points to a control block whose members that
        // the request uses are set.
        let (fildes, offset, buffer, length, reqprio, notify): (
            c_int,
            off_t,
            *mut c_void,
            usize,
            c_int,
            c_int,
        ) = unsafe {
            (
                ptr::addr_of!((*control).aio_fildes).read(),
                ptr::addr_of!((*control).aio_offset).read(),
                ptr::addr_of!((*control).aio_buf).read(),
                ptr::addr_of!((*control).aio_nbytes).read(),
                ptr::addr_of!((*control).aio_reqprio).read(),
                ptr::addr_of!((*control).aio_sigevent.sigev_notify).read(),
            )
        };

        // TODO (#3516): notify completions with `SIGEV_SIGNAL` and `SIGEV_THREAD`.
        if notify != SIGEV_NONE {
            return Err(invalid("notification is not supported"));
        }
        // Requests are not prioritized, so a valid priority offset has no effect.
        if reqprio < 0 {
            return Err(invalid("priority offset is negative"));
        }
        // The return status of a request reports the number of bytes that it transferred.
        if c_ssize_t::try_from(length).is_err() {
            return Err(invalid("length exceeds SSIZE_MAX"));
        }
        if buffer.is_null() && (length != 0) {
            return Err(invalid("buffer is null"));
        }

        Ok(Self {
            control,
            operation,
            fildes,
            offset,
            buffer: buffer.cast::<u8>(),
            length,
        })
    }

    /// Runs the request on behalf of the worker, and returns the number of bytes transferred.
    ///
    /// # Safety
    ///
    /// The buffer of the request must be valid for the transfer until the call returns.
    unsafe fn run(&self) -> Result<c_size_t, Error> {
        // A descriptor that cannot seek, such as a pipe, ignores the offset of the request. An empty
        // request goes on too, so that it checks the descriptor as `read()` and `write()` do.
        let seekable: bool = super::seekable(crate::unistd::lseek(self.fildes, 0, SEEK_CUR))?;
        let positional: bool = match self.operation {
            // A description opened with `O_APPEND` appends every write.
            Operation::Write if seekable => !appends(self.fildes)?,
            _ => seekable,
        };

        // SAFETY: the caller guarantees that the buffer is valid for the transfer.
        unsafe {
            match (self.operation, positional) {
                (Operation::Read, true) => {
                    crate::unistd::pread_raw(self.fildes, self.buffer, self.length, self.offset)
                },
                (Operation::Read, false) => {
                    crate::unistd::read_raw(self.fildes, self.buffer, self.length)
                },
                (Operation::Write, true) => {
                    crate::unistd::pwrite_raw(self.fildes, self.buffer, self.length, self.offset)
                },
                (Operation::Write, false) => {
                    crate::unistd::write_raw(self.fildes, self.buffer, self.length)
                },
            }
        }
    }

    /// Stores `result`, the result of the request, in its control block, which completes it.
    ///
    /// # Safety
    ///
    /// The control block of the request must be valid, and no other thread may complete the request.
    unsafe fn complete(&self, result: Result<c_size_t, Error>) {
        let (return_value, error_code): (c_ssize_t, c_int) = match result {
            // The length of a request does not exceed `SSIZE_MAX` (see `read()`), so neither does
            // the number of bytes that it transferred.
            Ok(count) => c_ssize_t::try_from(count)
                .map_or((-1, ErrorCode::ValueOverflow.get()), |count| (count, 0)),
            Err(error) => (-1, error.code.get()),
        };
        // SAFETY: the caller guarantees that the control block is valid. Its owner reads the status
        // once it observes the completion, which the release ordering publishes after the status.
        unsafe {
            ptr::addr_of_mut!((*self.control).__return_value).write(return_value);
            ptr::addr_of_mut!((*self.control).__error_code).write(error_code);
            state(self.control).store(STATE_COMPLETED, Ordering::Release);
        }
    }
}

//==================================================================================================
// Trait Implementations
//==================================================================================================

// SAFETY: the application keeps the control block and the buffer of a request valid, and does not
// access them, until the request completes, as POSIX requires. Meanwhile, only the worker accesses
// them, so a request may move to the worker.
unsafe impl Send for Request {}

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Queues the asynchronous read that the control block `control` describes, at its offset if its
/// descriptor can seek. It fails with [`ErrorCode::InvalidArgument`] if `control` is null, if the
/// notification of the request is not `SIGEV_NONE`, if its priority offset is negative, if its
/// length exceeds `SSIZE_MAX`, or if its buffer is null and its length is not zero, and with
/// [`ErrorCode::TryAgain`] if the process has `AIO_MAX` requests in progress already, or if the
/// worker cannot start.
///
/// # Safety
///
/// `control` must be null or point to a control block whose descriptor, offset, buffer, length,
/// priority offset, and method of notification are set. The control block and the buffer must stay
/// valid, and unused, until the request completes.
pub unsafe fn aio_read(control: *mut aiocb) -> Result<(), Error> {
    // SAFETY: the caller guarantees the requirements of `submit()`.
    unsafe { submit(control, Operation::Read) }
}

/// Queues the asynchronous write that the control block `control` describes, at its offset if its
/// descriptor can seek and its open file description does not append writes (`O_APPEND`). It fails
/// as [`aio_read()`] does.
///
/// # Safety
///
/// The requirements of [`aio_read()`].
pub unsafe fn aio_write(control: *mut aiocb) -> Result<(), Error> {
    // SAFETY: the caller guarantees the requirements of `submit()`.
    unsafe { submit(control, Operation::Write) }
}

/// Returns the error status of the request of the control block `control`: `EINPROGRESS` until it
/// completes, and then zero, or the error that it failed with. It fails with
/// [`ErrorCode::InvalidArgument`] if `control` is null, or describes no request. It takes no lock,
/// so it is async-signal-safe.
///
/// # Safety
///
/// `control` must be null or point to a valid control block.
pub unsafe fn aio_error(control: *const aiocb) -> Result<c_int, Error> {
    if control.is_null() {
        return Err(invalid("control block is null"));
    }
    // SAFETY: the caller guarantees that `control` points to a valid control block.
    match unsafe { state(control) }.load(Ordering::Acquire) {
        STATE_IN_PROGRESS => Ok(ErrorCode::OperationInProgress.get()),
        // SAFETY: the worker stored the error status before it published the completion, which the
        // acquire ordering observed.
        STATE_COMPLETED | STATE_RETURNED => {
            Ok(unsafe { ptr::addr_of!((*control).__error_code).read() })
        },
        _ => Err(invalid("control block describes no request")),
    }
}

/// Returns the return status of the request of the control block `control` once it completed: the
/// value that `read()` or `write()` would have returned. It retrieves the return status of a request
/// once, after which [`aio_error()`] still returns its error status, and it fails with
/// [`ErrorCode::InvalidArgument`] if `control` is null, describes no request, or describes a request
/// that is in progress, or whose return status was retrieved already. It takes no lock, so it is
/// async-signal-safe.
///
/// # Safety
///
/// `control` must be null or point to a valid control block.
pub unsafe fn aio_return(control: *mut aiocb) -> Result<c_ssize_t, Error> {
    if control.is_null() {
        return Err(invalid("control block is null"));
    }
    // SAFETY: the caller guarantees that `control` points to a valid control block.
    let state: &AtomicI32 = unsafe { state(control) };
    if state.load(Ordering::Acquire) != STATE_COMPLETED {
        return Err(invalid("control block has no return status to retrieve"));
    }
    // SAFETY: the worker stored the return status before it published the completion, which the
    // acquire ordering observed.
    let return_value: c_ssize_t = unsafe { ptr::addr_of!((*control).__return_value).read() };
    // Only one call retrieves the return status, even if two threads race.
    state
        .compare_exchange(STATE_COMPLETED, STATE_RETURNED, Ordering::AcqRel, Ordering::Relaxed)
        .map_err(|_| invalid("return status was retrieved already"))?;
    Ok(return_value)
}

/// Waits until one of the requests of the control blocks of `list`, which has `nent` entries,
/// completed, or until the monotonic clock measured `timeout`, unless it is null. It returns at once
/// if one of them, null entries aside, is not in progress, or if none is listed. It fails with
/// [`ErrorCode::TryAgain`] once the timeout passed, with [`ErrorCode::Interrupted`] once the handler
/// of a caught signal ran on the calling thread, and with [`ErrorCode::InvalidArgument`] if `nent`
/// is negative, if `list` is null and `nent` is not zero, or if `timeout` is invalid. It takes no
/// lock, so it is async-signal-safe.
///
/// # Safety
///
/// `list` must be null or point to `nent` entries, each of which is null or points to a valid
/// control block, and `timeout` must be null or point to a valid time interval.
pub unsafe fn aio_suspend(
    list: *const *const aiocb,
    nent: c_int,
    timeout: *const timespec,
) -> Result<(), Error> {
    // SAFETY: the caller guarantees that `list` is null or points to `nent` entries.
    let entries: &[*const aiocb] = unsafe { entries(list, nent) }?;
    // A handler may run on return from any kernel call, so take the epoch of the handlers that ran
    // on this thread first, which the kernel reports from before its own return.
    let epoch: u32 = __kcall_sigcheckpoint(None, None)?;
    let deadline: Option<SystemTime> = if timeout.is_null() {
        None
    } else {
        // SAFETY: the caller guarantees that `timeout` points to a valid time interval.
        let timeout: timespec = unsafe { timeout.read() };
        let interval: Duration =
            match (u64::try_from(timeout.tv_sec), u32::try_from(timeout.tv_nsec)) {
                (Ok(seconds), Ok(nanoseconds)) if nanoseconds < NANOSECONDS_PER_SECOND => {
                    Duration::new(seconds, nanoseconds)
                },
                _ => return Err(invalid("timeout is invalid")),
            };
        let mut now: SystemTime = SystemTime::default();
        __kcall_getmonotonic(&mut now)?;
        // The clock never reaches a deadline beyond its range.
        now.checked_add_duration(&interval)
    };

    let done = || {
        let mut listed: bool = false;
        for &control in entries.iter().filter(|control| !control.is_null()) {
            // SAFETY: the caller guarantees that a non-null entry points to a valid control block.
            if unsafe { state(control) }.load(Ordering::Acquire) != STATE_IN_PROGRESS {
                return true;
            }
            listed = true;
        }
        // No request is in progress to wait for.
        !listed
    };
    wait_until(done, deadline, Some(epoch)).map_err(|error| match error.code {
        ErrorCode::OperationTimedOut => {
            Error::new(ErrorCode::TryAgain, "no request completed before the timeout")
        },
        _ => error,
    })
}

/// Cancels the queued requests on the descriptor `fildes`, or only the request of the control block
/// `control` unless it is null, which then complete with `ECANCELED`. It returns `AIO_NOTCANCELED`
/// if the worker runs one of these requests, which it cannot cancel, `AIO_CANCELED` if it canceled
/// them all, and `AIO_ALLDONE` if none was in progress. It fails with [`ErrorCode::BadFile`] if
/// `fildes` is not open, and with [`ErrorCode::InvalidArgument`] if `control` is not null and
/// describes a request on another descriptor.
///
/// # Safety
///
/// `control` must be null or point to a control block whose descriptor is set.
pub unsafe fn aio_cancel(fildes: c_int, control: *mut aiocb) -> Result<c_int, Error> {
    // The descriptor must be open, even if no request is on it.
    if crate::fdtable::resolve_result(fildes)?.is_none() {
        let reason: &str = "descriptor is not open";
        ::syslog::warn!("aio_cancel(): {reason} (fildes={fildes})");
        return Err(Error::new(ErrorCode::BadFile, reason));
    }
    if !control.is_null() {
        // SAFETY: the caller guarantees that `control` points to a control block whose descriptor
        // is set.
        let target: c_int = unsafe { ptr::addr_of!((*control).aio_fildes).read() };
        if target != fildes {
            return Err(invalid("control block describes a request on another descriptor"));
        }
    }

    let cancellation: Cancellation = cancel(fildes, control);
    Ok(if cancellation.running {
        AIO_NOTCANCELED
    } else if cancellation.canceled {
        AIO_CANCELED
    } else {
        AIO_ALLDONE
    })
}

/// Ends the requests on the descriptor `fd`, which `close()` is about to close: cancels the queued
/// ones, and waits until the worker completed the one that it runs on the descriptor, if any, so
/// that no request reaches the file that a later `open()` gives the same descriptor. The handlers
/// of caught signals run meanwhile, but do not end the wait.
pub(crate) fn end_requests(fd: c_int) {
    // TODO (#3883): end the requests that other threads queue on the descriptor while it closes.
    // Keep `close()` fast while no request is in progress.
    if IN_PROGRESS.load(Ordering::Acquire) == 0 {
        return;
    }
    // Cancel again the requests that other threads queue meanwhile on the descriptor.
    while cancel(fd, ptr::null()).running {
        let left = || {
            // `fork()` takes the lock of the requests.
            let _signal_mask: Option<SignalMaskGuard> = block_signals("end_requests");
            let requests: MutexGuard<'_, Requests> = REQUESTS.lock();
            requests.current.is_none_or(|request| request.fildes != fd)
        };
        if let Err(_error) = wait_until(left, None, None) {
            ::syslog::warn!(
                "end_requests(): failed to wait for request (fd={fd}, error={_error:?})"
            );
            return;
        }
    }
}

/// Ends the requests on the descriptor `newfd`, as [`end_requests()`] does, before `dup2()` or
/// `dup3()` makes it a duplicate of `oldfd`, which closes it, unless `newfd` is `oldfd`. While
/// requests are in progress, it fails with [`ErrorCode::BadFile`], as `dup2()` and `dup3()` do,
/// without ending them, if `oldfd` is not open, or if `newfd` is not a descriptor that the process
/// may allocate, so that `dup2()` and `dup3()` fail without forwarding the duplication.
///
/// # Errors
///
/// [`ErrorCode::BadFile`] as above, and the errors of resolving `oldfd`, and of getting the limits
/// on open files.
pub(crate) fn end_requests_for_dup(oldfd: c_int, newfd: c_int) -> Result<(), Error> {
    if (oldfd == newfd) || (IN_PROGRESS.load(Ordering::Acquire) == 0) {
        return Ok(());
    }
    if crate::fdtable::resolve_result(oldfd)?.is_none() {
        let reason: &str = "source descriptor is not open";
        ::syslog::warn!("end_requests_for_dup(): {reason} (oldfd={oldfd})");
        return Err(Error::new(ErrorCode::BadFile, reason));
    }
    // The VFS daemon bounds the descriptors that the process may allocate in the same way.
    let limits: rlimit = crate::sys::resource::getrlimit(RLIMIT_NOFILE)?;
    let bound: rlim_t =
        rlim_t::try_from(MAX_OPEN_FDS).map_or(limits.rlim_cur, |max| limits.rlim_cur.min(max));
    if !rlim_t::try_from(newfd).is_ok_and(|newfd| newfd < bound) {
        let reason: &str = "target descriptor is out of range";
        ::syslog::warn!("end_requests_for_dup(): {reason} (newfd={newfd})");
        return Err(Error::new(ErrorCode::BadFile, reason));
    }
    end_requests(newfd);
    Ok(())
}

/// Waits until the worker ran every request in progress and exited. The kernel replaces the image of
/// a process with a single thread only, so `exec()` calls it before it writes back the shared
/// mappings of files and reads the executable, which the requests may change.
pub(crate) fn drain_for_exec() {
    if WORKER.load(Ordering::Relaxed) == NO_WORKER {
        return;
    }
    // A handler that called `exec()` while this thread owns the worker would miss it.
    let _signal_mask: Option<SignalMaskGuard> = block_signals("drain_for_exec");
    join(WORKER.swap(NO_WORKER, Ordering::Relaxed));
}

/// Locks the requests before the calling process is duplicated. This is the `prepare` fork handler
/// of the requests.
pub(crate) fn lock_for_fork() {
    crate::fork_handlers::lock_for_fork(&REQUESTS);
}

/// Unlocks the requests in the parent. This is the `parent` fork handler of the requests.
///
/// # Safety
///
/// [`lock_for_fork()`] must have locked the requests of the calling process.
pub(crate) unsafe fn unlock_in_parent() {
    // SAFETY: the caller guarantees that `lock_for_fork()` locked the requests.
    unsafe { crate::fork_handlers::unlock_after_fork(&REQUESTS) };
}

/// Unlocks the requests in a child that `fork()` created, and drops the requests of the parent,
/// which the child does not run, and its worker, which does not exist in the child. This is the
/// `child` fork handler of the requests.
///
/// # Safety
///
/// The calling process must be a child, which has a single thread, of a process whose thread that
/// called `fork()` locked the requests with [`lock_for_fork()`].
pub(crate) unsafe fn unlock_in_child() {
    // SAFETY: the caller guarantees that `lock_for_fork()` locked the requests in the parent.
    unsafe { crate::fork_handlers::unlock_after_fork(&REQUESTS) };
    // `fork()` blocks the signals that the calling thread could catch until it runs this handler.
    let mut requests: MutexGuard<'_, Requests> = REQUESTS.lock();
    requests.queue.clear();
    requests.current = None;
    requests.running = false;
    IN_PROGRESS.store(0, Ordering::Relaxed);
    WORKER.store(NO_WORKER, Ordering::Relaxed);
}

/// Queues the request of `operation` that the control block `control` describes, and starts a
/// worker if none runs.
///
/// # Safety
///
/// The requirements of [`aio_read()`].
unsafe fn submit(control: *mut aiocb, operation: Operation) -> Result<(), Error> {
    // SAFETY: the caller guarantees the requirements of `Request::read()`.
    let request: Request = unsafe { Request::read(control, operation) }?;

    // The handlers of this thread stay blocked until the request is queued: `fork()` takes the lock
    // of the requests, and an `exec()` would miss a worker that this thread owns.
    let _signal_mask: Option<SignalMaskGuard> = block_signals("submit");
    loop {
        let previous: pthread_t = {
            let mut requests: MutexGuard<'_, Requests> = REQUESTS.lock();
            let in_progress: usize = IN_PROGRESS.load(Ordering::Relaxed);
            if in_progress >= AIO_MAX {
                let reason: &str = "too many requests in progress";
                ::syslog::warn!("submit(): {reason} (in_progress={in_progress})");
                return Err(Error::new(ErrorCode::TryAgain, reason));
            }
            // Make room for the request first, so that queueing it cannot fail once a worker runs.
            if let Err(_error) = requests.queue.try_reserve(1) {
                let reason: &str = "cannot queue request";
                ::syslog::warn!("submit(): {reason} ({_error:?})");
                return Err(Error::new(ErrorCode::TryAgain, reason));
            }
            // A worker that stopped holds its thread until it is joined, which a new worker may
            // need, so the previous worker is joined before the next one starts.
            let previous: pthread_t = if requests.running {
                NO_WORKER
            } else {
                WORKER.swap(NO_WORKER, Ordering::Relaxed)
            };
            if previous == NO_WORKER {
                if !requests.running {
                    start_worker()?;
                    requests.running = true;
                }
                // The worker takes the request only once this thread releases the lock, so the
                // request is in progress before the worker can complete it.
                // SAFETY: the caller guarantees that `control` points to a valid control block.
                unsafe { state(control) }.store(STATE_IN_PROGRESS, Ordering::Relaxed);
                requests.queue.push_back(request);
                IN_PROGRESS.store(in_progress + 1, Ordering::Relaxed);
                return Ok(());
            }
            previous
        };
        // Join it once the lock is released, so that other threads do not wait for it to exit.
        join(previous);
    }
}

/// Cancels the queued requests on the descriptor `fildes`, or only the request of the control block
/// `control` unless it is null, which complete with `ECANCELED`, and reports whether the worker runs
/// one of these requests.
fn cancel(fildes: c_int, control: *const aiocb) -> Cancellation {
    let selected = |request: &Request| {
        (request.fildes == fildes)
            && (control.is_null() || (request.control.cast_const() == control))
    };
    // `fork()` takes the lock of the requests.
    let _signal_mask: Option<SignalMaskGuard> = block_signals("cancel");
    let mut requests: MutexGuard<'_, Requests> = REQUESTS.lock();
    let queued: usize = requests.queue.len();
    requests.queue.retain(|request| {
        if !selected(request) {
            return true;
        }
        let error: Error = Error::new(ErrorCode::OperationCanceled, "request was canceled");
        // SAFETY: the application keeps the control block of a request valid until the request
        // completes, and only the worker completes the requests, once it dequeued them.
        unsafe { request.complete(Err(error)) };
        false
    });
    let canceled: usize = queued - requests.queue.len();
    // The release ordering publishes the completions above before the count drops.
    let in_progress: usize = IN_PROGRESS.load(Ordering::Relaxed);
    IN_PROGRESS.store(in_progress.saturating_sub(canceled), Ordering::Release);
    Cancellation {
        canceled: canceled != 0,
        running: requests.current.as_ref().is_some_and(selected),
    }
}

/// Starts a worker, on behalf of a thread that holds the lock of the requests while no worker runs
/// and none is left to join. It fails with [`ErrorCode::TryAgain`] if the worker cannot be created.
fn start_worker() -> Result<(), Error> {
    match crate::pthread::pthread_create(run_worker, 0, USER_THREAD_STACK_SIZE) {
        Ok(worker) => {
            WORKER.store(worker, Ordering::Relaxed);
            Ok(())
        },
        Err(error) => {
            let reason: &str = "cannot start worker";
            ::syslog::warn!("start_worker(): {reason} ({error:?})");
            Err(Error::new(ErrorCode::TryAgain, reason))
        },
    }
}

/// Runs the queued requests one at a time, and exits once the queue is empty. This is the start
/// routine of the worker.
extern "C" fn run_worker(_arg: usize) -> usize {
    // The worker started with the signals that it could catch blocked, as its creator blocked them.
    // Keep them blocked for its whole life, so it takes the lock of the requests without blocking
    // them again.
    ::core::mem::forget(block_signals("run_worker"));

    let mut finished: Option<(Request, Result<c_size_t, Error>)> = None;
    loop {
        let request: Request = {
            let mut requests: MutexGuard<'_, Requests> = REQUESTS.lock();
            if let Some((request, result)) = finished.take() {
                // SAFETY: the application keeps the control block of a request valid until the
                // request completes, and only the worker completes the request that it ran.
                unsafe { request.complete(result) };
                // The release ordering publishes the completion before the count drops, as
                // `close()` reads the count without the lock.
                let in_progress: usize = IN_PROGRESS.load(Ordering::Relaxed);
                IN_PROGRESS.store(in_progress.saturating_sub(1), Ordering::Release);
            }
            requests.current = requests.queue.pop_front();
            let Some(request) = requests.current else {
                requests.running = false;
                return 0;
            };
            request
        };
        // SAFETY: the application keeps the buffer of a request valid until the request completes.
        finished = Some((request, unsafe { request.run() }));
    }
}

/// Waits until `done()` holds, which the calling thread checks at intervals that grow from
/// [`POLL_MIN`] to [`POLL_MAX`], and until the monotonic clock reaches `deadline`, if any. It holds
/// no lock while it sleeps, so the handlers of caught signals run.
///
/// # Errors
///
/// - [`ErrorCode::Interrupted`]: `since` is the epoch of the handlers of caught signals that ran on
///   the calling thread, as `__kcall_sigcheckpoint()` returned it, and a handler ran since.
/// - [`ErrorCode::OperationTimedOut`]: the monotonic clock reached `deadline`.
fn wait_until(
    done: impl Fn() -> bool,
    deadline: Option<SystemTime>,
    since: Option<u32>,
) -> Result<(), Error> {
    // The epoch of the calling thread tells whether the handler of a caught signal ran since.
    let interrupted = || -> Result<bool, Error> {
        match since {
            Some(epoch) => Ok(__kcall_sigcheckpoint(None, None)? != epoch),
            None => Ok(false),
        }
    };
    let mut interval: Duration = POLL_MIN;
    while !done() {
        if interrupted()? {
            return Err(Error::new(ErrorCode::Interrupted, "handler of caught signal ran"));
        }
        let mut sleep: Duration = interval;
        if let Some(deadline) = deadline {
            let mut now: SystemTime = SystemTime::default();
            __kcall_getmonotonic(&mut now)?;
            match deadline.checked_sub(&now) {
                Ok(left) if !left.is_zero() => sleep = sleep.min(left),
                // A request may have completed, or a handler run, since the checks above.
                _ if done() => return Ok(()),
                _ if interrupted()? => {
                    return Err(Error::new(ErrorCode::Interrupted, "handler of caught signal ran"));
                },
                _ => return Err(Error::new(ErrorCode::OperationTimedOut, "deadline passed")),
            }
        }
        let slept: Result<(), Error> = __kcall_sleep(sleep, None);
        if slept
            .as_ref()
            .is_err_and(|error| error.code != ErrorCode::Interrupted)
        {
            return slept;
        }
        interval = interval.saturating_mul(2).min(POLL_MAX);
    }
    Ok(())
}

/// Joins `worker` unless it is [`NO_WORKER`], which waits until it emptied the queue and exited.
fn join(worker: pthread_t) {
    if worker == NO_WORKER {
        return;
    }
    loop {
        match crate::pthread::pthread_join(worker) {
            Ok(_retval) => return,
            // A signal interrupted the wait, so wait again.
            Err(error) if error.code == ErrorCode::Interrupted => continue,
            Err(_error) => {
                ::syslog::warn!("join(): failed to join worker {worker:?} ({_error:?})");
                return;
            },
        }
    }
}

/// Returns the entries of `list`, which has `nent` entries. It fails with
/// [`ErrorCode::InvalidArgument`] if `nent` is negative, or if `list` is null and `nent` is not zero.
///
/// # Safety
///
/// `list` must be null or point to `nent` entries, which stay valid for `'a`.
unsafe fn entries<'a, T>(list: *const T, nent: c_int) -> Result<&'a [T], Error> {
    let count: usize = usize::try_from(nent).map_err(|_| invalid("list length is negative"))?;
    if count == 0 {
        return Ok(&[]);
    }
    if list.is_null() {
        return Err(invalid("list is null"));
    }
    // SAFETY: the caller guarantees that `list` points to `nent` entries, which stay valid for `'a`.
    Ok(unsafe { slice::from_raw_parts(list, count) })
}

/// Returns whether the open file description of the descriptor `fd` appends writes (`O_APPEND`).
fn appends(fd: c_int) -> Result<bool, Error> {
    let flags: c_int = crate::fcntl::fcntl(fd, F_GETFL, None)?;
    Ok((flags & O_APPEND) != 0)
}

/// Blocks the signals that the calling thread could catch, on behalf of `function`, until the
/// returned guard is dropped, or returns `None` if they could not be blocked.
fn block_signals(function: &str) -> Option<SignalMaskGuard> {
    SignalMaskGuard::block_all()
        .map_err(|_error| ::syslog::warn!("{function}(): failed to block signals ({_error:?})"))
        .ok()
}

/// Returns the state of the control block `control`, which atomic accesses change.
///
/// # Safety
///
/// `control` must point to a control block that stays valid for `'a`.
unsafe fn state<'a>(control: *const aiocb) -> &'a AtomicI32 {
    // SAFETY: the caller guarantees that `control` points to a valid control block, whose state is
    // a `c_int`, which has the size and the alignment of an `AtomicI32`.
    unsafe { AtomicI32::from_ptr(ptr::addr_of!((*control).__state).cast_mut()) }
}

/// Logs the invalid argument that `reason` describes, and returns the matching error.
fn invalid(reason: &'static str) -> Error {
    ::syslog::warn!("aio: {reason}");
    Error::new(ErrorCode::InvalidArgument, reason)
}
