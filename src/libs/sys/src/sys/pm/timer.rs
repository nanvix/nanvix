// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::time::SystemTime;
use ::core::mem;
use ::sysapi::signal::sigval;

//==================================================================================================
// Constants
//==================================================================================================

pub use ::sysapi::{
    limits::{
        DELAYTIMER_MAX,
        TIMER_MAX,
    },
    signal::{
        SIGEV_NONE,
        SIGEV_SIGNAL,
        SIGEV_THREAD,
        SI_TIMER,
    },
    time::{
        clock_ids::{
            CLOCK_MONOTONIC,
            CLOCK_REALTIME,
        },
        TIMER_ABSTIME,
    },
};

//==================================================================================================
// Structures
//==================================================================================================

///
/// # Description
///
/// Notification of the expirations of a per-process timer, exchanged with the `timer_create()`
/// kernel call.
///
/// User space passes the value as the C `union sigval` (`V` is [`sigval`]), which is copied without
/// being read: a caller may set only one of its members, or none of them for [`SIGEV_NONE`]. The
/// kernel reads the same bytes from user memory as a `usize`, the default `V`.
///
#[repr(C)]
#[derive(Debug, Copy, Clone, Default, PartialEq, Eq)]
pub struct TimerEvent<V = usize> {
    /// Notification method: [`SIGEV_NONE`] or [`SIGEV_SIGNAL`].
    pub notify: i32,
    /// Signal posted on each expiration when `notify` is [`SIGEV_SIGNAL`].
    pub signo: i32,
    /// Value that accompanies the signal in the `si_value` member of its `siginfo_t`.
    pub value: V,
}

// The kernel reads the C `union sigval` that user space passes as a `usize`.
::static_assert::assert_eq_size!(sigval, mem::size_of::<usize>());
::static_assert::assert_eq_align!(sigval, mem::align_of::<usize>());

///
/// # Description
///
/// Setting of a per-process timer, exchanged with the `timer_settime()` and `timer_gettime()`
/// kernel calls.
///
#[repr(C)]
#[derive(Debug, Copy, Clone, Default, PartialEq, Eq)]
pub struct TimerSpec {
    /// Period of the timer, or zero for a one-shot timer.
    pub interval: SystemTime,
    /// Time until the next expiration, or zero for a disarmed timer. When `timer_settime()` is
    /// given [`TIMER_ABSTIME`], this is the time of the clock at which the timer expires instead.
    pub value: SystemTime,
}
