// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! # Thread Stack Regression Tests
//!
//! The kernel maps the pages of the stack of a thread on demand while the thread lives, as it does
//! those of the stack region of the main thread. The tests below run threads on stacks of which no
//! page is mapped, right above a guard page, and verify that:
//!
//! 1. A thread that touches its stack deep down once gets only the pages that it touched mapped.
//! 2. Kernel calls that write to, or read from, pages of its stack that the thread never touched
//!    succeed, also when the host reads them through their frames, but not one that writes to its
//!    guard page, nor one that writes to its stack once it exited.
//! 3. A signal frame that the kernel builds on a page that the thread never touched is delivered.
//! 4. The child of a thread that forks resumes on its copy of the stack of the thread, whose pages
//!    the kernel maps on demand too.
//! 5. A rendezvous between threads of two processes copies data from and to pages of their stacks
//!    that they never touched.

//==================================================================================================
// Imports
//==================================================================================================

use ::arch::mem::PAGE_SIZE;
use ::core::{
    hint,
    ops::Range,
    ptr,
    sync::atomic::{
        AtomicUsize,
        Ordering,
    },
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
        RequestIdentifier,
    },
    kcall::{
        fork,
        ipc,
        mm,
        pm,
        sched,
    },
    mm::{
        AccessPermission,
        Address,
        VirtualAddress,
    },
    number::KcallNumber,
    pm::{
        Capability,
        ProcessIdentifier,
        SigAction,
        SigSet,
        ThreadCreateArgs,
        ThreadIdentifier,
        SIGUSR1,
        SIG_BLOCK,
        SIG_SETMASK,
        SIG_UNBLOCK,
    },
};

//==================================================================================================
// Constants
//==================================================================================================

/// Size of the stacks of the threads of these tests.
const STACK_SIZE: usize = 32 * PAGE_SIZE;

/// Byte that a thread writes deep down its stack.
const MARKER: u8 = 0x5a;

/// Size of the buffer that the thread of [`test_kernel_copies`] pushes to the host.
const PUSH_SIZE: usize = 64;

/// Size of the buffers of [`test_rendezvous`], whose halves lie on two pages.
const SPAN: usize = 64;

/// Offsets of a stack pointer in its page from which a signal frame, which is larger than the end
/// of the range, extends to the page below, also once the kernel call that unblocks the signal
/// pushed its frame, which is smaller than the start of the range.
const FRAME_WINDOW: Range<usize> = 320..576;

/// Maximum depth of the recursion of [`unblock_on_page_bottom`].
const MAX_DEPTH: usize = 1024;

/// Seconds after which a child that does not report kills the test, instead of hanging it.
const CHILD_WATCHDOG_SECONDS: u32 = 5;

/// Signals that the thread of [`test_signal_frame`] unblocks.
static SIGUSR1_SET: SigSet = 1 << (SIGUSR1 - 1);

/// Address of a local of the signal handler of [`test_signal_frame`].
static HANDLER_LOCAL: AtomicUsize = AtomicUsize::new(0);

//==================================================================================================
// Helpers
//==================================================================================================

/// Stack of the thread of a test, of which no page is mapped, right above a guard page.
struct LazyStack {
    /// Lowest address of the guard page.
    guard: usize,
}

impl LazyStack {
    /// Reserves a stack right above a guard page, without mapping any page.
    fn new() -> Result<Self, Error> {
        let guard: VirtualAddress = ::sysalloc::vaddr::reserve(PAGE_SIZE + STACK_SIZE)?;
        Ok(Self {
            guard: guard.into_raw_value(),
        })
    }

    /// Returns the lowest address of the stack.
    fn base(&self) -> usize {
        self.guard + PAGE_SIZE
    }

    /// Runs a thread on the stack, which calls `entry` with the lowest address of the stack, and
    /// returns the exit status of the thread.
    fn run(&self, entry: extern "C" fn(usize) -> usize) -> Result<usize, Error> {
        let mut args: ThreadCreateArgs = ThreadCreateArgs {
            user_fn: ThreadCreateArgs::NULL_USER_FN,
            user_fn_arg0: entry as *const () as usize,
            user_fn_arg1: self.base(),
            user_stack_base: VirtualAddress::from_raw_value(self.base()),
            user_stack_size: STACK_SIZE,
            user_tda: None,
        };
        let tid: ThreadIdentifier = pm::__kcall_create_thread(&mut args)?;
        // The kernel stores an exit status of 32 bits, so the other bytes of the status stay zero.
        let mut status: usize = 0;
        loop {
            match pm::__kcall_join_thread(tid, &mut status) {
                Ok(()) => return Ok(status),
                Err(error) if error.code == ErrorCode::Interrupted => {},
                Err(error) => return Err(error),
            }
        }
    }

    /// Unmaps the pages of the stack that a thread touched, and releases the range of the stack.
    fn release(self) -> Result<(), Error> {
        let pid: ProcessIdentifier = pm::getpid()?;
        let base: VirtualAddress = VirtualAddress::from_raw_value(self.base());
        if let Err(error) = mm::__kcall_munmap_range(pid, base, STACK_SIZE / PAGE_SIZE) {
            if error.code != ErrorCode::NoSuchEntry {
                return Err(error);
            }
        }
        ::sysalloc::vaddr::release(
            VirtualAddress::from_raw_value(self.guard),
            PAGE_SIZE + STACK_SIZE,
        )
    }
}

/// Reads the monotonic clock into `address`, with a raw kernel call, as its wrapper takes a
/// reference.
fn read_clock_into(address: usize) -> Result<(), Error> {
    let address: u32 = u32::try_from(address)
        .map_err(|_| Error::new(ErrorCode::ValueOutOfRange, "address too large"))?;
    let result: i64 = ::sys::kcall1!(KcallNumber::GetMonotonicTime.into(), address);
    if result < 0 {
        return Err(Error::new(ErrorCode::try_from(result)?, "failed to read the clock"));
    }
    Ok(())
}

/// Checks whether the page at `page` is mapped.
fn is_mapped(page: usize) -> Result<bool, Error> {
    let pid: ProcessIdentifier = pm::getpid()?;
    let vaddr: VirtualAddress = VirtualAddress::from_raw_value(page);
    match mm::__kcall_mmap(pid, vaddr, 1, AccessPermission::RDWR) {
        Ok(()) => mm::__kcall_munmap(pid, vaddr).map(|()| false),
        Err(error) if error.code == ErrorCode::ResourceBusy => Ok(true),
        Err(error) => Err(error),
    }
}

/// Reports a failure of test `test`.
fn fail(test: &str, reason: &'static str) -> Result<(), Error> {
    ::syslog::error!("test-kernel: thread_stacks: {test}: FAIL - {reason}");
    Err(Error::new(ErrorCode::InvalidArgument, reason))
}

/// Terminates a child, with the capability that this takes.
fn terminate(child: ProcessIdentifier) -> Result<(), Error> {
    // `ResourceBusy` means that the capability is held already, so it must stay held.
    let acquired: bool = match pm::__kcall_capctl(Capability::ProcessManagement, true) {
        Ok(()) => true,
        Err(error) if error.code == ErrorCode::ResourceBusy => false,
        Err(error) => return Err(error),
    };
    let terminated: Result<(), Error> = pm::__kcall_terminate(child);
    if acquired {
        pm::__kcall_capctl(Capability::ProcessManagement, false)?;
    }
    terminated
}

//==================================================================================================
// Thread Entry Points
//==================================================================================================

/// Entry point of the thread of [`test_deep_touch`]: writes [`MARKER`] once to the lowest page of
/// its stack, which starts at `base`, far below its frames, and reads it back. Returns zero on
/// success.
extern "C" fn touch_deep(base: usize) -> usize {
    let deep: *mut u8 = base as *mut u8;
    // SAFETY: `deep` lies on the stack of the thread, far below its frames.
    unsafe { ptr::write_volatile(deep, MARKER) };
    // SAFETY: as above.
    usize::from(unsafe { ptr::read_volatile(deep) } != MARKER)
}

/// Entry point of the thread of [`test_kernel_copies`], whose stack starts at `base`. Returns zero
/// on success.
extern "C" fn copy_on_untouched_pages(base: usize) -> usize {
    usize::from(copy_on_untouched_pages_of(base).is_err())
}

/// Makes kernel calls that copy data to and from pages of the stack that starts at `base`, which
/// the thread never touched, and one that writes to the guard page below.
fn copy_on_untouched_pages_of(base: usize) -> Result<(), Error> {
    // The clock read stores the time on the lowest page. `sigprocmask()` checks that it can store
    // the previous mask on the next page before it changes the mask, and reads the empty set of
    // signals to block from the page after. The host reads the buffer of a push on the fourth page
    // through its frames.
    read_clock_into(base)?;
    let oldset: *mut SigSet = (base + PAGE_SIZE) as *mut SigSet;
    let set: *const SigSet = (base + 2 * PAGE_SIZE) as *const SigSet;
    // SAFETY: both pointers are aligned and lie on the stack of the thread, below its frames.
    unsafe { pm::__kcall_sigprocmask(SIG_BLOCK, set, oldset) }?;
    // SAFETY: the buffer lies on the stack of the thread, below its frames, and the kernel copies
    // it without interpreting it.
    unsafe {
        ipc::__kcall_push_tagged_raw(
            ProcessIdentifier::KERNEL,
            ThreadIdentifier::KERNEL,
            (base + 3 * PAGE_SIZE) as *const u8,
            PUSH_SIZE,
            RequestIdentifier::NONE,
        )
    }?;
    match read_clock_into(base - PAGE_SIZE) {
        Err(error) if error.code == ErrorCode::BadAddress => Ok(()),
        _ => fail("kernel_copies", "a kernel call wrote to the guard page"),
    }
}

/// Signal handler of [`test_signal_frame`]: records the address of one of its locals, which lies
/// below the signal frame.
extern "C" fn record_frame(_signum: i32) {
    let local: u8 = 0;
    HANDLER_LOCAL.store(hint::black_box(ptr::addr_of!(local)).addr(), Ordering::Relaxed);
}

/// Recurses until the stack pointer lies in [`FRAME_WINDOW`] of a page, and unblocks the signals
/// in `set` there, so that the frame of the signal that is pending extends to the page below, which
/// the thread never touched. Returns the address of a local of the deepest frame, or zero on
/// failure.
#[inline(never)]
fn unblock_on_page_bottom(depth: usize, set: u32) -> usize {
    let local: u8 = 0;
    let here: usize = hint::black_box(ptr::addr_of!(local)).addr();
    let deepest: usize = if FRAME_WINDOW.contains(&(here % PAGE_SIZE)) || depth == 0 {
        // A raw kernel call keeps the frames below this one small.
        let how: u32 = SIG_UNBLOCK as u32;
        if ::sys::kcall3!(KcallNumber::Sigprocmask.into(), how, set, 0) < 0 {
            0
        } else {
            here
        }
    } else {
        unblock_on_page_bottom(depth - 1, set)
    };
    // The frame outlives the recursive call, so that the recursion cannot become a loop.
    hint::black_box(&local);
    deepest
}

/// Entry point of the thread of [`test_signal_frame`]: queues `SIGUSR1`, which it blocks, and
/// unblocks it at the bottom of a page, so that it is delivered on a page of its stack that it
/// never touched. Returns zero on success.
extern "C" fn take_signal_on_untouched_page(_base: usize) -> usize {
    // The thread queues the signal itself, so that it is pending before the thread unblocks it,
    // whatever the order in which the threads run.
    let queued: bool = match pm::__kcall_gettid() {
        Ok(tid) => pm::__kcall_kill_thread(tid, SIGUSR1 as i32).is_ok(),
        Err(_) => false,
    };
    let here: usize = match u32::try_from(ptr::addr_of!(SIGUSR1_SET).addr()) {
        Ok(set) if queued => unblock_on_page_bottom(MAX_DEPTH, set),
        _ => 0,
    };
    let handler: usize = HANDLER_LOCAL.load(Ordering::Relaxed);
    usize::from(here == 0 || handler == 0 || handler >= here & !(PAGE_SIZE - 1))
}

/// Entry point of the thread of [`test_fork`], whose stack starts at `base`: forks a child, which
/// touches the lowest page of its copy of the stack. Returns zero if the child reports that it did.
extern "C" fn fork_on_untouched_stack(base: usize) -> usize {
    usize::from(fork_and_check(base).is_err())
}

/// Forks the child of [`fork_on_untouched_stack`], and checks its report.
fn fork_and_check(base: usize) -> Result<(), Error> {
    let parent: ProcessIdentifier = pm::getpid_uncached()?;
    let tid: ThreadIdentifier = pm::__kcall_gettid()?;
    let child: ProcessIdentifier = fork::__kcall_fork()?;
    if child == ProcessIdentifier::from(0) {
        report_from_child(base, parent, tid);
    }

    // A child that faults never reports: the alarm then kills the test, instead of hanging it.
    pm::__kcall_alarm(CHILD_WATCHDOG_SECONDS)?;
    let report: Result<Message, Error> = ipc::__kcall_recv();
    pm::__kcall_alarm(0)?;
    let terminated: Result<(), Error> = terminate(child);
    if report?.payload[0] != MARKER {
        return fail("fork", "the child did not read back what it wrote");
    }
    terminated
}

/// Writes [`MARKER`] to the lowest page of the copy of the stack that starts at `base`, on which
/// the child resumed, and reports what it reads back to thread `tid` of `parent`.
fn report_from_child(base: usize, parent: ProcessIdentifier, tid: ThreadIdentifier) -> ! {
    let deep: *mut u8 = base as *mut u8;
    // SAFETY: `deep` lies on the copy of the stack of the thread, far below its frames.
    unsafe { ptr::write_volatile(deep, MARKER) };
    let mut payload: [u8; Message::PAYLOAD_SIZE] = [0; Message::PAYLOAD_SIZE];
    // SAFETY: as above.
    payload[0] = unsafe { ptr::read_volatile(deep) };
    if let Ok(pid) = pm::getpid_uncached() {
        let sender: MessageSender = MessageSender::new(pid, ThreadIdentifier::NONE);
        let receiver: MessageReceiver = MessageReceiver::new(parent, tid);
        let report: Message = Message::new(sender, receiver, MessageType::Ipc, None, payload);
        let _ = ipc::__kcall_send(&report);
    }
    // Wait for the parent to terminate the child.
    loop {
        let _ = sched::__kcall_sched_yield();
    }
}

/// Entry point of the thread of [`test_rendezvous`], whose stack starts at `base`: forks a child,
/// and pulls what the child pushes. Returns zero on success.
extern "C" fn pull_from_child(base: usize) -> usize {
    usize::from(pull_and_check(base).is_err())
}

/// Forks the child of [`pull_from_child`], and pulls what it pushes into a buffer whose halves lie
/// on two pages of the stack that starts at `base`, which the thread never touched.
fn pull_and_check(base: usize) -> Result<(), Error> {
    let parent: ProcessIdentifier = pm::getpid_uncached()?;
    let tid: ThreadIdentifier = pm::__kcall_gettid()?;
    let child: ProcessIdentifier = fork::__kcall_fork()?;
    if child == ProcessIdentifier::from(0) {
        push_from_child((base + PAGE_SIZE - SPAN / 2) as *mut u8, parent, tid);
    }
    let buffer: *mut u8 = (base + 5 * PAGE_SIZE - SPAN / 2) as *mut u8;
    // A child that faults never reports: the alarm then kills the test, instead of hanging it.
    pm::__kcall_alarm(CHILD_WATCHDOG_SECONDS)?;
    // The kernel stamps the report with the thread of the child that sends it.
    let pulled: Result<usize, Error> = ipc::__kcall_recv().and_then(|report: Message| {
        let sender: MessageSender = report.source;
        // SAFETY: the buffer lies on the stack of the thread, below its frames.
        unsafe {
            ipc::__kcall_pull_tagged_raw(child, sender.tid, buffer, SPAN, RequestIdentifier::NONE)
        }
    });
    pm::__kcall_alarm(0)?;
    let terminated: Result<(), Error> = terminate(child);
    let pulled: usize = pulled?;
    // SAFETY: as above.
    let data: [u8; SPAN] = unsafe { ptr::read_volatile(buffer.cast::<[u8; SPAN]>()) };
    let mut expected: [u8; SPAN] = [0; SPAN];
    expected[..SPAN / 2].fill(MARKER);
    if pulled != SPAN || data != expected {
        return fail("rendezvous", "the pull did not get what the child pushed");
    }
    terminated
}

/// Writes [`MARKER`] to the first half of `buffer`, whose second half lies on a page that the child
/// never touched, reports to thread `tid` of `parent`, and pushes the buffer to that thread.
fn push_from_child(buffer: *mut u8, parent: ProcessIdentifier, tid: ThreadIdentifier) -> ! {
    // SAFETY: the buffer lies on the copy of the stack of the thread, below its frames.
    unsafe { ptr::write_bytes(buffer, MARKER, SPAN / 2) };
    if let Ok(pid) = pm::getpid_uncached() {
        let sender: MessageSender = MessageSender::new(pid, ThreadIdentifier::NONE);
        let receiver: MessageReceiver = MessageReceiver::new(parent, tid);
        let payload: [u8; Message::PAYLOAD_SIZE] = [0; Message::PAYLOAD_SIZE];
        let report: Message = Message::new(sender, receiver, MessageType::Ipc, None, payload);
        let _ = ipc::__kcall_send(&report);
    }
    // SAFETY: as above.
    let _ =
        unsafe { ipc::__kcall_push_tagged_raw(parent, tid, buffer, SPAN, RequestIdentifier::NONE) };
    // Wait for the parent to terminate the child.
    loop {
        let _ = sched::__kcall_sched_yield();
    }
}

//==================================================================================================
// Test Cases
//==================================================================================================

/// Verifies that a thread that touches its stack deep down once gets only the pages that it
/// touched mapped.
fn test_deep_touch() -> Result<(), Error> {
    const TEST: &str = "deep_touch";
    let stack: LazyStack = LazyStack::new()?;
    let status: usize = stack.run(touch_deep)?;
    let deep_mapped: bool = is_mapped(stack.base())?;
    let middle_mapped: bool = is_mapped(stack.base() + STACK_SIZE / 2)?;
    stack.release()?;
    if status != 0 {
        return fail(TEST, "the thread did not read back what it wrote deep down its stack");
    }
    if !deep_mapped || middle_mapped {
        return fail(TEST, "the pages that are mapped are not those that the thread touched");
    }
    Ok(())
}

/// Verifies that kernel calls copy data to and from pages of a stack that its thread never
/// touched, but not to the guard page below the stack, nor to the stack once the thread exited.
fn test_kernel_copies() -> Result<(), Error> {
    const TEST: &str = "kernel_copies";
    let stack: LazyStack = LazyStack::new()?;
    let status: usize = stack.run(copy_on_untouched_pages)?;
    let after_exit: Result<(), Error> = read_clock_into(stack.base() + 4 * PAGE_SIZE);
    stack.release()?;
    if status != 0 {
        return fail(TEST, "a kernel call failed on a page that the thread never touched");
    }
    match after_exit {
        Err(error) if error.code == ErrorCode::BadAddress => Ok(()),
        _ => fail(TEST, "a kernel call wrote to the stack of a thread that exited"),
    }
}

/// Verifies that a signal frame that the kernel builds on a page of a stack that its thread never
/// touched is delivered.
fn test_signal_frame() -> Result<(), Error> {
    let stack: LazyStack = LazyStack::new()?;
    let signum: i32 = SIGUSR1 as i32;
    let action: SigAction = SigAction {
        sa_handler: record_frame as *const () as usize,
        ..SigAction::default()
    };
    let mut previous: SigAction = SigAction::default();
    // SAFETY: both actions are valid for the duration of the kernel call.
    unsafe { pm::__kcall_sigaction(signum, &action, &mut previous) }?;
    // The thread inherits the mask, so that the signal that it queues stays pending until the
    // thread unblocks it.
    let mut mask: SigSet = 0;
    // SAFETY: both sets are valid for the duration of the kernel call.
    unsafe { pm::__kcall_sigprocmask(SIG_BLOCK, &SIGUSR1_SET, &mut mask) }?;
    let status: Result<usize, Error> = stack.run(take_signal_on_untouched_page);
    // SAFETY: the saved mask is valid for the duration of the kernel call.
    unsafe { pm::__kcall_sigprocmask(SIG_SETMASK, &mask, ptr::null_mut()) }?;
    // SAFETY: the saved action is valid for the duration of the kernel call.
    unsafe { pm::__kcall_sigaction(signum, &previous, ptr::null_mut()) }?;
    stack.release()?;
    if status? != 0 {
        return fail("signal_frame", "the signal was not delivered on an untouched page");
    }
    Ok(())
}

/// Verifies that the child of a thread that forks resumes on its copy of the stack of the thread,
/// whose pages the kernel maps on demand too.
fn test_fork() -> Result<(), Error> {
    let stack: LazyStack = LazyStack::new()?;
    let status: usize = stack.run(fork_on_untouched_stack)?;
    stack.release()?;
    if status != 0 {
        return fail("fork", "the child did not report");
    }
    Ok(())
}

/// Verifies that a rendezvous between threads of two processes copies data from and to pages of
/// their stacks that they never touched.
fn test_rendezvous() -> Result<(), Error> {
    let stack: LazyStack = LazyStack::new()?;
    let status: usize = stack.run(pull_from_child)?;
    stack.release()?;
    if status != 0 {
        return fail("rendezvous", "the rendezvous failed");
    }
    Ok(())
}

//==================================================================================================
// Public Interface
//==================================================================================================

///
/// # Description
///
/// Runs all thread stack regression tests.
///
/// # Returns
///
/// Upon successful completion, empty is returned. Otherwise, the first error that a test returned
/// is returned instead.
///
pub fn run() -> Result<(), Error> {
    ::syslog::info!("test-kernel: thread_stacks: starting thread stack regression tests");
    test_deep_touch()?;
    ::syslog::info!("test-kernel: thread_stacks: PASS - deep_touch");
    test_kernel_copies()?;
    ::syslog::info!("test-kernel: thread_stacks: PASS - kernel_copies");
    test_signal_frame()?;
    ::syslog::info!("test-kernel: thread_stacks: PASS - signal_frame");
    test_fork()?;
    ::syslog::info!("test-kernel: thread_stacks: PASS - fork");
    test_rendezvous()?;
    ::syslog::info!("test-kernel: thread_stacks: PASS - rendezvous");
    Ok(())
}
