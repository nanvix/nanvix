// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! # MMIO Isolation Regression Tests
//!
//! Verifies that a memory-mapped I/O region is mapped only into the process that attaches it. The
//! test attaches the pvclock page, which the MicroVM platform registers and which no other process
//! attaches, and checks that processes that it forked before, which cannot acquire the I/O
//! management capability, fault both on the address where the region is mapped in the test process
//! and on the guest-physical address of the region. Otherwise, any process could read or write a
//! device region, such as the RAMFS image of vfsd, while another process holds it.
//!
//! A process that holds an MMIO region cannot fork, so the test forks its children before it
//! attaches the region. Each child installs a `SIGSEGV` handler, probes one address that the test
//! sends to it, and reports whether the probe faulted or read the region.

//==================================================================================================
// Imports
//==================================================================================================

use ::alloc::alloc::Layout;
use ::arch::mem::PAGE_SIZE;
use ::core::{
    mem,
    ptr,
    sync::atomic::{
        AtomicU32,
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
    },
    kcall::{
        ipc,
        mm,
        pm,
        sched,
    },
    mm::{
        Address,
        MmioRegionInfo,
        VirtualAddress,
    },
    pm::{
        Capability,
        ProcessIdentifier,
        SigAction,
        ThreadCreateArgs,
        ThreadIdentifier,
        SIGSEGV,
    },
};

//==================================================================================================
// Constants
//==================================================================================================

/// Ordering used for all atomic operations.
const ORDER: Ordering = Ordering::SeqCst;

/// Encoded 8-byte "PVCLOCK " tag of the pvclock page, which the MicroVM platform registers as an
/// MMIO region.
const PVCLOCK_MMIO_TAG: u64 = u64::from_be_bytes(*b"PVCLOCK ");

/// Guest-physical address of the pvclock page on the MicroVM platform, where the kernel maps the
/// page in its own address space.
const PVCLOCK_PHYSICAL_ADDRESS: usize = 0x1000;

/// Stack size of the main thread of each child.
const CHILD_STACK_SIZE: usize = 4 * PAGE_SIZE;

/// Outcome that a child reports when its probe faulted.
const PROBE_FAULTED: u8 = 1;

/// Outcome that a child reports when its probe read the region.
const PROBE_READ: u8 = 2;

/// Outcome that a child reports when it could not probe its address.
const PROBE_FAILED: u8 = 3;

//==================================================================================================
// Global State
//==================================================================================================

/// Identifier of the test process, written before it forks so that the children can recover it
/// from their copy of its memory.
static PARENT_PID_RAW: AtomicU32 = AtomicU32::new(0);

/// Identifier of the child, which each child writes to its own copy of this variable, so that its
/// `SIGSEGV` handler can report the fault.
static CHILD_PID_RAW: AtomicU32 = AtomicU32::new(0);

//==================================================================================================
// Child
//==================================================================================================

/// Spins forever, yielding the processor on each iteration, until the test process terminates the
/// calling child.
fn spin() -> ! {
    loop {
        let _ = sched::__kcall_sched_yield();
    }
}

/// Reports the outcome of the probe of a child, and the byte that it read if any, to the test
/// process.
fn report(outcome: u8, value: u8) {
    let (Ok(my_pid), Ok(parent_pid)): (
        Result<ProcessIdentifier, Error>,
        Result<ProcessIdentifier, Error>,
    ) = (
        ProcessIdentifier::try_from(CHILD_PID_RAW.load(ORDER)),
        ProcessIdentifier::try_from(PARENT_PID_RAW.load(ORDER)),
    ) else {
        return;
    };

    let mut payload: [u8; Message::PAYLOAD_SIZE] = [0u8; Message::PAYLOAD_SIZE];
    payload[0] = outcome;
    payload[1] = value;
    let message: Message = Message::new(
        MessageSender::new(my_pid, ThreadIdentifier::NONE),
        MessageReceiver::new(parent_pid, ThreadIdentifier::NONE),
        MessageType::Ipc,
        None,
        payload,
    );
    let _ = ipc::__kcall_send(&message);
}

/// Handler that a child installs for `SIGSEGV`: it reports that the probe faulted, and then spins,
/// because returning would make the probe fault again.
extern "C" fn sigsegv_handler(_signum: i32) {
    report(PROBE_FAULTED, 0);
    spin()
}

/// Loads the byte at `address` with a single load instruction, which faults unless the calling
/// process can read that address.
///
/// # Safety
///
/// The caller must handle the fault: `SIGSEGV` must run a handler that never returns, such as
/// [`sigsegv_handler`].
unsafe fn load_byte(address: usize) -> u8 {
    let value: u8;
    // SAFETY: the load only reads memory, and the caller handles the fault that it may raise. It is
    // written in assembly because a Rust read, even a volatile one, must not trap.
    unsafe {
        core::arch::asm!(
            "movb ({address}), {value}",
            address = in(reg) address,
            value = out(reg_byte) value,
            options(nostack, preserves_flags, readonly, att_syntax),
        );
    }
    value
}

/// Entry point of a child. The child installs [`sigsegv_handler`], waits for the address that the
/// test process sends to it, loads a byte from that address, and reports the byte if the load
/// completes.
extern "C" fn child_entry(_arg: usize) -> usize {
    // Drop the cached identifier of the test process, which the child inherits. Unlike fork(), the
    // raw duplicate() kernel call has no hook in the child that would do it.
    pm::invalidate_cached_pid();

    let Ok(my_pid): Result<ProcessIdentifier, Error> = pm::getpid_uncached() else {
        spin()
    };
    let Ok(my_pid_raw): Result<u32, Error> = u32::try_from(my_pid) else {
        spin()
    };
    CHILD_PID_RAW.store(my_pid_raw, ORDER);

    let Ok(signum): Result<i32, _> = i32::try_from(SIGSEGV) else {
        spin()
    };
    let action: SigAction = SigAction {
        sa_handler: sigsegv_handler as *const () as usize,
        sa_mask: 0,
        sa_flags: 0,
        sa_sigaction: 0,
    };
    // SAFETY: `action` is a valid and aligned `SigAction`, and the old-action pointer is null.
    if unsafe { pm::__kcall_sigaction(signum, &raw const action, ptr::null_mut()) }.is_err() {
        report(PROBE_FAILED, 0);
        spin()
    }

    let Ok(message): Result<Message, Error> = ipc::__kcall_recv() else {
        report(PROBE_FAILED, 0);
        spin()
    };
    let payload: [u8; Message::PAYLOAD_SIZE] = { message.payload };
    let mut address: [u8; mem::size_of::<usize>()] = [0u8; mem::size_of::<usize>()];
    address.copy_from_slice(&payload[..mem::size_of::<usize>()]);

    // SAFETY: `sigsegv_handler`, which never returns, handles the fault that the load raises unless
    // the region is mapped in this process.
    let value: u8 = unsafe { load_byte(usize::from_ne_bytes(address)) };
    report(PROBE_READ, value);

    spin()
}

//==================================================================================================
// Test Process
//==================================================================================================

/// Child of the test process, and the stack of its main thread.
struct Child {
    /// Identifier of the child, once it is forked.
    pid: Option<ProcessIdentifier>,
    /// Stack of the main thread of the child.
    stack: *mut u8,
}

impl Child {
    /// Layout of the stack of a child.
    fn stack_layout() -> Result<Layout, Error> {
        Layout::from_size_align(CHILD_STACK_SIZE, PAGE_SIZE)
            .map_err(|_| Error::new(ErrorCode::InvalidArgument, "invalid child stack layout"))
    }

    /// Allocates the stack of a child that is not forked yet.
    fn new() -> Result<Self, Error> {
        let layout: Layout = Self::stack_layout()?;
        // SAFETY: the layout has a non-zero size.
        let stack: *mut u8 = unsafe { ::alloc::alloc::alloc(layout) };
        if stack.is_null() {
            return Err(Error::new(ErrorCode::OutOfMemory, "failed to allocate child stack"));
        }
        Ok(Self { pid: None, stack })
    }

    /// Forks the child.
    fn fork(&mut self) -> Result<(), Error> {
        let args: ThreadCreateArgs = ThreadCreateArgs {
            user_fn: VirtualAddress::from_raw_value(child_entry as *const () as usize),
            user_fn_arg0: 0,
            user_fn_arg1: 0,
            user_stack_base: VirtualAddress::from_raw_value(self.stack as usize),
            user_stack_size: CHILD_STACK_SIZE,
            user_tda: None,
        };
        self.pid = Some(pm::__kcall_duplicate(&args)?);
        Ok(())
    }

    /// Returns the identifier of the child.
    fn pid(&self) -> Result<ProcessIdentifier, Error> {
        self.pid
            .ok_or_else(|| Error::new(ErrorCode::NoSuchEntry, "child was not forked"))
    }

    /// Sends the address that the child probes.
    fn probe(&self, parent_pid: ProcessIdentifier, address: usize) -> Result<(), Error> {
        let mut payload: [u8; Message::PAYLOAD_SIZE] = [0u8; Message::PAYLOAD_SIZE];
        payload[..mem::size_of::<usize>()].copy_from_slice(&address.to_ne_bytes());
        let message: Message = Message::new(
            MessageSender::new(parent_pid, ThreadIdentifier::NONE),
            MessageReceiver::new(self.pid()?, ThreadIdentifier::NONE),
            MessageType::Ipc,
            None,
            payload,
        );
        ipc::__kcall_send(&message)
    }

    /// Terminates the child, if it was forked. The caller holds the process-management capability.
    fn terminate(&mut self) -> Result<(), Error> {
        match self.pid.take() {
            Some(pid) => pm::__kcall_terminate(pid),
            None => Ok(()),
        }
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        if let Ok(layout) = Self::stack_layout() {
            // SAFETY: the stack was allocated with this layout, and the child, which used a copy of
            // it, is terminated or was never forked.
            unsafe { ::alloc::alloc::dealloc(self.stack, layout) };
        }
    }
}

/// Receives the reports of the children, and checks that the probe of each faulted.
fn check_reports(children: &[(&Child, &str)]) -> Result<(), Error> {
    for _ in children {
        let message: Message = ipc::__kcall_recv()?;
        let message_type: MessageType = { message.message_type };
        let source: MessageSender = { message.source };
        let payload: [u8; Message::PAYLOAD_SIZE] = { message.payload };
        let Some((_, probe)) = children
            .iter()
            .find(|(child, _)| child.pid == Some(source.pid))
        else {
            ::syslog::error!("test-kernel: mmio_isolation: unexpected message from {:?}", source);
            return Err(Error::new(ErrorCode::InvalidMessage, "unexpected message"));
        };
        if message_type != MessageType::Ipc {
            return Err(Error::new(ErrorCode::InvalidMessage, "unexpected message type"));
        }
        match payload[0] {
            PROBE_FAULTED => {
                ::syslog::info!("test-kernel: mmio_isolation: child faulted on the {probe} address")
            },
            PROBE_READ => {
                ::syslog::error!(
                    "test-kernel: mmio_isolation: child read {:#04x} at the {probe} address",
                    payload[1]
                );
                return Err(Error::new(
                    ErrorCode::OperationNotPermitted,
                    "a process read an MMIO region that another process holds",
                ));
            },
            PROBE_FAILED => {
                ::syslog::error!(
                    "test-kernel: mmio_isolation: child could not probe the {probe} address"
                );
                return Err(Error::new(ErrorCode::InvalidMessage, "child could not probe"));
            },
            outcome => {
                ::syslog::error!("test-kernel: mmio_isolation: invalid outcome {outcome}");
                return Err(Error::new(ErrorCode::InvalidMessage, "invalid probe outcome"));
            },
        }
    }

    Ok(())
}

/// Attaches the pvclock page, has the children probe it, and detaches it.
fn probe_region(
    parent_pid: ProcessIdentifier,
    window: &Child,
    physical: &Child,
) -> Result<(), Error> {
    mm::__kcall_mmio_alloc(PVCLOCK_MMIO_TAG)?;

    let result: Result<(), Error> = (|| {
        let info: MmioRegionInfo = mm::__kcall_mmio_info(PVCLOCK_MMIO_TAG)?;
        let base: usize = info.base().into_raw_value();

        // SAFETY: the region is attached, so the test process can read its first byte. The read is
        // volatile so that it is not optimized away.
        let value: u8 = unsafe { ptr::read_volatile(ptr::with_exposed_provenance::<u8>(base)) };
        ::syslog::info!(
            "test-kernel: mmio_isolation: pvclock page at {base:#010x}, first byte {value:#04x}"
        );

        window.probe(parent_pid, base)?;
        physical.probe(parent_pid, PVCLOCK_PHYSICAL_ADDRESS)?;
        check_reports(&[(window, "mapped"), (physical, "physical")])
    })();

    let freed: Result<(), Error> = mm::__kcall_mmio_free(PVCLOCK_MMIO_TAG);
    result.and(freed)
}

/// Verifies that the children of the test process, which do not hold the I/O management
/// capability, fault both on the address where the test process maps the pvclock page and on the
/// guest-physical address of the page.
fn test_child_cannot_access_region() -> Result<(), Error> {
    let parent_pid: ProcessIdentifier = pm::getpid_uncached()?;
    PARENT_PID_RAW.store(u32::try_from(parent_pid)?, ORDER);

    let mut window: Child = Child::new()?;
    let mut physical: Child = Child::new()?;

    // Fork the children before attaching the region, because a process that holds an MMIO region
    // cannot fork.
    let result: Result<(), Error> = window
        .fork()
        .and_then(|()| physical.fork())
        .and_then(|()| pm::__kcall_capctl(Capability::IoManagement, true))
        .and_then(|()| {
            let probed: Result<(), Error> = probe_region(parent_pid, &window, &physical);
            let released: Result<(), Error> = pm::__kcall_capctl(Capability::IoManagement, false);
            probed.and(released)
        });

    // Terminate the children, acquiring the process-management capability unless it is held
    // already (`ResourceBusy`).
    let teardown: Result<(), Error> = match pm::__kcall_capctl(Capability::ProcessManagement, true)
    {
        Ok(()) => {
            let terminated: Result<(), Error> = window.terminate().and(physical.terminate());
            terminated.and(pm::__kcall_capctl(Capability::ProcessManagement, false))
        },
        Err(error) if error.code == ErrorCode::ResourceBusy => {
            window.terminate().and(physical.terminate())
        },
        Err(error) => Err(error),
    };

    result.and(teardown)
}

//==================================================================================================
// Public Entry Point
//==================================================================================================

/// Runs the MMIO isolation regression tests.
pub fn run() -> Result<(), Error> {
    ::syslog::info!("test-kernel: mmio_isolation: starting MMIO isolation tests");

    // The test program reports success with `EACCES`, so report this error as another one.
    test_child_cannot_access_region().map_err(|error: Error| {
        if error.code == ErrorCode::PermissionDenied {
            Error::new(ErrorCode::OperationNotPermitted, error.reason)
        } else {
            error
        }
    })?;
    ::syslog::info!("test-kernel: mmio_isolation: PASS - child_cannot_access_region");

    Ok(())
}
