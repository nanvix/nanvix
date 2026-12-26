// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Standalone Functions
//==================================================================================================

cfg_if::cfg_if! {
    if #[cfg(feature = "syscall")] {
        mod syscall;
        pub(crate) use self::syscall::{
            cpu_clock,
            timer_thread,
        };
        pub use self::syscall::{
            clock_getres,
            clock_gettime,
            clock_nanosleep,
            nanosleep,
            timer_create,
            timer_delete,
            timer_getoverrun,
            timer_gettime,
            timer_settime,
        };
        pub mod bindings;
    }
}
