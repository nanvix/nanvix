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
//! - The child of `fork()` has no request in progress and no worker. The copies of the control
//!   blocks of the requests that were in progress in its parent stay in progress in the child, as
//!   POSIX leaves them undefined there.
//! - The kernel replaces the image of a process with a single thread only, so `exec()` first waits
//!   until the worker ran every request and exited, before it writes back the shared mappings of
//!   files and reads the executable, which the requests may change. A request that never completes,
//!   such as a read from a pipe that its writers leave empty, thus blocks `exec()`.
//! - When the process exits, the requests in progress are dropped, and the request that the worker
//!   runs completes or not, as POSIX allows.
//!
//! A process has at most `AIO_MAX` requests in progress, and further ones fail with `EAGAIN`. The
//! completions are not notified: only `SIGEV_NONE` is supported. `close()` neither cancels the
//! requests on its descriptor nor waits for them, as POSIX requires it to do: a request that the
//! worker runs once the descriptor is closed fails with `EBADF`, or accesses the file that a later
//! `open()` gave the same descriptor.

// TODO (#3800): cancel the requests on a descriptor that `close()` closes, as `aio_cancel()` would.

//==================================================================================================
// Imports
//==================================================================================================

use crate::rpc::SignalMaskGuard;
use ::alloc::collections::VecDeque;
use ::config::memory_layout::USER_THREAD_STACK_SIZE;
use ::core::{
    ptr,
    sync::atomic::{
        AtomicI32,
        AtomicU32,
        Ordering,
    },
};
use ::spin::{
    Mutex,
    MutexGuard,
};
use ::sys::error::{
    Error,
    ErrorCode,
};
use ::sysapi::{
    aio::aiocb,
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
    sys_types::{
        c_size_t,
        c_ssize_t,
        off_t,
        pthread_t,
    },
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
    /// Number of requests in progress: queued, or run by the worker.
    in_progress: usize,
    /// Whether a worker runs the requests. It stops once the queue is empty.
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
    in_progress: 0,
    running: false,
});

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
    /// The control block of the request must be valid, and the request must be in progress.
    unsafe fn complete(self, result: Result<c_size_t, Error>) {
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
    requests.in_progress = 0;
    requests.running = false;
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
            if requests.in_progress >= AIO_MAX {
                let reason: &str = "too many requests in progress";
                ::syslog::warn!("submit(): {reason} (in_progress={})", requests.in_progress);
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
                requests.in_progress += 1;
                return Ok(());
            }
            previous
        };
        // Join it once the lock is released, so that other threads do not wait for it to exit.
        join(previous);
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

    loop {
        let request: Request = {
            let mut requests: MutexGuard<'_, Requests> = REQUESTS.lock();
            let Some(request) = requests.queue.pop_front() else {
                requests.running = false;
                return 0;
            };
            request
        };

        // SAFETY: the application keeps the buffer of a request valid until the request completes.
        let result: Result<c_size_t, Error> = unsafe { request.run() };

        let mut requests: MutexGuard<'_, Requests> = REQUESTS.lock();
        requests.in_progress = requests.in_progress.saturating_sub(1);
        // SAFETY: the application keeps the control block of a request valid until the request
        // completes, and the request is in progress.
        unsafe { request.complete(result) };
    }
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
