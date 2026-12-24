// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    errno::__errno_location,
    safe::{
        file,
        FileControlRequest,
    },
};
use ::core::ffi::VaList;
use ::sys::error::{
    Error,
    ErrorCode,
};
use ::sysapi::{
    fcntl::{
        file_control_request::{
            F_GETLK,
            F_SETLK,
            F_SETLKW,
        },
        file_lock_type::F_UNLCK,
        flock,
    },
    ffi::c_int,
};
use ::syslog::trace_syscall;

//==================================================================================================
// Standalone Functions
//==================================================================================================

#[allow(clippy::missing_safety_doc)]
#[trace_syscall]
#[no_mangle]
pub unsafe extern "C" fn fcntl(fd: c_int, cmd: c_int, args: ...) -> c_int {
    let mut args: VaList<'_> = args;
    // The record lock commands take a `struct flock`, which `F_GETLK` updates.
    if matches!(cmd, F_GETLK | F_SETLK | F_SETLKW) {
        let lock: *mut flock = args.next_arg::<*mut flock>();
        return record_lock(fd, cmd, lock);
    }

    // Attempt to convert the command and arguments.
    let cmd: FileControlRequest = match FileControlRequest::try_from((cmd, args)) {
        Ok(cmd) => cmd,
        Err(error) => {
            ::syslog::warn!("fcntl(): invalid command ({error:?}, fd={fd:?}, cmd={cmd:?})");
            *__errno_location() = error.code.get();
            return -1;
        },
    };

    match file::fcntl(fd, &cmd) {
        Ok(ret) => ret,
        Err(error) => {
            ::syslog::warn!("fcntl(): failed ({error:?}, fd={fd:?}, cmd={cmd:?})");
            *__errno_location() = error.code.get();
            -1
        },
    }
}

/// Applies the record lock command `cmd` with the `struct flock` that `lock` points to, if any, to
/// the file of descriptor `fd`, and returns what `fcntl()` returns. With `F_SETLKW`, this is a
/// cancellation point: it checks for a cancellation request on entry, and again when a caught
/// signal ended its wait for the lock, which the daemon then no longer grants.
///
/// A caller initializes only the input fields of the structure, so they are read one by one, and
/// only the outputs of `F_GETLK` are written back: the structure is never read as a whole.
///
/// # Safety
///
/// `lock` must be null or point to a `struct flock` that is valid for writes, and whose `l_type`,
/// `l_whence`, `l_start`, and `l_len` are initialized.
unsafe fn record_lock(fd: c_int, cmd: c_int, lock: *mut flock) -> c_int {
    if cmd == F_SETLKW {
        crate::pthread::testcancel();
    }
    let result: Result<(), Error> = if lock.is_null() {
        Err(Error::new(ErrorCode::BadAddress, "null struct flock"))
    } else {
        // SAFETY: The caller guarantees that the input fields of `*lock` are initialized.
        let mut request: flock = unsafe {
            flock {
                l_type: (&raw const (*lock).l_type).read(),
                l_whence: (&raw const (*lock).l_whence).read(),
                l_start: (&raw const (*lock).l_start).read(),
                l_len: (&raw const (*lock).l_len).read(),
                l_pid: 0,
            }
        };
        let result: Result<(), Error> = crate::fcntl::record_lock(fd, cmd, &mut request);
        // Only `F_SETLKW` waits, and is thus a cancellation point: the other commands may fail with
        // `EINTR` too, when a signal interrupts a request of theirs, but act upon no request.
        let result: Result<(), Error> = if cmd == F_SETLKW {
            crate::pthread::testcancel_if_interrupted(result)
        } else {
            result
        };
        if result.is_ok() && cmd == F_GETLK {
            // POSIX leaves the request as it was but its type if no lock conflicts with it.
            // SAFETY: The caller guarantees that `*lock` is valid for writes.
            unsafe {
                match request.l_type {
                    F_UNLCK => (&raw mut (*lock).l_type).write(F_UNLCK),
                    _ => lock.write(request),
                }
            }
        }
        result
    };
    match result {
        Ok(()) => 0,
        Err(error) => {
            // A conflict is an expected outcome of `F_SETLK`, which must not flood the log.
            ::syslog::trace!("fcntl(): record lock failed (fd={fd}, cmd={cmd}, {error:?})");
            *__errno_location() = error.code.get();
            -1
        },
    }
}
