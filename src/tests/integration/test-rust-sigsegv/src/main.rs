// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Configuration
//==================================================================================================

#![no_std]
#![no_main]

//==================================================================================================
// Imports
//==================================================================================================

extern crate libc_string;
extern crate nvx;
extern crate nvx_crt0;

use ::core::{
    ptr,
    sync::atomic::{
        AtomicBool,
        AtomicUsize,
        Ordering,
    },
};
use ::sys::{
    config::memory_layout::USER_MMAP_END_RAW,
    error::{
        Error,
        ErrorCode,
    },
    kcall::{
        mm,
        pm,
    },
    mm::{
        AccessPermission,
        VirtualAddress,
    },
    pm::{
        ProcessIdentifier,
        SigAction,
        SIGSEGV,
    },
};

//==================================================================================================
// Constants
//==================================================================================================

/// Wild-pointer target. It sits in the unmapped guard area between the user mmap region and the
/// MMIO window, where the handler can map a page (the kernel maps no ordinary page in the window).
/// A write through it thus always faults with no valid mapping: the kernel cannot resolve it via
/// demand paging or copy-on-write, and — in this no-daemon image — no exception owner has claimed
/// the page-fault vector via `evctrl()`, so the fault maps to a synchronous `SIGSEGV`.
const WILD_PTR: usize = USER_MMAP_END_RAW;

/// Byte the wild write stores, read back after the fault is resolved to confirm the interrupted
/// instruction re-executed correctly after `sigreturn()`.
const WILD_VALUE: u8 = 0x42;

//==================================================================================================
// Global State
//==================================================================================================

/// Records whether the `SIGSEGV` handler ran.
static HANDLER_RAN: AtomicBool = AtomicBool::new(false);

/// Counts how many times the handler ran, so a single fault (rather than a fault loop) is asserted.
static FAULT_COUNT: AtomicUsize = AtomicUsize::new(0);

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Handler installed for `SIGSEGV`. It resolves the wild-pointer fault by mapping the faulting page
/// writable, so that when the kernel restores the interrupted context through `sigreturn()` the
/// original write re-executes and completes instead of faulting again. A synchronous fault handler
/// cannot simply return without resolving the fault, or the faulting instruction would re-fault in
/// an endless loop.
extern "C" fn sigsegv_handler(_signum: i32) {
    FAULT_COUNT.fetch_add(1, Ordering::SeqCst);
    if let Ok(pid) = pm::getpid() {
        // Best-effort: a failure here leaves the page unmapped, so the resumed write faults again
        // and the test's assertions fail loudly rather than the suite passing silently.
        let _ = mm::__kcall_mmap(pid, VirtualAddress::new(WILD_PTR), 1, AccessPermission::RDWR);
    }
    HANDLER_RAN.store(true, Ordering::SeqCst);
}

/// Returns the address of [`sigsegv_handler`] for the `sa_handler` slot. Forming a pointer-sized
/// value from a function item is exactly what the disposition's handler slot expects.
fn sigsegv_handler_addr() -> usize {
    sigsegv_handler as *const () as usize
}

//==================================================================================================
// Entry Point
//==================================================================================================

///
/// # Description
///
/// Entry point of the synchronous-`SIGSEGV` test. Validates that a wild-pointer write — a page
/// fault that the kernel cannot resolve and that no exception owner has claimed — is mapped to a
/// catchable `SIGSEGV` delivered to the faulting thread, runs the installed handler, and resumes the
/// interrupted instruction once the handler resolves the fault.
///
/// This exercises the synchronous (exception-driven) signal path end-to-end: vector-to-signal
/// mapping, faulting-context capture, signal-frame build, handler invocation, and `sigreturn()`
/// resumption of the faulting instruction.
///
/// # Expected Behavior
///
/// The handler runs exactly once, maps the faulting page, and the resumed write stores
/// [`WILD_VALUE`] at [`WILD_PTR`]. The process then exits successfully (exit code 0).
///
#[no_mangle]
pub fn main() -> Result<(), Error> {
    // Install a catching disposition for SIGSEGV.
    let act: SigAction = SigAction {
        sa_handler: sigsegv_handler_addr(),
        sa_mask: 0,
        sa_flags: 0,
        sa_sigaction: 0,
    };
    let signum: i32 = i32::try_from(SIGSEGV)
        .map_err(|_| Error::new(ErrorCode::InvalidArgument, "signal number out of range"))?;
    // SAFETY: `act` is a valid, properly aligned `SigAction`; the old-action pointer is null.
    unsafe { pm::__kcall_sigaction(signum, &raw const act, ptr::null_mut()) }?;

    // Write through a wild pointer. The access faults with no valid mapping; the kernel converts it
    // into a synchronous SIGSEGV delivered to this thread. The handler maps the page so this write
    // completes when the interrupted instruction re-executes after the kernel restores the context.
    let wild: *mut u8 = ptr::with_exposed_provenance_mut(WILD_PTR);
    // SAFETY: the write intentionally faults; the handler resolves the fault before the instruction
    // is restarted.
    unsafe { ptr::write_volatile(wild, WILD_VALUE) };

    // The handler must have run.
    if !HANDLER_RAN.load(Ordering::SeqCst) {
        return Err(Error::new(ErrorCode::NoSuchEntry, "SIGSEGV handler did not run"));
    }

    // The fault must have been delivered exactly once (the resumed write must not fault again).
    if FAULT_COUNT.load(Ordering::SeqCst) != 1 {
        return Err(Error::new(
            ErrorCode::TryAgain,
            "SIGSEGV did not resolve in a single delivery",
        ));
    }

    // The interrupted write must have completed after the handler resolved the fault, confirming the
    // faulting context was captured and restored correctly.
    // SAFETY: the handler mapped this page, so the read is now valid.
    let observed: u8 = unsafe { ptr::read_volatile(wild) };
    if observed != WILD_VALUE {
        return Err(Error::new(
            ErrorCode::BadAddress,
            "wild write did not complete after the handler",
        ));
    }

    // Release the page the handler mapped so the test leaves no lingering mapping.
    let pid: ProcessIdentifier = pm::getpid()?;
    let _ = mm::__kcall_munmap(pid, VirtualAddress::new(WILD_PTR));

    Ok(())
}
