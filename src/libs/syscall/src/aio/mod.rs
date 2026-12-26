// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! POSIX asynchronous I/O, which a worker thread of the C library runs.

//==================================================================================================
// Modules
//==================================================================================================

#[cfg(test)]
mod tests;

cfg_if::cfg_if! {
    if #[cfg(feature = "syscall")] {
        mod syscall;
        pub use self::syscall::{
            aio_cancel,
            aio_error,
            aio_fsync,
            aio_read,
            aio_return,
            aio_suspend,
            aio_write,
            lio_listio,
        };
        pub(crate) use self::syscall::{
            drain_for_exec,
            end_requests,
            end_requests_for_dup,
            lock_for_fork,
            unlock_in_child,
            unlock_in_parent,
        };

        pub mod bindings;
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Returns whether a descriptor can seek, from `position`, the result of `lseek(fd, 0, SEEK_CUR)` on
/// it. Only `ESPIPE` tells that it cannot, as for a pipe. Another error, such as `EBADF`, or `EBUSY`
/// from a file system that cannot take the seek yet, is returned instead, so that the request fails
/// with it, rather than transfer at the current position of the descriptor.
#[cfg(any(feature = "syscall", test))]
fn seekable(
    position: Result<::sysapi::sys_types::off_t, ::sys::error::Error>,
) -> Result<bool, ::sys::error::Error> {
    match position {
        Ok(_position) => Ok(true),
        Err(error) if error.code == ::sys::error::ErrorCode::IllegalSeek => Ok(false),
        Err(error) => Err(error),
    }
}
