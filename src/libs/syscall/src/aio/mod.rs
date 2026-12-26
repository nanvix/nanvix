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

/// Holds the descriptors `fds` of the requests of a list, of which `open` marks those that were open
/// when the list was checked, with `hold`, which holds the descriptor of the request at an index of
/// the list, and returns the number of the duplicate that it made, if any. A duplicate takes the
/// number of the descriptor of a later request only if another thread closed that descriptor since
/// the list was checked, so that request is marked as not open rather than held, and fails as on a
/// descriptor that is not open, rather than reach the file of the duplicate. It fails as soon as
/// `hold` fails.
#[cfg(any(feature = "syscall", test))]
fn hold_list<E>(
    fds: &[::sysapi::ffi::c_int],
    open: &mut [bool],
    mut hold: impl FnMut(usize) -> Result<Option<::sysapi::ffi::c_int>, E>,
) -> Result<(), E> {
    for index in 0..fds.len() {
        if !open.get(index).copied().unwrap_or(false) {
            continue;
        }
        if let Some(duplicate) = hold(index)? {
            let later = fds.iter().zip(open.iter_mut()).skip(index + 1);
            for (_fd, later) in later.filter(|(fd, _)| **fd == duplicate) {
                *later = false;
            }
        }
    }
    Ok(())
}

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
