// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Modules
//==================================================================================================

mod clock_getres;
mod clock_gettime;
mod clock_nanosleep;
pub(crate) mod cpu_clock;
mod nanosleep;
mod timer;
pub(crate) mod timer_thread;

//==================================================================================================
// Exports
//==================================================================================================

pub use self::{
    clock_getres::clock_getres,
    clock_gettime::clock_gettime,
    clock_nanosleep::clock_nanosleep,
    nanosleep::nanosleep,
    timer::{
        timer_create,
        timer_delete,
        timer_getoverrun,
        timer_gettime,
        timer_settime,
    },
};
