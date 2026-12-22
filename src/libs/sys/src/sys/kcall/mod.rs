// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Modules
//==================================================================================================

/// Architecture-specific symbols.
#[cfg(target_arch = "x86")]
#[path = "arch/x86.rs"]
pub mod arch;

/// Architecture-specific symbols.
#[cfg(target_arch = "x86_64")]
#[path = "arch/x86_64.rs"]
pub mod arch;

/// Debug facilities.
pub mod debug;

/// Event handling kernel calls.
pub mod event;

/// `fork()` kernel-call wrapper.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
pub mod fork;

/// Inter-Process Communication (IPC) kernel calls.
pub mod ipc;

/// Memory management kernel calls.
pub mod mm;

/// Process management kernel calls.
pub mod pm;

/// Execution scheduling kernel calls.
pub mod sched;

/// Per-process timer kernel calls.
pub mod timer;

//==================================================================================================
// Imports
//==================================================================================================

use crate::error::{
    Error,
    ErrorCode,
};

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Converts an address into the 32-bit register of a kernel call that carries it. An address that
/// does not fit is rejected rather than truncated, because a truncated address may be another
/// valid one, and the kernel would then access or change memory that the caller did not name.
///
/// # Parameters
///
/// - `address`: Address to convert.
///
/// # Returns
///
/// Upon success, the address is returned. Upon failure, an error is returned instead.
///
/// # Errors
///
/// - [`ErrorCode::BadAddress`]: `address` does not fit in 32 bits, so it does not lie in user
///   space.
///
pub(crate) fn address_argument(address: usize) -> Result<u32, Error> {
    u32::try_from(address)
        .map_err(|_| Error::new(ErrorCode::BadAddress, "address exceeds the kernel-call ABI"))
}

///
/// # Description
///
/// Converts a size or a count into the 32-bit register of a kernel call that carries it. A value
/// that does not fit is rejected rather than truncated, because the kernel would then act on fewer
/// bytes or items than the caller asked for.
///
/// # Parameters
///
/// - `size`: Size or count to convert.
///
/// # Returns
///
/// Upon success, the size or count is returned. Upon failure, an error is returned instead.
///
/// # Errors
///
/// - [`ErrorCode::InvalidArgument`]: `size` does not fit in 32 bits.
///
pub(crate) fn size_argument(size: usize) -> Result<u32, Error> {
    u32::try_from(size)
        .map_err(|_| Error::new(ErrorCode::InvalidArgument, "size exceeds the kernel-call ABI"))
}

//==================================================================================================
//  Macros
//==================================================================================================

#[macro_export]
macro_rules! kcall0 {
    ($kcall_number:expr) => {{
        let kcall_number: u32 = $kcall_number;
        unsafe { ::core::hint::black_box($crate::kcall::arch::kcall0(kcall_number)) }
    }};
}

#[macro_export]
macro_rules! kcall1 {
    ($kcall_number:expr, $arg:expr) => {{
        let kcall_number: u32 = $kcall_number;
        let arg: u32 = $arg;
        unsafe { ::core::hint::black_box($crate::kcall::arch::kcall1(kcall_number, arg)) }
    }};
}

#[macro_export]
macro_rules! kcall2 {
    ($kcall_number:expr, $arg0:expr, $arg1:expr) => {{
        let kcall_number: u32 = $kcall_number;
        let arg0: u32 = $arg0;
        let arg1: u32 = $arg1;
        unsafe { ::core::hint::black_box($crate::kcall::arch::kcall2(kcall_number, arg0, arg1)) }
    }};
}

#[macro_export]
macro_rules! kcall3 {
    ($kcall_number:expr, $arg0:expr, $arg1:expr, $arg2:expr) => {{
        let kcall_number: u32 = $kcall_number;
        let arg0: u32 = $arg0;
        let arg1: u32 = $arg1;
        let arg2: u32 = $arg2;
        unsafe {
            ::core::hint::black_box($crate::kcall::arch::kcall3(kcall_number, arg0, arg1, arg2))
        }
    }};
}

#[macro_export]
macro_rules! kcall4 {
    ($kcall_number:expr, $arg0:expr, $arg1:expr, $arg2:expr, $arg3:expr) => {{
        let kcall_number: u32 = $kcall_number;
        let arg0: u32 = $arg0;
        let arg1: u32 = $arg1;
        let arg2: u32 = $arg2;
        let arg3: u32 = $arg3;
        unsafe {
            ::core::hint::black_box($crate::kcall::arch::kcall4(
                kcall_number,
                arg0,
                arg1,
                arg2,
                arg3,
            ))
        }
    }};
}
