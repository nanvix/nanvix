// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Pseudo-terminal (PTY) interfaces.
//!
//! Nanvix provides Unix98 pseudo-terminals: opening `/dev/ptmx` allocates a pair and returns its
//! master, whose slave `/dev/pts/<n>` stays locked until [`unlockpt`] unlocks it, and whose name
//! [`ptsname`] returns. [`grantpt`] has nothing to change, as every file belongs to the single user
//! of Nanvix, so it only checks its descriptor. A slave is never a controlling terminal, so
//! `forkpty()` and `login_tty()` are not provided.

//==================================================================================================
// Imports
//==================================================================================================

use crate::set_errno;
use ::core::ptr::{
    addr_of_mut,
    null_mut,
};
use ::sysapi::{
    errno::{
        __errno_location,
        EINVAL,
        ENOTTY,
        ERANGE,
    },
    ffi::{
        c_char,
        c_int,
        c_uint,
        c_ulong,
        c_void,
    },
    sys_ioctl::{
        TIOCGPTN,
        TIOCSPTLCK,
    },
    sys_types::c_size_t,
};

//==================================================================================================
// Constants
//==================================================================================================

/// NUL-terminated path of the pseudo-terminal multiplexer.
const PTMX: &[u8] = b"/dev/ptmx\0";

/// Prefix of the name of a slave, which its index completes.
const PTS_PREFIX: &[u8] = b"/dev/pts/";

/// Size of a buffer that holds the name of a slave: its prefix, the digits of its index, and the
/// terminator.
const NAME_SIZE: c_size_t = 32;

/// [`NAME_SIZE`], as the length of an array.
const NAME_CAPACITY: usize = NAME_SIZE as usize;

/// Mode that `open()` takes whatever its flags, though it creates no file here.
const OPEN_MODE: ::sysapi::sys_types::mode_t = 0;

//==================================================================================================
// Global State
//==================================================================================================

/// Buffer that [`ptsname`] returns.
static mut PTSNAME_BUFFER: [c_char; NAME_CAPACITY] = [0; NAME_CAPACITY];

//==================================================================================================
// External Functions
//==================================================================================================

unsafe extern "C" {
    fn open(path: *const c_char, flags: c_int, ...) -> c_int;
    fn ioctl(fd: c_int, request: c_ulong, arg: *mut c_void) -> c_int;
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Opens an unused pseudo-terminal master device: allocates a pseudo-terminal pair, whose slave is
/// locked, and opens its master.
///
/// # Parameters
///
/// - `flags`: Flags of `open()` for the new descriptor, such as `O_RDWR` and `O_NOCTTY`.
///
/// # Returns
///
/// The descriptor of the master, or `-1` with `errno` set, to `ENOSPC` if every pair is in use.
///
/// # Safety
///
/// This function is unsafe because it modifies global state.
///
#[cfg_attr(not(feature = "std"), unsafe(no_mangle))]
pub unsafe extern "C" fn posix_openpt(flags: c_int) -> c_int {
    // SAFETY: `PTMX` is a NUL-terminated path.
    unsafe { open(PTMX.as_ptr().cast::<c_char>(), flags, OPEN_MODE) }
}

///
/// # Description
///
/// Grants access to the slave pseudo-terminal associated with a master. Every file of Nanvix
/// belongs to its single user, so the slave needs no change, and this only checks that `fd` refers
/// to a master.
///
/// # Parameters
///
/// - `fd`: File descriptor of the master pseudo-terminal.
///
/// # Returns
///
/// `0`, or `-1` with `errno` set to `EBADF` if `fd` is not a valid descriptor, or to `EINVAL` if it
/// does not refer to a master.
///
/// # Safety
///
/// This function is unsafe because it modifies global state.
///
#[cfg_attr(not(feature = "std"), unsafe(no_mangle))]
pub unsafe extern "C" fn grantpt(fd: c_int) -> c_int {
    // SAFETY: the caller upholds the contract of this function.
    match unsafe { pty_index(fd) } {
        Ok(_) => 0,
        Err(error) => {
            set_errno(master_error(error));
            -1
        },
    }
}

///
/// # Description
///
/// Unlocks the slave pseudo-terminal associated with a master, so that it can be opened.
///
/// # Parameters
///
/// - `fd`: File descriptor of the master pseudo-terminal.
///
/// # Returns
///
/// `0`, or `-1` with `errno` set to `EBADF` if `fd` is not a valid descriptor, or to `EINVAL` if it
/// does not refer to a master.
///
/// # Safety
///
/// This function is unsafe because it modifies global state.
///
#[cfg_attr(not(feature = "std"), unsafe(no_mangle))]
pub unsafe extern "C" fn unlockpt(fd: c_int) -> c_int {
    let mut locked: c_int = 0;
    // SAFETY: `TIOCSPTLCK` reads the `int` that `locked` holds.
    if unsafe { ioctl(fd, TIOCSPTLCK as c_ulong, addr_of_mut!(locked).cast::<c_void>()) } == 0 {
        return 0;
    }
    set_errno(master_error(errno()));
    -1
}

///
/// # Description
///
/// Returns the name of the slave pseudo-terminal associated with a master, in a buffer that the
/// next call overwrites.
///
/// # Parameters
///
/// - `fd`: File descriptor of the master pseudo-terminal.
///
/// # Returns
///
/// The name of the slave, or a null pointer with `errno` set to `EBADF` if `fd` is not a valid
/// descriptor, or to `ENOTTY` if it does not refer to a master.
///
/// # Safety
///
/// This function is unsafe because it modifies global state. It is not thread-safe.
///
#[cfg_attr(not(feature = "std"), unsafe(no_mangle))]
pub unsafe extern "C" fn ptsname(fd: c_int) -> *mut c_char {
    let buf: *mut c_char = addr_of_mut!(PTSNAME_BUFFER).cast::<c_char>();
    // SAFETY: `buf` points to `NAME_CAPACITY` writable bytes.
    match unsafe { ptsname_r(fd, buf, NAME_SIZE) } {
        0 => buf,
        error => {
            set_errno(error);
            null_mut()
        },
    }
}

///
/// # Description
///
/// Reentrant variant of [`ptsname`]: stores the name of the slave pseudo-terminal associated with a
/// master in `buf`.
///
/// # Parameters
///
/// - `fd`: File descriptor of the master pseudo-terminal.
/// - `buf`: Destination buffer for the slave name.
/// - `buflen`: Size of `buf`, in bytes.
///
/// # Returns
///
/// `0`, or an error number: `EINVAL` if `buf` is a null pointer, `EBADF` if `fd` is not a valid
/// descriptor, `ENOTTY` if it does not refer to a master, and `ERANGE` if `buf` cannot hold the
/// name and its terminator. Unlike most interfaces, `ptsname_r` returns the error number directly
/// rather than setting `errno`.
///
/// # Safety
///
/// This function is unsafe because it receives raw pointers from foreign callers. `buf` must point
/// to `buflen` writable bytes.
///
#[cfg_attr(not(feature = "std"), unsafe(no_mangle))]
pub unsafe extern "C" fn ptsname_r(fd: c_int, buf: *mut c_char, buflen: c_size_t) -> c_int {
    if buf.is_null() {
        return EINVAL;
    }
    // SAFETY: the caller upholds the contract of this function.
    let index: c_uint = match unsafe { pty_index(fd) } {
        Ok(index) => index,
        Err(error) => return error,
    };
    let mut name: [u8; NAME_CAPACITY] = [0; NAME_CAPACITY];
    let len: usize = slave_name(index, &mut name);
    if (buflen as usize) <= len {
        return ERANGE;
    }
    // SAFETY: `buf` holds more than `len` bytes, so the name and its terminator fit.
    unsafe { ::core::ptr::copy_nonoverlapping(name.as_ptr(), buf.cast::<u8>(), len + 1) };
    0
}

/// Returns the index of the pseudo-terminal pair of the master `fd` (`TIOCGPTN`), or the error
/// number of the failure.
///
/// # Safety
///
/// This function is unsafe because it modifies global state.
unsafe fn pty_index(fd: c_int) -> Result<c_uint, c_int> {
    let mut index: c_uint = 0;
    // SAFETY: `TIOCGPTN` writes an `unsigned int` into `index`.
    if unsafe { ioctl(fd, TIOCGPTN as c_ulong, addr_of_mut!(index).cast::<c_void>()) } != 0 {
        return Err(errno());
    }
    Ok(index)
}

/// Maps the error of a request on a descriptor that should be a master to the error of `grantpt()`
/// and `unlockpt()`, which report a descriptor that is not a master with `EINVAL`.
fn master_error(error: c_int) -> c_int {
    if error == ENOTTY {
        EINVAL
    } else {
        error
    }
}

/// Returns the error number that the last failed call set.
fn errno() -> c_int {
    // SAFETY: `__errno_location()` returns a valid pointer to the `errno` of the calling thread.
    unsafe { *__errno_location() }
}

/// Writes the NUL-terminated name of the slave of the pair whose index is `index` into `name`, and
/// returns its length, without the terminator.
fn slave_name(index: c_uint, name: &mut [u8; NAME_CAPACITY]) -> usize {
    const DIGITS: &[u8; 10] = b"0123456789";
    let mut digits: [u8; 10] = [0; 10];
    let mut count: usize = 0;
    let mut value: c_uint = index;
    loop {
        digits[count] = DIGITS[(value % 10) as usize];
        count += 1;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    name[..PTS_PREFIX.len()].copy_from_slice(PTS_PREFIX);
    for (slot, digit) in name[PTS_PREFIX.len()..]
        .iter_mut()
        .zip(digits[..count].iter().rev())
    {
        *slot = *digit;
    }
    let len: usize = PTS_PREFIX.len() + count;
    name[len] = 0;
    len
}

#[cfg(all(test, feature = "std"))]
mod tests;
