// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    ffi::c_int,
    sys_types::c_ssize_t,
};

//==================================================================================================
// Constants
//==================================================================================================

/// Number of bits in a byte.
pub const CHAR_BIT: usize = 8;

/// Maximum number of bytes that a single call to `getentropy()` may request.
pub const GETENTROPY_MAX: usize = 256;

/// Maximum number of bytes in a multibyte character for the supported encoding.
pub const MB_LEN_MAX: usize = 4;

/// The number of attempts made to destroy the thread-specific data values of a thread on its exit.
pub const _POSIX_THREAD_DESTRUCTOR_ITERATIONS: usize = 4;

/// The number of data keys per process.
pub const _POSIX_THREAD_KEYS_MAX: usize = 128;

/// Maximum number of [`crate::sys::uio::iovec`] structures that can be passed to a single call to
/// [`crate::sys::uio::writev`] or [`crate::sys::uio::readv`].
pub const IOV_MAX: usize = 16;

/// Maximum length of a host name (not including the terminating null byte).
pub const HOST_NAME_MAX: usize = POSIX_HOST_NAME_MAX;

/// Maximum number of bytes in a pathname (not including the terminating null byte).
pub const POSIX_HOST_NAME_MAX: usize = 255;

/// Maximum number of bytes in a filename (not including the terminating null of a filename string).
pub const NAME_MAX: usize = XOPEN_NAME_MAX;

/// Maximum number of bytes in a filename (not including the terminating null of a filename string).
pub const POSIX_NAME_MAX: usize = 14;

/// Maximum number of bytes in a filename (not including the terminating null of a filename string).
pub const XOPEN_NAME_MAX: usize = 255;

/// Maximum number of files that can be opened by a process.
pub const OPEN_MAX: usize = 64;

/// POSIX-mandated minimum number of files that a process must be able to open.
pub const POSIX_OPEN_MAX: usize = 20;

/// Maximum number of bytes the implementation stores as a pathname in a user-supplied buffer of
/// unspecified size, including the terminating null character. Minimum number the implementation
/// shall accept as the maximum number of bytes in a pathname.
pub const PATH_MAX: usize = XOPEN_PATH_MAX;

/// Maximum number of bytes the implementation stores as a pathname in a user-supplied buffer of
/// unspecified size, including the terminating null character. Minimum number the implementation
/// shall accept as the maximum number of bytes in a pathname.
pub const POSIX_PATH_MAX: usize = 256;

/// Maximum number of bytes the implementation stores as a pathname in a user-supplied buffer of
/// unspecified size, including the terminating null character. Minimum number the implementation
/// shall accept as the maximum number of bytes in a pathname.
pub const XOPEN_PATH_MAX: usize = 1024;

/// Maximum value for an object of type [`crate::sys::types::ssize_t`].
pub const SSIZE_MAX: c_ssize_t = 0x7fffffff;

/// Maximum number of attempts made to destroy the thread-specific data values of a thread on its
/// exit.
pub const PTHREAD_DESTRUCTOR_ITERATIONS: usize = _POSIX_THREAD_DESTRUCTOR_ITERATIONS;

/// Maximum number of data keys that can be created by a process.
pub const PTHREAD_KEYS_MAX: usize = _POSIX_THREAD_KEYS_MAX;

/// Maximum value of a semaphore.
pub const SEM_VALUE_MAX: c_int = 0x7fffffff;

/// Minimum number of message queue descriptors that POSIX lets a process have open.
pub const _POSIX_MQ_OPEN_MAX: usize = 8;

/// Minimum number of message priorities that POSIX requires.
pub const _POSIX_MQ_PRIO_MAX: usize = 32;

/// Maximum number of message queue descriptors that a process may have open: the minimum of POSIX.
pub const MQ_OPEN_MAX: usize = 8;

/// Number of message priorities, the minimum of POSIX: a message has a priority below this value.
pub const MQ_PRIO_MAX: usize = 32;

/// Maximum number of timers per process.
pub const TIMER_MAX: usize = 32;

/// Minimum number of asynchronous I/O operations that POSIX lets a process have in progress.
pub const _POSIX_AIO_MAX: usize = 1;

/// Maximum number of asynchronous I/O operations that a process may have in progress.
pub const AIO_MAX: usize = 64;

/// Minimum number of asynchronous I/O operations that POSIX lets a list of `lio_listio()` hold.
pub const _POSIX_AIO_LISTIO_MAX: usize = 2;

/// Maximum number of asynchronous I/O operations that a list of `lio_listio()` may hold.
pub const AIO_LISTIO_MAX: usize = AIO_MAX;

/// Maximum number of timer expiration overruns.
pub const DELAYTIMER_MAX: c_int = 0x7fffffff;

/// Minimum number of realtime signals that POSIX requires.
pub const _POSIX_RTSIG_MAX: usize = 8;

/// Number of realtime signals: those from `SIGRTMIN` to `SIGRTMAX`.
pub const RTSIG_MAX: usize = 32;

// The realtime signals are those from `SIGRTMIN` to `SIGRTMAX`.
::static_assert::assert_eq!(
    RTSIG_MAX == (crate::signal::SIGRTMAX - crate::signal::SIGRTMIN + 1).unsigned_abs() as usize
);

/// Minimum number of queued signals that POSIX requires.
pub const _POSIX_SIGQUEUE_MAX: usize = 32;

/// Maximum number of signals with information that can be queued to a process at any time: the
/// pending instances of the signals of a process that record their origin, value and sender.
pub const SIGQUEUE_MAX: usize = 32;
