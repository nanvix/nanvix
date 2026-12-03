// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Standalone Functions
//==================================================================================================

cfg_if::cfg_if! {
    if #[cfg(feature = "syscall")] {
        mod syscall;
        pub(crate) use self::syscall::cpu_clock;
        pub use self::syscall::{
            clock_getres,
            clock_gettime,
            clock_nanosleep,
            nanosleep,
        };
        pub mod bindings;
    }
}
