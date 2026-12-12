// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! # Copy-to-User Regression Tests
//!
//! Kernel calls that store a result in user memory write it through the physical alias of the
//! destination, which bypasses the page-table permissions. The kernel used to check only that the
//! destination lies in user space, so a destination in an unmapped page panicked the kernel, and
//! one in a read-only page was overwritten. It now checks that the whole destination is mapped and
//! writable, and fails the kernel call with `EFAULT` otherwise.
//!
//! The tests below verify, for a destination in an unmapped page and for one in a read-only page,
//! that:
//!
//! 1. `sigprocmask()` and `sigaction()` fail with `EFAULT` when they cannot store the previous mask
//!    or action, and leave the mask and the disposition unchanged.
//! 2. `sigpending()`, the clock reads, and `getentropy()` fail with `EFAULT`.
//! 3. `recv()` fails with `EFAULT` and leaves the message pending.
//! 4. `join_thread()` fails with `EFAULT` and leaves the thread joinable.
//! 5. The kernel leaves the read-only page untouched.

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
    ffi::c_int,
    mem,
    ptr,
};
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    ipc::{
        Message,
        MessageReceiver,
        MessageSender,
        MessageType,
    },
    kcall::{
        ipc,
        pm,
    },
    mm::VirtualAddress,
    number::KcallNumber,
    pm::{
        ProcessIdentifier,
        SigAction,
        SigSet,
        ThreadCreateArgs,
        ThreadIdentifier,
        GETENTROPY_MAX,
        SIGUSR2,
        SIG_DFL,
        SIG_IGN,
        SIG_SETMASK,
    },
    time::SystemTime,
};

//==================================================================================================
// Constants
//==================================================================================================

/// Value of every byte of [`READ_ONLY_DATA`].
const READ_ONLY_BYTE: u8 = 0xa5;

/// Size of [`READ_ONLY_DATA`] in bytes, which is the size of the largest result that the tests ask
/// the kernel to store.
const READ_ONLY_SIZE: usize = mem::size_of::<Message>();

const _: () = assert!(
    mem::size_of::<SigAction>() <= READ_ONLY_SIZE && mem::size_of::<SystemTime>() <= READ_ONLY_SIZE,
    "a result that the tests ask the kernel to store does not fit in the read-only data"
);

/// Marker in the payload of the message of [`test_recv`].
const PAYLOAD_MARKER: u8 = 0x3c;

/// Kernel calls that read a clock.
const CLOCK_READS: [KcallNumber; 4] = [
    KcallNumber::GetTime,
    KcallNumber::GetMonotonicTime,
    KcallNumber::GetProcessCpuTime,
    KcallNumber::GetThreadCpuTime,
];

/// Data that the program image maps read-only, so that the kernel must not store anything there.
static READ_ONLY_DATA: [u8; READ_ONLY_SIZE] = [READ_ONLY_BYTE; READ_ONLY_SIZE];

//==================================================================================================
// Helper Functions
//==================================================================================================

/// Returns the destinations where the kernel must not store anything, each with a description: an
/// unmapped page, between the memory-mapping region and the user stack, and a read-only page.
fn bad_destinations() -> [(&'static str, usize); 2] {
    [
        ("an unmapped page", USER_MMAP_END_RAW),
        ("a read-only page", READ_ONLY_DATA.as_ptr().addr()),
    ]
}

/// Converts an address into a kernel-call argument.
fn to_argument(address: usize) -> Result<u32, Error> {
    u32::try_from(address).map_err(|_| Error::new(ErrorCode::ValueOutOfRange, "address too large"))
}

/// Converts the result of a raw kernel call into a [`Result`].
fn to_result(result: i64) -> Result<(), Error> {
    if result < 0 {
        Err(Error::new(ErrorCode::try_from(result)?, "kernel call failed"))
    } else {
        Ok(())
    }
}

/// Checks that a kernel call of test `test` failed with `EFAULT` for a destination in
/// `destination`.
fn expect_bad_address(
    test: &str,
    destination: &str,
    result: Result<(), Error>,
) -> Result<(), Error> {
    match result {
        Err(error) if error.code == ErrorCode::BadAddress => Ok(()),
        result => {
            ::syslog::error!(
                "test-kernel: copy_to_user: {test}: FAIL - no EFAULT for a destination in \
                 {destination} (result={result:?})"
            );
            Err(Error::new(ErrorCode::InvalidArgument, "kernel call did not fail with EFAULT"))
        },
    }
}

/// Reports a failure of test `test`.
fn fail(test: &str, reason: &'static str) -> Result<(), Error> {
    ::syslog::error!("test-kernel: copy_to_user: {test}: FAIL - {reason}");
    Err(Error::new(ErrorCode::InvalidArgument, reason))
}

/// Reads the signal mask of the calling thread.
fn current_mask() -> Result<SigSet, Error> {
    let mut mask: SigSet = 0;
    // SAFETY: no new mask is given, and `mask` is valid for writes.
    unsafe { pm::__kcall_sigprocmask(SIG_SETMASK, ptr::null(), &raw mut mask) }?;
    Ok(mask)
}

/// Reads the disposition of signal `signum`.
fn current_action(signum: c_int) -> Result<SigAction, Error> {
    let mut action: SigAction = SigAction::default();
    // SAFETY: no new action is given, and `action` is valid for writes.
    unsafe { pm::__kcall_sigaction(signum, ptr::null(), &raw mut action) }?;
    Ok(action)
}

/// Entry point of the thread of [`test_join_thread`], which exits at once.
extern "C" fn exit_at_once(_arg: usize) -> usize {
    0
}

//==================================================================================================
// Test Cases
//==================================================================================================

/// Verifies that `sigprocmask()` fails with `EFAULT`, and leaves the signal mask unchanged, when it
/// cannot store the previous mask.
fn test_sigprocmask() -> Result<(), Error> {
    const TEST: &str = "sigprocmask";
    let before: SigSet = current_mask()?;
    // A mask that differs from the current one, so that installing it would show.
    let mask: SigSet = before ^ (1 << (SIGUSR2 - 1));
    for (destination, address) in bad_destinations() {
        // SAFETY: `mask` is valid for reads. The kernel must not write at `address`.
        let result: Result<(), Error> = unsafe {
            pm::__kcall_sigprocmask(
                SIG_SETMASK,
                &raw const mask,
                ptr::without_provenance_mut(address),
            )
        };
        expect_bad_address(TEST, destination, result)?;
        if current_mask()? != before {
            // SAFETY: `before` is valid for reads, and no previous mask is requested.
            unsafe { pm::__kcall_sigprocmask(SIG_SETMASK, &raw const before, ptr::null_mut()) }?;
            return fail(TEST, "a failed sigprocmask() changed the signal mask");
        }
    }
    Ok(())
}

/// Verifies that `sigaction()` fails with `EFAULT`, and leaves the disposition of the signal
/// unchanged, when it cannot store the previous action.
fn test_sigaction() -> Result<(), Error> {
    const TEST: &str = "sigaction";
    let signum: c_int = c_int::try_from(SIGUSR2)
        .map_err(|_| Error::new(ErrorCode::InvalidArgument, "signal number out of range"))?;
    let before: SigAction = current_action(signum)?;
    // An action that differs from the current one, so that installing it would show.
    let action: SigAction = SigAction {
        sa_handler: if before.sa_handler == SIG_IGN {
            SIG_DFL
        } else {
            SIG_IGN
        },
        ..SigAction::default()
    };
    for (destination, address) in bad_destinations() {
        // SAFETY: `action` is valid for reads. The kernel must not write at `address`.
        let result: Result<(), Error> = unsafe {
            pm::__kcall_sigaction(signum, &raw const action, ptr::without_provenance_mut(address))
        };
        expect_bad_address(TEST, destination, result)?;
        if current_action(signum)?.sa_handler != before.sa_handler {
            // SAFETY: `before` is valid for reads, and no previous action is requested.
            unsafe { pm::__kcall_sigaction(signum, &raw const before, ptr::null_mut()) }?;
            return fail(TEST, "a failed sigaction() changed the disposition");
        }
    }
    Ok(())
}

/// Verifies that `sigpending()` fails with `EFAULT` when it cannot store the pending signals.
fn test_sigpending() -> Result<(), Error> {
    const TEST: &str = "sigpending";
    for (destination, address) in bad_destinations() {
        // SAFETY: the kernel must not write at `address`.
        let result: Result<(), Error> =
            unsafe { pm::__kcall_sigpending(ptr::without_provenance_mut(address)) };
        expect_bad_address(TEST, destination, result)?;
    }
    Ok(())
}

/// Verifies that the clock reads fail with `EFAULT` when they cannot store the time.
fn test_clock_reads() -> Result<(), Error> {
    const TEST: &str = "clock_reads";
    for number in CLOCK_READS {
        for (destination, address) in bad_destinations() {
            // The kernel calls are issued directly, because their wrappers only take valid storage.
            let result: i64 = ::sys::kcall1!(number.into(), to_argument(address)?);
            expect_bad_address(TEST, destination, to_result(result))?;
        }
    }
    Ok(())
}

/// Verifies that `getentropy()` fails with `EFAULT` when it cannot store the random bytes, and with
/// `EINVAL` when asked for more than [`GETENTROPY_MAX`] bytes.
fn test_getentropy() -> Result<(), Error> {
    const TEST: &str = "getentropy";
    let length: u32 = to_argument(READ_ONLY_SIZE)?;
    for (destination, address) in bad_destinations() {
        // The kernel call is issued directly, because its wrapper only takes valid storage.
        let result: i64 =
            ::sys::kcall2!(KcallNumber::GetEntropy.into(), to_argument(address)?, length);
        expect_bad_address(TEST, destination, to_result(result))?;
    }

    // The kernel call is issued directly, because its wrapper rejects long buffers itself.
    let mut buffer: [u8; GETENTROPY_MAX + 1] = [0; GETENTROPY_MAX + 1];
    let result: i64 = ::sys::kcall2!(
        KcallNumber::GetEntropy.into(),
        to_argument(buffer.as_mut_ptr().addr())?,
        to_argument(buffer.len())?
    );
    match to_result(result) {
        Err(error) if error.code == ErrorCode::InvalidArgument => Ok(()),
        _ => fail(TEST, "no EINVAL for a request of more than GETENTROPY_MAX bytes"),
    }
}

/// Verifies that `recv()` fails with `EFAULT` when it cannot store the message, and leaves the
/// message pending.
fn test_recv() -> Result<(), Error> {
    const TEST: &str = "recv";
    let pid: ProcessIdentifier = pm::getpid_uncached()?;
    let mut payload: [u8; Message::PAYLOAD_SIZE] = [0; Message::PAYLOAD_SIZE];
    payload[0] = PAYLOAD_MARKER;
    // The message is addressed to ourselves so that delivery has no external side effects.
    let message: Message = Message::new(
        MessageSender::new(pid, ThreadIdentifier::NONE),
        MessageReceiver::new(pid, ThreadIdentifier::NONE),
        MessageType::Ipc,
        None,
        payload,
    );
    ipc::__kcall_send(&message)?;

    for (destination, address) in bad_destinations() {
        // The kernel call is issued directly, because its wrapper only takes valid storage.
        let result: i64 = ::sys::kcall1!(KcallNumber::Recv.into(), to_argument(address)?);
        expect_bad_address(TEST, destination, to_result(result))?;
    }

    let received: Message = ipc::__kcall_recv()?;
    let received_payload: [u8; Message::PAYLOAD_SIZE] = { received.payload };
    if received_payload[0] != PAYLOAD_MARKER {
        return fail(TEST, "a failed recv() consumed the message");
    }
    Ok(())
}

/// Verifies that `join_thread()` fails with `EFAULT` when it cannot store the exit status of the
/// thread, and leaves the thread joinable.
fn test_join_thread() -> Result<(), Error> {
    const TEST: &str = "join_thread";
    let layout: Layout = Layout::from_size_align(USER_THREAD_STACK_SIZE, PAGE_SIZE)
        .map_err(|_| Error::new(ErrorCode::InvalidArgument, "invalid stack layout"))?;
    // SAFETY: the layout is nonzero and page-aligned.
    let stack: *mut u8 = unsafe { alloc(layout) };
    if stack.is_null() {
        return Err(Error::new(ErrorCode::OutOfMemory, "failed to allocate thread stack"));
    }
    let mut args: ThreadCreateArgs = ThreadCreateArgs {
        user_fn: ThreadCreateArgs::NULL_USER_FN,
        user_fn_arg0: (exit_at_once as *const ()).addr(),
        user_fn_arg1: 0,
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

    let tid_argument: u32 = u32::try_from(i32::from(tid))
        .map_err(|_| Error::new(ErrorCode::InvalidArgument, "thread identifier out of range"))?;
    for (destination, address) in bad_destinations() {
        // The kernel call is issued directly, because its wrapper only takes valid storage.
        let result: i64 =
            ::sys::kcall2!(KcallNumber::JoinThread.into(), tid_argument, to_argument(address)?);
        expect_bad_address(TEST, destination, to_result(result))?;
    }

    let mut status: usize = 0;
    if let Err(error) = pm::__kcall_join_thread(tid, &mut status) {
        ::syslog::error!("test-kernel: copy_to_user: {TEST}: FAIL - thread is lost ({error:?})");
        return Err(Error::new(
            ErrorCode::InvalidArgument,
            "a failed join_thread() lost the thread",
        ));
    }
    // SAFETY: the joined thread no longer accesses its stack.
    unsafe { dealloc(stack, layout) };
    Ok(())
}

/// Verifies that the kernel left the read-only page untouched.
fn test_read_only_data_untouched() -> Result<(), Error> {
    // SAFETY: `READ_ONLY_DATA` is a valid, initialized, and properly aligned static. The volatile
    // read keeps the compiler from assuming its contents.
    let data: [u8; READ_ONLY_SIZE] = unsafe { ptr::read_volatile(&raw const READ_ONLY_DATA) };
    if !data.iter().all(|byte| *byte == READ_ONLY_BYTE) {
        return fail("read_only_data_untouched", "the kernel wrote a read-only page");
    }
    Ok(())
}

//==================================================================================================
// Public Interface
//==================================================================================================

///
/// # Description
///
/// Runs all copy-to-user regression tests.
///
/// # Returns
///
/// Upon successful completion, empty is returned. Otherwise, an error is returned instead.
///
/// # Errors
///
/// Returns the first error encountered by any test case.
///
pub fn run() -> Result<(), Error> {
    ::syslog::info!("test-kernel: copy_to_user: starting copy-to-user regression tests");

    test_sigprocmask()?;
    ::syslog::info!("test-kernel: copy_to_user: PASS - sigprocmask");

    test_sigaction()?;
    ::syslog::info!("test-kernel: copy_to_user: PASS - sigaction");

    test_sigpending()?;
    ::syslog::info!("test-kernel: copy_to_user: PASS - sigpending");

    test_clock_reads()?;
    ::syslog::info!("test-kernel: copy_to_user: PASS - clock_reads");

    test_getentropy()?;
    ::syslog::info!("test-kernel: copy_to_user: PASS - getentropy");

    test_recv()?;
    ::syslog::info!("test-kernel: copy_to_user: PASS - recv");

    test_join_thread()?;
    ::syslog::info!("test-kernel: copy_to_user: PASS - join_thread");

    test_read_only_data_untouched()?;
    ::syslog::info!("test-kernel: copy_to_user: PASS - read_only_data_untouched");

    ::syslog::info!("test-kernel: copy_to_user: all tests passed");

    Ok(())
}
