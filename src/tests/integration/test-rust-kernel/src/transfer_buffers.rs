// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! # Push/Pull Buffer Regression Tests
//!
//! A rendezvous `pull()`, and a bulk pull from the host I/O backend, write the buffer of the caller
//! through the physical frames that back it, which bypasses the page-table permissions. The kernel
//! used to write a read-only buffer, and to fail on an unmapped one with `ENOENT`, and a copy that
//! failed while the counterpart waited reported a successful transfer to the counterpart.
//!
//! The kernel now checks both buffers of a rendezvous when the transfer is matched, before it writes
//! anything, and fails both sides with `EFAULT` if either buffer is bad. The tests below verify
//! that:
//!
//! 1. A `pull()` into a read-only page, an unmapped page, or a buffer that ends in an unmapped page
//!    fails with `EFAULT`, and so does its `push()`, whichever of the two waits for the other.
//! 2. A `push()` from an unmapped page, or from a buffer that ends in an unmapped page, fails with
//!    `EFAULT`, and so does its `pull()`, whichever of the two waits for the other.
//! 3. Bulk transfers from and to the host I/O backend fail with `EFAULT` for the same buffers.
//! 4. The kernel writes none of these buffers, not even the part of a buffer that is writable.

//==================================================================================================
// Imports
//==================================================================================================

use ::alloc::alloc::{
    alloc,
    dealloc,
    Layout,
};
use ::arch::mem::PAGE_SIZE;
use ::config::memory_layout::{
    USER_MMAP_END_RAW,
    USER_THREAD_STACK_SIZE,
};
use ::core::{
    ptr,
    sync::atomic::{
        AtomicBool,
        AtomicU32,
        Ordering,
    },
    time::Duration,
};
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    ipc::{
        PullArgs,
        PushArgs,
        SignalMaskRestore,
        Timeout,
    },
    kcall::{
        ipc,
        mm,
        pm,
        sched,
    },
    mm::{
        AccessPermission,
        VirtualAddress,
    },
    number::KcallNumber,
    pm::{
        ProcessIdentifier,
        ThreadCreateArgs,
        ThreadIdentifier,
    },
};

//==================================================================================================
// Constants
//==================================================================================================

/// Ordering used for all atomic operations.
const ORDER: Ordering = Ordering::SeqCst;

/// Number of bytes that each transfer moves.
const TRANSFER_LEN: usize = 32;

/// Value of every byte of the bad buffers that can be read: [`READ_ONLY_DATA`], and the first half
/// of [`STRADDLING_BUFFER`]. It differs from the bytes of [`PAYLOAD`] and of the buffers that the
/// tests pull into, so that a copy to or from these buffers shows.
const SENTINEL_BYTE: u8 = 0x5a;

/// An unmapped page, between the memory-mapping region and the user stack.
const UNMAPPED_PAGE: usize = USER_MMAP_END_RAW;

/// A page that [`run`] maps writable for the tests, and that an unmapped page follows.
const MAPPED_PAGE: usize = UNMAPPED_PAGE + PAGE_SIZE;

/// A buffer whose first half lies at the end of [`MAPPED_PAGE`], and its second half in the
/// unmapped page that follows, so that a copy that does not check it first copies its first half.
const STRADDLING_BUFFER: usize = MAPPED_PAGE + PAGE_SIZE - TRANSFER_LEN / 2;

/// Times that the main thread yields, once a child thread started, so that the child blocks.
const BLOCK_YIELDS: usize = 16;

/// Bound on every wait, so that a transfer that the kernel mishandles fails instead of hanging.
const WAIT_TIMEOUT: Duration = Duration::from_secs(2);

/// Exit status of a child thread whose transfer failed with `EFAULT`, as expected.
const CHILD_OK: usize = 0;

/// Exit status of a child thread whose transfer did not fail with `EFAULT`.
const CHILD_FAILED: usize = 1;

/// Payload that the tests transfer. It is read-only, which a push does not mind.
static PAYLOAD: [u8; TRANSFER_LEN] = [0xc3; TRANSFER_LEN];

/// Data that the program image maps read-only, so that the kernel must not store anything there.
static READ_ONLY_DATA: [u8; TRANSFER_LEN] = [SENTINEL_BYTE; TRANSFER_LEN];

//==================================================================================================
// Global Variables
//==================================================================================================

/// Identifier of this process, shared with the child threads.
static SELF_PID: AtomicU32 = AtomicU32::new(0);

/// Identifier of the main thread, shared with the child threads.
static MAIN_TID: AtomicU32 = AtomicU32::new(0);

/// Set by a child thread right before it blocks in a rendezvous.
static CHILD_STARTED: AtomicBool = AtomicBool::new(false);

//==================================================================================================
// Helper Functions
//==================================================================================================

/// Returns the buffers that the kernel must not write, each with a description.
fn bad_destinations() -> [(&'static str, usize); 3] {
    [
        ("a read-only page", READ_ONLY_DATA.as_ptr().addr()),
        ("an unmapped page", UNMAPPED_PAGE),
        ("a buffer that ends in an unmapped page", STRADDLING_BUFFER),
    ]
}

/// Returns the buffers that the kernel cannot read, each with a description.
fn bad_sources() -> [(&'static str, usize); 2] {
    [
        ("an unmapped page", UNMAPPED_PAGE),
        ("a buffer that ends in an unmapped page", STRADDLING_BUFFER),
    ]
}

/// Converts a value into a kernel-call argument.
fn to_argument(value: usize) -> Result<u32, Error> {
    u32::try_from(value).map_err(|_| Error::new(ErrorCode::ValueOutOfRange, "value too large"))
}

/// Issues a raw `pull()` or `push()` with the descriptor at `args`, because the wrappers only take
/// valid buffers.
fn transfer_raw<T>(number: KcallNumber, args: &T) -> Result<usize, Error> {
    let address: u32 = to_argument(ptr::from_ref(args).expose_provenance())?;
    let result: i64 = ::sys::kcall1!(number.into(), address);
    if result < 0 {
        return Err(Error::new(ErrorCode::try_from(result)?, "transfer failed"));
    }
    usize::try_from(result).map_err(|_| Error::new(ErrorCode::ValueOutOfRange, "bad result"))
}

/// Pulls [`TRANSFER_LEN`] bytes from a thread into the buffer at `address`, which may be bad.
fn pull_raw(pid: ProcessIdentifier, tid: ThreadIdentifier, address: usize) -> Result<usize, Error> {
    let args: PullArgs = PullArgs {
        src_pid: pid,
        src_tid: tid,
        buffer: to_argument(address)?,
        len: to_argument(TRANSFER_LEN)?,
        tag: 0,
        signal_mask_restore: SignalMaskRestore::none(),
        timeout: Timeout::from_duration(Some(WAIT_TIMEOUT)),
    };
    transfer_raw(KcallNumber::Pull, &args)
}

/// Pushes [`TRANSFER_LEN`] bytes from the buffer at `address`, which may be bad, to a thread.
fn push_raw(pid: ProcessIdentifier, tid: ThreadIdentifier, address: usize) -> Result<usize, Error> {
    let args: PushArgs = PushArgs {
        dst_pid: pid,
        dst_tid: tid,
        buffer: to_argument(address)?,
        len: to_argument(TRANSFER_LEN)?,
        tag: 0,
        signal_mask_restore: SignalMaskRestore::none(),
        timeout: Timeout::from_duration(Some(WAIT_TIMEOUT)),
        flags: 0,
    };
    transfer_raw(KcallNumber::Push, &args)
}

/// Returns whether a transfer failed with `EFAULT`.
fn is_bad_address(result: &Result<usize, Error>) -> bool {
    matches!(result, Err(error) if error.code == ErrorCode::BadAddress)
}

/// Checks that a transfer of test `test` failed with `EFAULT` for a buffer in `buffer`.
fn expect_bad_address(test: &str, buffer: &str, result: Result<usize, Error>) -> Result<(), Error> {
    if is_bad_address(&result) {
        return Ok(());
    }
    ::syslog::error!(
        "test-kernel: transfer_buffers: {test}: FAIL - no EFAULT for a buffer in {buffer} \
         (result={result:?})"
    );
    Err(Error::new(ErrorCode::InvalidArgument, "transfer did not fail with EFAULT"))
}

/// Fails test `test` with `reason` unless `condition` holds.
fn check(test: &str, condition: bool, reason: &'static str) -> Result<(), Error> {
    if condition {
        return Ok(());
    }
    ::syslog::error!("test-kernel: transfer_buffers: {test}: FAIL - {reason}");
    Err(Error::new(ErrorCode::InvalidArgument, reason))
}

/// Returns the identifiers of this process and of the main thread.
fn main_ids() -> Result<(ProcessIdentifier, ThreadIdentifier), Error> {
    let pid: ProcessIdentifier = ProcessIdentifier::try_from(SELF_PID.load(ORDER))?;
    let tid: ThreadIdentifier = ThreadIdentifier::try_from(MAIN_TID.load(ORDER))?;
    Ok((pid, tid))
}

/// Child thread: pushes [`TRANSFER_LEN`] bytes to the main thread from `address`, or from
/// [`PAYLOAD`] if `address` is zero, and reports whether the push failed with `EFAULT`.
extern "C" fn pushing_child(address: usize) -> usize {
    let Ok((pid, tid)) = main_ids() else {
        return CHILD_FAILED;
    };
    CHILD_STARTED.store(true, ORDER);
    let source: usize = if address == 0 {
        PAYLOAD.as_ptr().addr()
    } else {
        address
    };
    if is_bad_address(&push_raw(pid, tid, source)) {
        CHILD_OK
    } else {
        CHILD_FAILED
    }
}

/// Child thread: pulls [`TRANSFER_LEN`] bytes from the main thread into `address`, or into a buffer
/// of its own if `address` is zero, and reports whether the pull failed with `EFAULT` without
/// writing the buffer.
extern "C" fn pulling_child(address: usize) -> usize {
    let Ok((pid, tid)) = main_ids() else {
        return CHILD_FAILED;
    };
    CHILD_STARTED.store(true, ORDER);
    let mut buffer: [u8; TRANSFER_LEN] = [0; TRANSFER_LEN];
    let result: Result<usize, Error> = if address == 0 {
        ipc::__kcall_pull_timed(pid, tid, &mut buffer, Some(WAIT_TIMEOUT))
    } else {
        pull_raw(pid, tid, address)
    };
    if is_bad_address(&result) && buffer.iter().all(|byte| *byte == 0) {
        CHILD_OK
    } else {
        CHILD_FAILED
    }
}

/// A child thread and its stack.
struct Child {
    /// Identifier of the thread.
    tid: ThreadIdentifier,
    /// Stack of the thread.
    stack: *mut u8,
    /// Layout of the stack.
    layout: Layout,
}

/// Spawns a child thread that runs `entry` with argument `arg`, and lets it run until it blocks in
/// its transfer.
fn spawn(entry: extern "C" fn(usize) -> usize, arg: usize) -> Result<Child, Error> {
    SELF_PID.store(u32::try_from(pm::getpid_uncached()?)?, ORDER);
    MAIN_TID.store(u32::try_from(pm::__kcall_gettid()?)?, ORDER);
    CHILD_STARTED.store(false, ORDER);

    let layout: Layout = Layout::from_size_align(USER_THREAD_STACK_SIZE, PAGE_SIZE)
        .map_err(|_| Error::new(ErrorCode::InvalidArgument, "invalid stack layout"))?;
    // SAFETY: the layout is nonzero and page-aligned.
    let stack: *mut u8 = unsafe { alloc(layout) };
    if stack.is_null() {
        return Err(Error::new(ErrorCode::OutOfMemory, "failed to allocate thread stack"));
    }
    let mut args: ThreadCreateArgs = ThreadCreateArgs {
        user_fn: ThreadCreateArgs::NULL_USER_FN,
        user_fn_arg0: (entry as *const ()).addr(),
        user_fn_arg1: arg,
        user_stack_base: VirtualAddress::from_raw_value(stack.addr()),
        user_stack_size: USER_THREAD_STACK_SIZE,
        user_tda: None,
    };
    let tid: ThreadIdentifier = match pm::__kcall_create_thread(&mut args) {
        Ok(tid) => tid,
        Err(error) => {
            // SAFETY: no thread was created, so the stack is not in use.
            unsafe { dealloc(stack, layout) };
            return Err(error);
        },
    };

    // The scheduler runs the ready thread that has waited the longest, so the child runs at the
    // first yield, and it blocks in its transfer right after it sets the flag.
    while !CHILD_STARTED.load(ORDER) {
        sched::__kcall_sched_yield()?;
    }
    for _ in 0..BLOCK_YIELDS {
        sched::__kcall_sched_yield()?;
    }
    Ok(Child { tid, stack, layout })
}

/// Joins a child thread and returns whether its transfer failed with `EFAULT`.
fn join(child: Child) -> Result<bool, Error> {
    let mut status: usize = CHILD_FAILED;
    pm::__kcall_join_thread(child.tid, &mut status)?;
    // SAFETY: the joined thread no longer uses its stack.
    unsafe { dealloc(child.stack, child.layout) };
    Ok(status == CHILD_OK)
}

//==================================================================================================
// Test Cases
//==================================================================================================

/// Verifies that a transfer into a bad buffer fails with `EFAULT` on both sides, whether the pull
/// or the push waits for the other.
fn test_bad_pull_buffer() -> Result<(), Error> {
    const TEST: &str = "bad_pull_buffer";
    let pid: ProcessIdentifier = pm::getpid_uncached()?;
    let mut result: Result<(), Error> = Ok(());
    for (buffer, address) in bad_destinations() {
        let pusher: Child = spawn(pushing_child, 0)?;
        result = result.and(expect_bad_address(TEST, buffer, pull_raw(pid, pusher.tid, address)));
        result = result.and(check(TEST, join(pusher)?, "the waiting push did not fail"));

        let puller: Child = spawn(pulling_child, address)?;
        let pushed: Result<usize, Error> = push_raw(pid, puller.tid, PAYLOAD.as_ptr().addr());
        result = result.and(expect_bad_address(TEST, buffer, pushed));
        result = result.and(check(TEST, join(puller)?, "the waiting pull did not fail"));
    }
    result
}

/// Verifies that a transfer from a bad buffer fails with `EFAULT` on both sides, whether the push
/// or the pull waits for the other, and that the pull does not write its buffer.
fn test_bad_push_buffer() -> Result<(), Error> {
    const TEST: &str = "bad_push_buffer";
    let pid: ProcessIdentifier = pm::getpid_uncached()?;
    let mut result: Result<(), Error> = Ok(());
    for (buffer, address) in bad_sources() {
        let puller: Child = spawn(pulling_child, 0)?;
        result = result.and(expect_bad_address(TEST, buffer, push_raw(pid, puller.tid, address)));
        result = result.and(check(TEST, join(puller)?, "the waiting pull did not fail cleanly"));

        let pusher: Child = spawn(pushing_child, address)?;
        let mut data: [u8; TRANSFER_LEN] = [0; TRANSFER_LEN];
        let pulled: Result<usize, Error> =
            ipc::__kcall_pull_timed(pid, pusher.tid, &mut data, Some(WAIT_TIMEOUT));
        result = result.and(expect_bad_address(TEST, buffer, pulled));
        let untouched: bool = data.iter().all(|byte| *byte == 0);
        result = result.and(check(TEST, untouched, "the failed pull wrote its buffer"));
        result = result.and(check(TEST, join(pusher)?, "the waiting push did not fail"));
    }
    result
}

/// Verifies that bulk transfers from and to the host I/O backend fail with `EFAULT` for a bad
/// buffer, before the transfer is handed to the host.
fn test_bulk_transfers() -> Result<(), Error> {
    let (pid, tid): (ProcessIdentifier, ThreadIdentifier) =
        (ProcessIdentifier::KERNEL, ThreadIdentifier::KERNEL);
    let mut result: Result<(), Error> = Ok(());
    for (buffer, address) in bad_destinations() {
        result = result.and(expect_bad_address("bulk_pull", buffer, pull_raw(pid, tid, address)));
    }
    for (buffer, address) in bad_sources() {
        result = result.and(expect_bad_address("bulk_push", buffer, push_raw(pid, tid, address)));
    }
    result
}

/// Verifies that the kernel left the read-only page, and the first half of [`STRADDLING_BUFFER`],
/// untouched.
fn test_bad_buffers_untouched() -> Result<(), Error> {
    // SAFETY: `READ_ONLY_DATA` is a valid, initialized, and properly aligned static. The volatile
    // read keeps the compiler from assuming its contents.
    let data: [u8; TRANSFER_LEN] = unsafe { ptr::read_volatile(&raw const READ_ONLY_DATA) };
    // Compare against the byte value, not an array constant, which may share storage with the
    // static under test.
    let mut untouched: bool = data.iter().all(|byte| *byte == SENTINEL_BYTE);
    // SAFETY: `run` mapped the first half of the buffer for the tests, and filled it.
    let half: [u8; TRANSFER_LEN / 2] =
        unsafe { ptr::read_volatile(ptr::with_exposed_provenance(STRADDLING_BUFFER)) };
    untouched &= half.iter().all(|byte| *byte == SENTINEL_BYTE);
    check("bad_buffers_untouched", untouched, "the kernel wrote a bad buffer")
}

//==================================================================================================
// Public Interface
//==================================================================================================

/// A test case: its name, and the function that runs it.
type TestCase = (&'static str, fn() -> Result<(), Error>);

///
/// # Description
///
/// Runs all push/pull buffer regression tests, each one even if an earlier one failed.
///
/// # Returns
///
/// Upon successful completion, empty is returned. Otherwise, the error of the first test that
/// failed is returned instead.
///
pub fn run() -> Result<(), Error> {
    const TESTS: [TestCase; 4] = [
        ("bad_pull_buffer", test_bad_pull_buffer),
        ("bad_push_buffer", test_bad_push_buffer),
        ("bulk_transfers", test_bulk_transfers),
        ("bad_buffers_untouched", test_bad_buffers_untouched),
    ];

    let pid: ProcessIdentifier = pm::getpid_uncached()?;
    let page: VirtualAddress = VirtualAddress::from_raw_value(MAPPED_PAGE);
    mm::__kcall_mmap(pid, page, 1, AccessPermission::RDWR)?;
    // SAFETY: the first half of the buffer lies in the page that was just mapped writable for the
    // tests, which nothing else uses.
    unsafe {
        ptr::write_bytes(
            ptr::with_exposed_provenance_mut::<u8>(STRADDLING_BUFFER),
            SENTINEL_BYTE,
            TRANSFER_LEN / 2,
        )
    };

    let mut result: Result<(), Error> = Ok(());
    for (name, test) in TESTS {
        let outcome: Result<(), Error> = test();
        match &outcome {
            Ok(()) => ::syslog::info!("test-kernel: transfer_buffers: PASS - {name}"),
            Err(error) => {
                ::syslog::error!("test-kernel: transfer_buffers: FAIL - {name} ({error:?})")
            },
        }
        result = result.and(outcome);
    }
    result.and(mm::__kcall_munmap(pid, page))
}
