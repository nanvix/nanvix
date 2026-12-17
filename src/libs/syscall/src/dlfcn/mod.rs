// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Modules
//==================================================================================================

cfg_if::cfg_if! {
    if #[cfg(all(feature = "syscall", feature = "dlfcn"))] {
        mod syscall;
        pub use syscall::DlHandle;
        pub use syscall::dlclose;
        pub use syscall::dlopen;
        pub use syscall::dlsym;
        pub use syscall::dladdr;
        pub use syscall::dlinit;
        pub use syscall::dllink_executable;
        pub use syscall::dlfini_executable;
        pub use syscall::set_last_error;
        pub use syscall::take_last_error;
        pub(crate) use syscall::pin_libraries_containing;
        pub(crate) use syscall::lock_for_fork;
        pub(crate) use syscall::unlock_in_parent;
        pub(crate) use syscall::unlock_in_child;
    }
}

// The relocation arithmetic of the i386 loader issues no kernel calls, so it is host-testable.
#[cfg(any(
    all(feature = "syscall", feature = "dlfcn", not(target_arch = "x86_64")),
    test
))]
mod relocation;

//==================================================================================================
// Exports
//==================================================================================================

pub use ::sysapi::dlfcn::DlInfo;
