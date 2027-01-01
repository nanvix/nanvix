// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Modules
//==================================================================================================

// The getopt back-end is pure Rust and host-testable, so it is compiled whenever the `syscall`
// feature, the `std` feature, or `test` is enabled. The remaining modules depend on kernel-call
// machinery and are therefore gated behind the `syscall` feature.
#[cfg(any(feature = "syscall", feature = "std", test))]
mod getopt;

// The chunking and in-progress retry helpers in `util` keep their logic in pure Rust, so they are
// host-testable and also compiled under `test`. Their only non-test consumers (`lseek`, `pread`,
// `pwrite`, `read`, and `write`) are gated behind the `syscall` feature, which keeps `util`
// available there too.
#[cfg(any(feature = "syscall", test))]
mod util;

cfg_if::cfg_if! {
    if #[cfg(feature = "syscall")] {
        mod _exit;
        mod cancel;
        mod chdir;
        mod close;
        mod dup;
        mod dup2;
        mod dup3;
        mod faccessat;
        mod fchdir;
        mod fchown;
        mod fchownat;
        mod fdatasync;
        mod fsync;
        mod ftruncate;
        mod getcwd;
        mod getegid;
        mod geteuid;
        mod getgid;
        mod gethostname;
        mod getpid;
        mod getppid;
        mod getuid;
        mod isatty;
        mod link;
        mod linkat;
        mod lseek;
        mod pipe;
        mod pread;
        mod pwrite;
        mod read;
        mod readlink;
        mod readlinkat;
        mod symlink;
        mod symlinkat;
        mod truncate;
        mod unlink;
        mod write;
    }
}

//==================================================================================================
// Exports
//==================================================================================================

#[cfg(any(feature = "syscall", feature = "std", test))]
pub use self::getopt::{
    getopt,
    GetoptState,
};

cfg_if::cfg_if! {
    if #[cfg(feature = "syscall")] {
        pub(crate) use self::cancel::cancel_pipe_operation;
        pub(crate) use self::close::close_internal;
        pub use self::{
            _exit::_exit,
            chdir::chdir,
            close::close,
            dup::dup,
            dup2::dup2,
            dup3::dup3,
            faccessat::faccessat,
            fchdir::fchdir,
            fchown::fchown,
            fchownat::fchownat,
            fdatasync::fdatasync,
            fsync::fsync,
            ftruncate::ftruncate,
            getcwd::getcwd,
            getegid::getegid,
            geteuid::geteuid,
            getgid::getgid,
            gethostname::gethostname,
            getpid::getpid,
            getppid::getppid,
            getuid::getuid,
            isatty::isatty,
            link::link,
            linkat::linkat,
            lseek::lseek,
            pipe::{
                pipe,
                pipe2,
            },
            pread::{
                pread,
                pread_raw,
            },
            pwrite::{
                pwrite,
                pwrite_raw,
            },
            read::{
                read,
                read_raw,
            },
            readlink::readlink,
            readlinkat::{
                readlinkat,
                readlinkat_raw,
            },
            symlink::symlink,
            symlinkat::symlinkat,
            truncate::truncate,
            unlink::unlink,
            write::{
                write,
                write_raw,
            },
        };
    }
}

//==================================================================================================
// Private Functions
//==================================================================================================

/// Returns the per-descriptor flags (`FD_CLOEXEC`, `FD_CLOFORK`) that the `O_CLOEXEC` and
/// `O_CLOFORK` bits of `flags` request for a new descriptor.
#[cfg(feature = "syscall")]
fn descriptor_flags(flags: ::sysapi::ffi::c_int) -> ::sysapi::ffi::c_int {
    use ::sysapi::fcntl::{
        file_creation_flags::{
            O_CLOEXEC,
            O_CLOFORK,
        },
        file_descriptor_flags::{
            FD_CLOEXEC,
            FD_CLOFORK,
        },
    };

    let mut fd_flags: ::sysapi::ffi::c_int = 0;
    if flags & O_CLOEXEC != 0 {
        fd_flags |= FD_CLOEXEC;
    }
    if flags & O_CLOFORK != 0 {
        fd_flags |= FD_CLOFORK;
    }
    fd_flags
}
