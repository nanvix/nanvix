// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Configuration
//==================================================================================================

#![allow(non_camel_case_types)]

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    ffi::c_int,
    sys_types::clock_t,
};
use ::config::kernel::TIMER_FREQ;

//==================================================================================================
// Constants
//==================================================================================================

///
/// # Description
///
/// Number of clock ticks per second, which is the unit of the times that `times()` reports and the
/// value of `sysconf(_SC_CLK_TCK)`.
///
/// A clock tick is one period of the kernel timer, which is also the resolution that
/// `clock_getres()` reports.
///
pub const CLK_TCK: c_int = TIMER_FREQ as c_int;

// The rate of the kernel timer must be a positive `c_int`.
::static_assert::assert_eq!(TIMER_FREQ > 0 && TIMER_FREQ <= c_int::MAX as u32);

//==================================================================================================
// Structures
//==================================================================================================

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct tms {
    /// User CPU time.
    pub tms_utime: clock_t,
    /// System CPU time.
    pub tms_stime: clock_t,
    /// User CPU time of terminated child processes.
    pub tms_cutime: clock_t,
    /// System CPU time of terminated child processes.
    pub tms_cstime: clock_t,
}
