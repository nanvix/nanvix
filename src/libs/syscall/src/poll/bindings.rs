// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    errno::__errno_location,
    poll::syscall::{
        self,
        PollEvents,
        PollFd,
        PollTimeout,
    },
};
use ::alloc::vec::Vec;
use ::core::ptr;
use ::sys::error::{
    Error,
    ErrorCode,
};
use ::sysapi::{
    ffi::{
        c_int,
        c_short,
    },
    limits::OPEN_MAX,
    poll::{
        nfds_t,
        pollfd,
    },
};
use ::syslog::trace_syscall;

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Waits for one of a set of file descriptors to become ready to perform I/O. This is a
/// cancellation point.
///
/// # Parameters
///
/// - `fds`: Pointer to an array of pollfd structures describing the file descriptors to poll.
/// - `nfds`: Number of file descriptors in the array.
/// - `timeout`: Timeout in milliseconds. A negative value means infinite timeout.
///
/// # Returns
///
/// Upon success, returns the number of file descriptors that are ready for I/O. If `zero`, is
/// returned, the timeout expired without any file descriptor becoming ready. Upon failure, `-1` is
/// returned, and `errno` is set to indicate the error.
///
/// # Safety
///
/// This function is unsafe because it may dereference raw pointers.
///
/// It is safe to call this function if the following conditions are met:
/// - `fds` points to a valid array of pollfd structures of length `nfds`, whose `fd` members are
///   initialized, as are the `events` members of the entries whose `fd` is not negative.
///
#[unsafe(no_mangle)]
#[trace_syscall]
pub unsafe extern "C" fn poll(fds: *mut pollfd, nfds: nfds_t, timeout: c_int) -> c_int {
    crate::pthread::testcancel();

    if nfds as usize > OPEN_MAX {
        unsafe {
            *__errno_location() = ErrorCode::InvalidArgument.get();
        }
        return -1;
    }

    // Read the array through raw pointers, without forming references or a slice over it:
    // `revents` is an output that the caller may leave uninitialized, and so is `events` in an
    // entry whose descriptor is negative, as such an entry is ignored. Clear `revents` first, so
    // that it reads zero in the entries that the call does not report.
    let mut poll_fds: Vec<PollFd> = Vec::with_capacity(nfds as usize);
    for index in 0..nfds as usize {
        // SAFETY: `fds` points to an array of `nfds` structures, and the members are accessed
        // through raw pointers, which read nothing but `fd`, and `events` only when `fd` is not
        // negative, as the caller then initializes it.
        let (fd, events): (c_int, c_short) = unsafe {
            let entry: *mut pollfd = fds.add(index);
            ptr::addr_of_mut!((*entry).revents).write(0);
            let fd: c_int = ptr::addr_of!((*entry).fd).read();
            let events: c_short = if fd < 0 {
                0
            } else {
                ptr::addr_of!((*entry).events).read()
            };
            (fd, events)
        };
        poll_fds.push(PollFd::new(fd, PollEvents::from(events)));
    }
    let timeout: PollTimeout = timeout.into();

    // The descriptors are released before a canceled caller acts upon its request, which it does
    // not return from.
    let result: Result<Vec<PollEvents>, Error> = syscall::poll(&poll_fds, timeout);
    drop(poll_fds);
    match crate::pthread::testcancel_if_interrupted(result) {
        Ok(ready) => {
            let mut nready: c_int = 0;
            for (index, revent) in ready.iter().enumerate().take(nfds as usize) {
                let revents: c_short = revent.into();
                // SAFETY: `index` is less than `nfds`, and `fds` points to an array of `nfds`
                // structures.
                unsafe { ptr::addr_of_mut!((*fds.add(index)).revents).write(revents) };
                if revents != 0 {
                    nready += 1;
                }
            }
            nready
        },
        Err(error) => unsafe {
            ::syslog::warn!("poll(): failed (error={:?})", error);
            *__errno_location() = error.code.get();
            -1
        },
    }
}
