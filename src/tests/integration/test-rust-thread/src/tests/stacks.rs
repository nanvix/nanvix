// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Verifies that the stacks of threads are mapped on demand: a new stack has only its top page
//! mapped, which its thread touches first, and a page of the stack of a thread that
//! `pthread_create()` creates is mapped only once the thread touches it.

//==================================================================================================
// Imports
//==================================================================================================

use ::arch::mem::PAGE_SIZE;
use ::config::memory_layout::USER_THREAD_STACK_SIZE;
use ::core::ptr;
use ::sys::{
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
        Address,
        VirtualAddress,
    },
    pm::ProcessIdentifier,
};
use ::sysapi::sys_types::{
    pthread_attr_t,
    pthread_t,
};
use ::syscall::{
    pthread::{
        pthread_attr_destroy,
        pthread_create,
        pthread_getattr_np,
        pthread_join,
        pthread_self,
    },
    safe::mem::stack::Stack,
};

//==================================================================================================
// Constants
//==================================================================================================

/// Byte that the thread writes to the lowest page of its stack.
const MARKER: u8 = 0xa5;

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Checks whether the page at `page` is mapped, by mapping it if it is not, and unmapping it again.
fn is_mapped(page: usize) -> Result<bool, Error> {
    let pid: ProcessIdentifier = pm::getpid()?;
    let vaddr: VirtualAddress = VirtualAddress::from_raw_value(page);
    match mm::__kcall_mmap(pid, vaddr, 1, AccessPermission::RDWR) {
        Ok(()) => mm::__kcall_munmap(pid, vaddr).map(|()| false),
        Err(error) if error.code == ErrorCode::ResourceBusy => Ok(true),
        Err(error) => Err(error),
    }
}

/// Checks that a new stack has its top page mapped, which its thread touches first, and not the
/// page below it.
fn check_new_stack() -> Result<(), Error> {
    let stack: Stack = Stack::new(USER_THREAD_STACK_SIZE)?;
    let top: usize = stack.base().into_raw_value() + stack.size() - PAGE_SIZE;
    if !is_mapped(top)? || is_mapped(top - PAGE_SIZE)? {
        let reason: &str = "a new stack does not have its top page mapped, and only it";
        return Err(Error::new(ErrorCode::InvalidArgument, reason));
    }
    Ok(())
}

/// Checks that the lowest page of the stack of the calling thread, far below its frames, is mapped
/// only once the thread touches it.
fn check_own_stack() -> Result<(), Error> {
    // SAFETY: zeroed memory is a valid uninitialized pthread_attr_t.
    let mut attr: pthread_attr_t = unsafe { ::core::mem::zeroed() };
    pthread_getattr_np(pthread_self(), &mut attr)?;
    let deep: *mut u8 = attr.stackaddr.cast::<u8>();
    pthread_attr_destroy(&mut attr)?;

    if is_mapped(deep.addr())? {
        let reason: &str = "a page of the stack that the thread did not touch is mapped";
        return Err(Error::new(ErrorCode::InvalidArgument, reason));
    }
    // SAFETY: `deep` lies on the stack of the calling thread, far below its frames.
    unsafe { ptr::write_volatile(deep, MARKER) };
    // SAFETY: as above.
    if unsafe { ptr::read_volatile(deep) } != MARKER || !is_mapped(deep.addr())? {
        let reason: &str = "the page of the stack that the thread touched is not mapped";
        return Err(Error::new(ErrorCode::InvalidArgument, reason));
    }
    Ok(())
}

/// Entry point of the thread that checks its own stack. Returns zero on success.
extern "C" fn stack_checker(_arg: usize) -> usize {
    usize::from(check_own_stack().is_err())
}

/// Verifies that the stacks of threads are mapped on demand.
pub fn run() -> Result<(), Error> {
    check_new_stack()?;
    let thread: pthread_t = pthread_create(stack_checker, 0, USER_THREAD_STACK_SIZE)?;
    match pthread_join(thread)? {
        0 => Ok(()),
        _ => Err(Error::new(ErrorCode::InvalidArgument, "thread stack is not mapped on demand")),
    }
}
