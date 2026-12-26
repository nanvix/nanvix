// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Asynchronous I/O, which a worker thread of the C library runs.
//!
//! `aio_read()`, `aio_write()`, `aio_fsync()`, and `lio_listio()` queue the requests that control
//! blocks describe, and a worker thread runs the requests of the process one at a time, in the order
//! in which they were queued, so a request that waits, such as a read from an empty pipe, delays the
//! requests behind it. The worker reads with `pread()` and writes with `pwrite()`, or with `read()`
//! and `write()` on a descriptor that cannot seek (`ESPIPE`), which ignores the offset of the
//! request, and it writes with `write()` to a descriptor opened with `O_APPEND`, so that the writes
//! append in the order of their requests. It synchronizes a file with `fsync()`, once the requests
//! queued before completed. It then stores the return status and the error status of the request in
//! its control block, from which `aio_return()` and `aio_error()` read them without taking any lock,
//! so that they are async-signal-safe, as POSIX requires.
//!
//! A request holds a duplicate of its descriptor from when it is queued until it completes, which
//! the worker runs it through, so that it reaches the open file description that its descriptor
//! referred to when it was queued, even if the descriptor is closed, and its number reused by a later
//! `open()`, before the worker runs it. The duplicates are close-on-fork, and they take descriptors
//! from [`HELD_MIN_FD`] up, clear of those that programs expect `open()` to return, unless none is
//! free there below the soft limit on open files. A request whose descriptor was not open when it was
//! queued fails with `EBADF`. A request on a socket, which `fcntl()` does not duplicate, or on a
//! console descriptor while no guest vfsd runs, whose number no `open()` reuses, uses its descriptor.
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
//! `aio_suspend()`, `lio_listio()` with `LIO_WAIT`, and `close()` check whether the requests that
//! they wait for completed at intervals that grow from [`POLL_MIN`] to [`POLL_MAX`], and sleep in
//! between, as the kernel provides no other wait that a caught signal interrupts: a condition
//! variable would have to be waited for with the signals blocked, as a handler that waits too would
//! otherwise deadlock on its mutex. They hold no lock while they sleep, so the handlers of caught
//! signals run, and interrupt the waits of `aio_suspend()` and `lio_listio()`, and `aio_suspend()`
//! is async-signal-safe.
//!
//! `aio_cancel()` cancels the requests that are queued, which complete with `ECANCELED`, but not
//! the request that the worker runs, which it reports as `AIO_NOTCANCELED`. `close()`, and `dup2()`
//! and `dup3()`, which close their target, cancel the queued requests on the descriptor in the same
//! way, and then wait until the worker completed the request that it runs on the descriptor, if any,
//! so that none of the requests queued on the descriptor before is in progress once they return. A
//! request that another thread queues on the descriptor meanwhile completes as if the descriptor had
//! not been closed, as POSIX requires of the requests that are not canceled. These calls find the
//! requests on a descriptor by its number, and so does `aio_fsync()` to report the failures of the
//! requests queued before it, so they count such a request as one on the descriptor that a later
//! `open()` gives its number.
//!
//! - The child of `fork()` has no request in progress, no worker, and no duplicate of descriptors of
//!   requests. The copies of the control blocks of the requests that were in progress in its parent
//!   stay in progress in the child, as POSIX leaves them undefined there.
//! - The kernel replaces the image of a process with a single thread only, so `exec()` first waits
//!   until the worker ran every request and exited, before it writes back the shared mappings of
//!   files and reads the executable, which the requests may change. A request that never completes,
//!   such as a read from a pipe that its writers leave empty, thus blocks `exec()`, and `close()` on
//!   its descriptor.
//! - When the process exits, the requests in progress are dropped, and the request that the worker
//!   runs completes or not, as POSIX allows.
//!
//! A process has at most `AIO_MAX` requests in progress, and further ones fail with `EAGAIN`, as do
//! the requests of a list of `lio_listio()` that does not fit whole, and the requests that find no
//! descriptor free to duplicate theirs. The completions are not notified: only `SIGEV_NONE` is
//! supported.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    fdtable::Route,
    rpc::SignalMaskGuard,
};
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
        LIO_NOP,
        LIO_NOWAIT,
        LIO_READ,
        LIO_WAIT,
        LIO_WRITE,
    },
    fcntl::{
        file_control_request::{
            F_DUPFD_CLOFORK,
            F_GETFL,
        },
        file_status_flags::{
            O_APPEND,
            O_DSYNC,
            O_SYNC,
        },
    },
    ffi::{
        c_int,
        c_void,
    },
    limits::{
        AIO_LISTIO_MAX,
        AIO_MAX,
    },
    signal::{
        sigevent,
        SIGEV_NONE,
    },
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
    unistd::{
        file_seek::SEEK_CUR,
        STDERR_FILENO,
    },
};

//==================================================================================================
// Constants
//==================================================================================================

/// Lowest descriptor that the duplicate of the descriptor of a request takes, so that it stays clear
/// of the low descriptors that programs expect `open()` to return, unless none is free from it below
/// the soft limit on open files (see [`hold()`]).
const HELD_MIN_FD: c_int = MAX_OPEN_FDS / 2;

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

/// Longest time for which the duplicate of the descriptor of a request is closed again while its
/// file system keeps it open (see [`close_duplicate()`]).
const CLOSE_RETRY_TIMEOUT: Duration = Duration::from_secs(5);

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
    /// Synchronize the file, as `fsync()` does.
    Sync,
}

/// Descriptor that the worker runs a request through.
#[derive(Clone, Copy)]
enum Handle {
    /// Duplicate of the descriptor of the request, which the request holds until it completes.
    Duplicate(c_int),
    /// The descriptor of the request, which was not duplicated (see [`hold()`]).
    Descriptor,
    /// None, as the descriptor of the request was not open when the request was queued.
    Closed,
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
    /// Descriptor that the worker runs the request through.
    handle: Handle,
    /// File offset.
    offset: off_t,
    /// Location of the buffer.
    buffer: *mut u8,
    /// Length of the transfer, in bytes.
    length: usize,
    /// Error of a request on the descriptor that the worker ran after this synchronization was
    /// queued, and that failed, which the synchronization reports.
    failure: Option<ErrorCode>,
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
    /// Value of [`RAN`] while the worker runs a request that was to be canceled, which it cannot
    /// cancel, or `None` if it runs none.
    running: Option<usize>,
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

/// Number of requests that the worker ran and completed, which wraps around. The worker raises it
/// with release ordering once it completed a request, while it holds the lock of the requests.
/// `close()`, `dup2()`, and `dup3()` read it with acquire ordering, without the lock, to tell when
/// the request that the worker ran on their descriptor completed. The child of `fork()` raises it
/// too, as it has no worker to complete the request that such a wait of its parent waits for.
static RAN: AtomicUsize = AtomicUsize::new(0);

/// Worker that runs, or that exited and that no thread joined yet, or [`NO_WORKER`]. The thread that
/// swaps a worker out of it joins the worker.
static WORKER: AtomicU32 = AtomicU32::new(NO_WORKER);

//==================================================================================================
// Implementations
//==================================================================================================

impl Request {
    /// Request that describes nothing, which fills the unused entries of a list.
    const NONE: Self = Self {
        control: ptr::null_mut(),
        operation: Operation::Read,
        fildes: -1,
        handle: Handle::Closed,
        offset: 0,
        buffer: ptr::null_mut(),
        length: 0,
        failure: None,
    };

    /// Reads and checks the request of `operation` that the control block `control` describes.
    ///
    /// # Safety
    ///
    /// `control` must be null or point to a control block whose members that the request uses are
    /// set: the descriptor and the method of the notification, and also the offset, the buffer, the
    /// length, and the priority offset, unless the request synchronizes the file.
    unsafe fn read(control: *mut aiocb, operation: Operation) -> Result<Self, Error> {
        if control.is_null() {
            return Err(invalid("control block is null"));
        }

        // A caller may leave unset the members that the request does not use, such as the operation
        // of `lio_listio()` and the members of a `SIGEV_NONE` notification other than its method, so
        // read the members that it uses without forming a reference to the control block.
        // SAFETY: the caller guarantees that `control` points to a control block whose descriptor
        // and method of notification are set.
        let (fildes, notify): (c_int, c_int) = unsafe {
            (
                ptr::addr_of!((*control).aio_fildes).read(),
                ptr::addr_of!((*control).aio_sigevent.sigev_notify).read(),
            )
        };

        // TODO (#3865): notify completions with `SIGEV_SIGNAL` and `SIGEV_THREAD`.
        if notify != SIGEV_NONE {
            return Err(invalid("notification is not supported"));
        }

        // A synchronization ignores the other members of the control block.
        if let Operation::Sync = operation {
            return Ok(Self {
                control,
                operation,
                fildes,
                handle: Handle::Closed,
                offset: 0,
                buffer: ptr::null_mut(),
                length: 0,
                failure: None,
            });
        }

        // SAFETY: the caller guarantees that the members that a transfer uses are set.
        let (offset, buffer, length, reqprio): (off_t, *mut c_void, usize, c_int) = unsafe {
            (
                ptr::addr_of!((*control).aio_offset).read(),
                ptr::addr_of!((*control).aio_buf).read(),
                ptr::addr_of!((*control).aio_nbytes).read(),
                ptr::addr_of!((*control).aio_reqprio).read(),
            )
        };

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
            handle: Handle::Closed,
            offset,
            buffer: buffer.cast::<u8>(),
            length,
            failure: None,
        })
    }

    /// Runs the request on behalf of the worker, and returns the number of bytes transferred.
    ///
    /// # Safety
    ///
    /// The buffer of the request must be valid for the transfer until the call returns.
    unsafe fn run(&self) -> Result<c_size_t, Error> {
        let fd: c_int = match self.handle {
            Handle::Duplicate(duplicate) => duplicate,
            Handle::Descriptor => self.fildes,
            Handle::Closed => {
                return Err(Error::new(ErrorCode::BadFile, "descriptor was not open"))
            },
        };
        let reads: bool = match self.operation {
            Operation::Read => true,
            Operation::Write => false,
            // `O_DSYNC` and `O_SYNC` are the same flag, so a request synchronizes the data and the
            // metadata of the file. It then fails as a request queued before it did, if one did.
            Operation::Sync => {
                let synced: Result<c_size_t, Error> = crate::unistd::fsync(fd).map(|()| 0);
                return match self.failure {
                    Some(code) => Err(Error::new(code, "request queued before failed")),
                    None => synced,
                };
            },
        };

        // A descriptor that cannot seek, such as a pipe, ignores the offset of the request, and a
        // description opened with `O_APPEND` appends every write. An empty request goes on too, so
        // that it checks the descriptor as `read()` and `write()` do.
        let seekable: bool = super::seekable(crate::unistd::lseek(fd, 0, SEEK_CUR))?;
        let positional: bool = seekable && (reads || !appends(fd)?);

        // SAFETY: the caller guarantees that the buffer is valid for the transfer.
        unsafe {
            match (reads, positional) {
                (true, true) => crate::unistd::pread_raw(fd, self.buffer, self.length, self.offset),
                (true, false) => crate::unistd::read_raw(fd, self.buffer, self.length),
                (false, true) => {
                    crate::unistd::pwrite_raw(fd, self.buffer, self.length, self.offset)
                },
                (false, false) => crate::unistd::write_raw(fd, self.buffer, self.length),
            }
        }
    }

    /// Closes the duplicate of the descriptor of the request, if it holds one, once the request ran,
    /// or was not queued.
    fn release(&self) {
        if let Handle::Duplicate(duplicate) = self.handle {
            close_duplicate(duplicate);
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
/// descriptor can seek. The request holds a duplicate of its descriptor until it completes, so that
/// it reads from the file that the descriptor referred to when it was queued. It fails with
/// [`ErrorCode::InvalidArgument`] if `control` is null, if the notification of the request is not
/// `SIGEV_NONE`, if its priority offset is negative, if its length exceeds `SSIZE_MAX`, or if its
/// buffer is null and its length is not zero, and with [`ErrorCode::TryAgain`] if the process has
/// `AIO_MAX` requests in progress already, if no descriptor is free for the duplicate, or if the
/// worker cannot start.
///
/// # Safety
///
/// `control` must be null or point to a control block whose descriptor, offset, buffer, length,
/// priority offset, and method of notification are set. The control block and the buffer must stay
/// valid, and unused, until the request completes.
pub unsafe fn aio_read(control: *mut aiocb) -> Result<(), Error> {
    // SAFETY: the caller guarantees the requirements of `Request::read()`.
    let request: Request = unsafe { Request::read(control, Operation::Read) }?;
    // SAFETY: the caller guarantees the requirements of `submit()`.
    unsafe { submit(&mut [request]) }
}

/// Queues the asynchronous write that the control block `control` describes, at its offset if its
/// descriptor can seek and its open file description does not append writes (`O_APPEND`). It fails
/// as [`aio_read()`] does.
///
/// # Safety
///
/// The requirements of [`aio_read()`].
pub unsafe fn aio_write(control: *mut aiocb) -> Result<(), Error> {
    // SAFETY: the caller guarantees the requirements of `Request::read()`.
    let request: Request = unsafe { Request::read(control, Operation::Write) }?;
    // SAFETY: the caller guarantees the requirements of `submit()`.
    unsafe { submit(&mut [request]) }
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
    Ok(if cancellation.running.is_some() {
        AIO_NOTCANCELED
    } else if cancellation.canceled {
        AIO_CANCELED
    } else {
        AIO_ALLDONE
    })
}

/// Queues the synchronization of the file of the descriptor of the control block `control`, as
/// `fsync()` synchronizes it, behind the requests queued before, which complete first. The
/// synchronization then fails as one of them on the same descriptor did, if one did, as POSIX
/// requires. The file systems give no dependable identity to files (they share fallback serial
/// numbers), so the failures of requests through other descriptors of the file are not reported,
/// nor are those of requests that complete while this call checks the descriptor, as in glibc,
/// which reports neither. `op` must be `O_SYNC` or `O_DSYNC`, which are the same flag. It fails
/// with [`ErrorCode::InvalidArgument`] if `op` is neither, if `control` is null, or if the
/// notification of the request is not `SIGEV_NONE`, with [`ErrorCode::BadFile`] if the descriptor
/// is not open, and with [`ErrorCode::TryAgain`] as [`aio_read()`] does. The other members of the
/// control block are ignored.
///
/// # Safety
///
/// `control` must be null or point to a control block whose descriptor and method of notification
/// are set. The control block must stay valid, and unused, until the request completes.
pub unsafe fn aio_fsync(op: c_int, control: *mut aiocb) -> Result<(), Error> {
    if (op != O_SYNC) && (op != O_DSYNC) {
        return Err(invalid("operation is neither O_SYNC nor O_DSYNC"));
    }
    // SAFETY: the caller guarantees the requirements of `Request::read()`.
    let request: Request = unsafe { Request::read(control, Operation::Sync) }?;
    // Unlike that of a transfer, the descriptor of a synchronization must be open when it is queued.
    if crate::fdtable::resolve_result(request.fildes)?.is_none() {
        let reason: &str = "descriptor is not open";
        ::syslog::warn!("aio_fsync(): {reason} (fildes={})", request.fildes);
        return Err(Error::new(ErrorCode::BadFile, reason));
    }
    // SAFETY: the caller guarantees the requirements of `submit()`.
    unsafe { submit(&mut [request]) }
}

/// Queues the requests of the control blocks of `list`, which has `nent` entries: a read or a write,
/// as [`aio_read()`] and [`aio_write()`] queue them, as the operation of the control block selects,
/// but nothing for a null entry or an operation that is `LIO_NOP`. It checks the whole list first,
/// so that it queues all of its requests, or none. With `mode` `LIO_WAIT`, it then waits until they
/// all completed, and fails with [`ErrorCode::IoErr`] if one of them failed, or with
/// [`ErrorCode::Interrupted`] once the handler of a caught signal ran on the calling thread, in which
/// case the requests stay in progress. With `mode` `LIO_NOWAIT`, it returns once they are queued, and
/// `sig` must be null or not notify the completion of the list (`SIGEV_NONE`).
///
/// It fails with [`ErrorCode::InvalidArgument`] if `mode` is neither, if `nent` is negative or
/// exceeds `AIO_LISTIO_MAX`, if `list` is null and `nent` is not zero, if `sig` notifies, if the
/// operation of a control block is invalid, or if `aio_read()` or `aio_write()` would reject one of
/// the requests, and with [`ErrorCode::TryAgain`] if the process cannot have all of them in
/// progress, in which case their control blocks report `EAGAIN`.
///
/// # Safety
///
/// `list` must be null or point to `nent` entries, each of which is null or points to a control
/// block whose operation is set, and also the members that [`aio_read()`] requires, unless the
/// operation is `LIO_NOP`. `sig` must be null, or point to a notification whose method is set. The
/// control blocks and the buffers must stay valid, and unused, until the requests complete.
pub unsafe fn lio_listio(
    mode: c_int,
    list: *const *mut aiocb,
    nent: c_int,
    sig: *const sigevent,
) -> Result<(), Error> {
    if (mode != LIO_WAIT) && (mode != LIO_NOWAIT) {
        return Err(invalid("mode is neither LIO_WAIT nor LIO_NOWAIT"));
    }
    if usize::try_from(nent).is_ok_and(|count| count > AIO_LISTIO_MAX) {
        return Err(invalid("list exceeds AIO_LISTIO_MAX"));
    }
    // SAFETY: the caller guarantees that `list` is null or points to `nent` entries.
    let entries: &[*mut aiocb] = unsafe { entries(list, nent) }?;
    // `LIO_WAIT` ignores the notification of the list.
    if (mode == LIO_NOWAIT) && !sig.is_null() {
        // SAFETY: the caller guarantees that `sig` points to a notification whose method is set.
        let notify: c_int = unsafe { ptr::addr_of!((*sig).sigev_notify).read() };
        // TODO (#3865): notify the completion of lists with `SIGEV_SIGNAL` and `SIGEV_THREAD`.
        if notify != SIGEV_NONE {
            return Err(invalid("notification is not supported"));
        }
    }

    // A list has at most `AIO_LISTIO_MAX` entries, so its requests fit in an array, and checking them
    // allocates nothing.
    let mut list: [Request; AIO_LISTIO_MAX] = [Request::NONE; AIO_LISTIO_MAX];
    let mut count: usize = 0;
    for &control in entries.iter().filter(|control| !control.is_null()) {
        // SAFETY: the caller guarantees that a non-null entry points to a control block whose
        // operation is set.
        let operation: Operation = match unsafe { ptr::addr_of!((*control).aio_lio_opcode).read() }
        {
            LIO_READ => Operation::Read,
            LIO_WRITE => Operation::Write,
            LIO_NOP => continue,
            _ => return Err(invalid("operation is not LIO_READ, LIO_WRITE, or LIO_NOP")),
        };
        // SAFETY: the caller guarantees the requirements of `Request::read()`.
        let request: Request = unsafe { Request::read(control, operation) }?;
        if let Some(entry) = list.get_mut(count) {
            *entry = request;
            count += 1;
        }
    }
    let requests: &mut [Request] = list.get_mut(..count).unwrap_or_default();
    if requests.is_empty() {
        return Ok(());
    }

    // A handler that runs once `submit()` unblocks the signals interrupts the wait too.
    let since: Option<u32> = if mode == LIO_WAIT {
        Some(__kcall_sigcheckpoint(None, None)?)
    } else {
        None
    };
    // SAFETY: the caller guarantees the requirements of `submit()`.
    if let Err(error) = unsafe { submit(requests) } {
        // The application finds out which requests failed from their error status.
        for request in requests {
            // SAFETY: the caller guarantees that the control block is valid, and the request was
            // not queued, so no other thread completes it.
            unsafe { request.complete(Err(Error::new(error.code, "request was not queued"))) };
        }
        return Err(error);
    }
    if mode == LIO_NOWAIT {
        return Ok(());
    }

    let done = || {
        requests.iter().all(|request| {
            // SAFETY: the application keeps the control block of a request valid until the request
            // completes.
            let progress: c_int = unsafe { state(request.control) }.load(Ordering::Acquire);
            progress != STATE_IN_PROGRESS
        })
    };
    wait_until(done, None, since)?;
    let failed: bool = requests.iter().any(|request| {
        // SAFETY: the request completed, so its error status is set, which the acquire ordering of
        // the load that observed the completion published.
        let error_code: c_int = unsafe { ptr::addr_of!((*request.control).__error_code).read() };
        error_code != 0
    });
    if failed {
        let reason: &str = "request of the list failed";
        ::syslog::warn!("lio_listio(): {reason}");
        return Err(Error::new(ErrorCode::IoErr, reason));
    }
    Ok(())
}

/// Ends the requests on the descriptor `fd`, which `close()` is about to close: cancels the queued
/// ones, and waits until the worker completed the one that it runs on the descriptor, if any, so
/// that none of the requests queued on the descriptor before the call is in progress once it
/// returns. The requests that other threads queue on the descriptor meanwhile run through their
/// duplicates of it, as if it had not been closed. The handlers of caught signals run meanwhile, but
/// do not end the wait.
pub(crate) fn end_requests(fd: c_int) {
    // Keep `close()` fast while no request is in progress.
    if IN_PROGRESS.load(Ordering::Acquire) == 0 {
        return;
    }
    let Some(ran) = cancel(fd, ptr::null()).running else {
        return;
    };
    // The worker counts the request among those that it ran once it completed it.
    let completed = || RAN.load(Ordering::Acquire) != ran;
    if let Err(_error) = wait_until(completed, None, None) {
        ::syslog::warn!("end_requests(): failed to wait for request (fd={fd}, error={_error:?})");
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
/// which the child does not run, and its worker, which does not exist in the child, as the
/// duplicates of the descriptors of the requests do not, which are close-on-fork. This is the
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
    // A handler that called `fork()` may have interrupted a wait of `close()` for the request that
    // the worker of the parent runs, which no worker completes in the child, so end the wait.
    RAN.fetch_add(1, Ordering::Relaxed);
    WORKER.store(NO_WORKER, Ordering::Relaxed);
}

/// Queues the requests of `batch`, all of them or none, each of which holds a duplicate of its
/// descriptor (see [`hold()`]), and starts a worker if none runs. It fails with
/// [`ErrorCode::TryAgain`] if the process would have more than `AIO_MAX` requests in progress, if no
/// descriptor is free for a duplicate, or if the queue cannot grow or the worker cannot start.
///
/// # Safety
///
/// The control blocks of the requests must be valid, and they and the buffers of the requests must
/// stay valid, and unused, until the requests complete.
unsafe fn submit(batch: &mut [Request]) -> Result<(), Error> {
    // The handlers of this thread stay blocked until the requests are queued: `fork()` takes the
    // lock of the requests, and an `exec()` would miss a worker that this thread owns, and keep the
    // duplicates that it holds.
    let _signal_mask: Option<SignalMaskGuard> = block_signals("submit");
    // Duplicating a descriptor takes the descriptor cache, which `fork()` takes before the lock of
    // the requests, so the requests hold their descriptors before this thread takes that lock.
    let mut held: usize = 0;
    let mut result: Result<(), Error> = Ok(());
    for request in batch.iter_mut() {
        match hold(request.fildes) {
            Ok(handle) => {
                request.handle = handle;
                held += 1;
            },
            Err(error) => {
                result = Err(error);
                break;
            },
        }
    }
    if result.is_ok() {
        // SAFETY: the caller guarantees the requirements of `enqueue()`.
        result = unsafe { enqueue(batch) };
    }
    if result.is_err() {
        batch.iter().take(held).for_each(Request::release);
    }
    result
}

/// Queues the requests of `batch` on behalf of [`submit()`], all of them or none, and starts a worker
/// if none runs. It fails as [`submit()`] does.
///
/// # Safety
///
/// The requirements of [`submit()`].
unsafe fn enqueue(batch: &[Request]) -> Result<(), Error> {
    loop {
        let previous: pthread_t = {
            let mut requests: MutexGuard<'_, Requests> = REQUESTS.lock();
            let in_progress: usize = IN_PROGRESS.load(Ordering::Relaxed);
            let count: usize = batch.len();
            if in_progress.saturating_add(count) > AIO_MAX {
                let reason: &str = "too many requests in progress";
                ::syslog::warn!("enqueue(): {reason} (in_progress={in_progress}, count={count})");
                return Err(Error::new(ErrorCode::TryAgain, reason));
            }
            // Make room for the requests first, so that queueing them cannot fail once a worker runs.
            if let Err(_error) = requests.queue.try_reserve(count) {
                let reason: &str = "cannot queue requests";
                ::syslog::warn!("enqueue(): {reason} ({_error:?})");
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
                // The worker takes the requests only once this thread releases the lock, so they
                // are in progress before the worker can complete them.
                for request in batch {
                    // SAFETY: the caller guarantees that the control block is valid.
                    unsafe { state(request.control) }.store(STATE_IN_PROGRESS, Ordering::Relaxed);
                    requests.queue.push_back(*request);
                }
                IN_PROGRESS.store(in_progress + count, Ordering::Relaxed);
                return Ok(());
            }
            previous
        };
        // Join it once the lock is released, so that other threads do not wait for it to exit.
        join(previous);
    }
}

/// Cancels the queued requests on the descriptor `fildes`, or only the request of the control block
/// `control` unless it is null, which complete with `ECANCELED`, closes the duplicates of their
/// descriptors, and reports whether the worker runs one of these requests.
fn cancel(fildes: c_int, control: *const aiocb) -> Cancellation {
    let selected = |request: &Request| {
        (request.fildes == fildes)
            && (control.is_null() || (request.control.cast_const() == control))
    };
    // `fork()` takes the lock of the requests.
    let _signal_mask: Option<SignalMaskGuard> = block_signals("cancel");
    // Closing a descriptor takes the descriptor cache, which `fork()` takes before the lock of the
    // requests, so the duplicates of the requests are closed once this thread released that lock.
    let mut duplicates: [c_int; AIO_MAX] = [-1; AIO_MAX];
    let mut count: usize = 0;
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
        // At most `AIO_MAX` requests are in progress.
        if let (Handle::Duplicate(duplicate), Some(entry)) =
            (request.handle, duplicates.get_mut(count))
        {
            *entry = duplicate;
            count += 1;
        }
        false
    });
    let canceled: usize = queued - requests.queue.len();
    // The release ordering publishes the completions above before the count drops.
    let in_progress: usize = IN_PROGRESS.load(Ordering::Relaxed);
    IN_PROGRESS.store(in_progress.saturating_sub(canceled), Ordering::Release);
    let running: bool = requests.current.as_ref().is_some_and(selected);
    let cancellation: Cancellation = Cancellation {
        canceled: canceled != 0,
        running: running.then(|| RAN.load(Ordering::Relaxed)),
    };
    drop(requests);
    duplicates
        .iter()
        .take(count)
        .copied()
        .for_each(close_duplicate);
    cancellation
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
                // The synchronizations queued behind a request that failed on their descriptor
                // report its failure, as POSIX requires.
                if let Err(error) = &result {
                    let behind = |queued: &&mut Request| {
                        matches!(queued.operation, Operation::Sync)
                            && (queued.fildes == request.fildes)
                    };
                    for queued in requests.queue.iter_mut().filter(behind) {
                        queued.failure.get_or_insert(error.code);
                    }
                }
                // SAFETY: the application keeps the control block of a request valid until the
                // request completes, and only the worker completes the request that it ran.
                unsafe { request.complete(result) };
                // The release ordering publishes the completion before the counts change, as
                // `close()` reads them without the lock.
                let in_progress: usize = IN_PROGRESS.load(Ordering::Relaxed);
                IN_PROGRESS.store(in_progress.saturating_sub(1), Ordering::Release);
                RAN.fetch_add(1, Ordering::Release);
            }
            requests.current = requests.queue.pop_front();
            let Some(request) = requests.current else {
                requests.running = false;
                return 0;
            };
            request
        };
        // SAFETY: the application keeps the buffer of a request valid until the request completes.
        let result: Result<c_size_t, Error> = unsafe { request.run() };
        // The request holds its duplicate no longer once it completes.
        request.release();
        finished = Some((request, result));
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

/// Returns the descriptor that the worker runs a request on the descriptor `fd` through: a duplicate
/// of `fd`, close-on-fork, from [`HELD_MIN_FD`] up if a descriptor is free there below the soft
/// limit on open files, and else from the lowest one above the standard streams, or `fd` itself if
/// it is a socket, or a console descriptor while no guest vfsd runs, or none if it is not open. It
/// fails with [`ErrorCode::TryAgain`] if no descriptor is free for the duplicate, or if `fd` cannot
/// be resolved or duplicated otherwise.
fn hold(fd: c_int) -> Result<Handle, Error> {
    let duplicated: Result<c_int, Error> = match crate::fdtable::resolve_for_poll(fd) {
        Ok(None) => return Ok(Handle::Closed),
        // TODO (#3903): hold the descriptors of sockets too, once `fcntl()` duplicates them.
        // No `open()` reuses the number of a console descriptor while no guest vfsd runs.
        Ok(Some((resolution, via_vfsd))) if (resolution.route == Route::Socket) || !via_vfsd => {
            return Ok(Handle::Descriptor);
        },
        Ok(Some(_)) => match crate::fcntl::fcntl(fd, F_DUPFD_CLOFORK, Some(HELD_MIN_FD)) {
            // No descriptor is free from the usual minimum (`EMFILE`), or the soft limit on open
            // files is at or below it (`EINVAL`), so take the lowest free one above the standard
            // streams.
            Err(error)
                if matches!(
                    error.code,
                    ErrorCode::TooManyOpenFiles | ErrorCode::InvalidArgument
                ) =>
            {
                crate::fcntl::fcntl(fd, F_DUPFD_CLOFORK, Some(STDERR_FILENO + 1))
            },
            duplicated => duplicated,
        },
        Err(error) => Err(error),
    };
    match duplicated {
        Ok(duplicate) => Ok(Handle::Duplicate(duplicate)),
        // The descriptor was closed meanwhile.
        Err(error) if error.code == ErrorCode::BadFile => Ok(Handle::Closed),
        Err(_error) => {
            let reason: &str = "cannot duplicate descriptor";
            ::syslog::warn!("hold(): {reason} (fd={fd}, error={_error:?})");
            Err(Error::new(ErrorCode::TryAgain, reason))
        },
    }
}

/// Closes `duplicate`, the duplicate of the descriptor of a request, without ending the requests on
/// its number, which no request names. HostFS keeps the last descriptor of a file open while it
/// cannot forward its close yet (`EBUSY`, `EIO`), so the close is then tried again, at intervals
/// that grow from [`POLL_MIN`] to [`POLL_MAX`], for up to [`CLOSE_RETRY_TIMEOUT`].
fn close_duplicate(duplicate: c_int) {
    let mut interval: Duration = POLL_MIN;
    let mut waited: Duration = Duration::ZERO;
    loop {
        match crate::unistd::syscall::close_internal(duplicate) {
            Ok(()) => return,
            Err(error)
                if matches!(error.code, ErrorCode::ResourceBusy | ErrorCode::IoErr)
                    && (waited < CLOSE_RETRY_TIMEOUT) =>
            {
                // A handler that ends the sleep early only brings the next try forward.
                let _slept: Result<(), Error> = __kcall_sleep(interval, None);
                waited = waited.saturating_add(interval);
                interval = interval.saturating_mul(2).min(POLL_MAX);
            },
            Err(_error) => {
                ::syslog::warn!(
                    "close_duplicate(): failed to close (fd={duplicate}, error={_error:?})"
                );
                return;
            },
        }
    }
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
