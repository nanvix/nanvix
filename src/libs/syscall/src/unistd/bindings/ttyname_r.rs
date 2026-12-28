// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::fdtable::{
    resolve_result,
    Route,
};
use ::alloc::string::String;
use ::sys::error::{
    Error,
    ErrorCode,
};
use ::sysapi::{
    ffi::{
        c_char,
        c_int,
    },
    pty::{
        pts_index,
        PTMX_PATH,
        PTS_PATH,
    },
    sys_stat,
    sys_types::c_size_t,
};
use ::syslog::trace_syscall;

//==================================================================================================
// Constants
//==================================================================================================

/// Terminal pathname reported for the console and the named terminals.
const TTY_NAME: &str = "/dev/tty";

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Stores the pathname of the terminal associated with file descriptor `fd` into the buffer pointed
/// to by `buf`. The master of a pseudo-terminal pair is named `"/dev/ptmx"` and its slave
/// `"/dev/pts/<n>"`, while the console and the named terminals are named `"/dev/tty"`.
///
/// # Parameters
///
/// - `fd`: File descriptor expected to refer to a terminal.
/// - `buf`: Destination buffer that receives the NUL-terminated terminal pathname.
/// - `buflen`: Size of `buf`, in bytes.
///
/// # Returns
///
/// Upon successful completion, `ttyname_r()` returns `0`. If `fd` is not a valid descriptor,
/// `EBADF` is returned, and if it does not refer to a terminal, `ENOTTY` is returned. If `buflen`
/// is too small to hold the pathname and its terminator, `ERANGE` is returned. The error number is
/// returned directly rather than through `errno`.
///
/// # Safety
///
/// The caller must ensure that `buf` points to a writable region of at least `buflen` bytes.
///
#[allow(clippy::missing_safety_doc)]
#[trace_syscall]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ttyname_r(fd: c_int, buf: *mut c_char, buflen: c_size_t) -> c_int {
    if buf.is_null() {
        return ErrorCode::InvalidArgument.get();
    }

    let name: String = match terminal_name(fd) {
        Ok(name) => name,
        Err(error) => return error.code.get(),
    };

    // The pathname is followed by its NUL terminator.
    if (buflen as usize) <= name.len() {
        return ErrorCode::ValueOutOfRange.get();
    }

    // SAFETY: `buf` is non-null and `buflen > name.len()`, so the copy and the terminator stay
    // within bounds. The source and destination do not overlap.
    unsafe {
        ::core::ptr::copy_nonoverlapping(name.as_ptr(), buf as *mut u8, name.len());
        *buf.add(name.len()) = 0;
    }

    0
}

/// Returns the pathname of the terminal of `fd`.
///
/// The device number of a pseudo-terminal slave carries the index of its pair, which names it.
fn terminal_name(fd: c_int) -> Result<String, Error> {
    match resolve_result(fd)? {
        Some(resolution) if resolution.route == Route::Pty => {
            let mut stat: sys_stat::stat = sys_stat::stat::default();
            crate::sys::stat::fstat(fd, &mut stat)?;
            Ok(match pts_index(stat.st_rdev) {
                Some(index) => ::alloc::format!("{PTS_PATH}/{index}"),
                None => String::from(PTMX_PATH),
            })
        },
        Some(resolution) if matches!(resolution.route, Route::Console | Route::Terminal) => {
            Ok(String::from(TTY_NAME))
        },
        Some(_) => Err(Error::new(ErrorCode::NotTerminal, "ttyname_r: not a terminal")),
        None => Err(Error::new(ErrorCode::BadFile, "ttyname_r: invalid file descriptor")),
    }
}
