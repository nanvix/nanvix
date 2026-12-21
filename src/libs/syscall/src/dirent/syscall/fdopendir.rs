// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    dirent::DirectoryStream,
    fcntl,
    sys::stat,
};
use ::alloc::boxed::Box;
use ::sys::error::{
    Error,
    ErrorCode,
};
use ::sysapi::{
    fcntl::{
        file_access_mode::{
            O_ACCMODE,
            O_RDONLY,
            O_RDWR,
        },
        file_control_request::{
            F_GETFD,
            F_GETFL,
            F_SETFD,
        },
        file_descriptor_flags::FD_CLOEXEC,
    },
    ffi::c_int,
    sys_stat::{
        self,
        file_type::{
            S_IFDIR,
            S_IFMT,
        },
    },
};

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Opens a directory stream for the directory that the open file descriptor `fd` refers to. On
/// success, the stream owns `fd`, which `closedir()` closes, and `fd` is close-on-exec, like the
/// descriptor that `opendir()` opens: `FD_CLOEXEC` is set on it, and its other flags are kept.
///
/// The stream reads from the directory position of the open file description of `fd`, which the
/// descriptors duplicated from `fd` share: it lists the whole directory unless that position was
/// advanced before. Seeking `fd` to offset zero, or rewinding the stream, resets the position.
///
/// # Parameters
///
/// - `fd`: Open file descriptor of the directory.
///
/// # Returns
///
/// On success, the directory stream is returned. On failure, an error is returned instead, and `fd`
/// stays open with its flags unchanged.
///
/// # Errors
///
/// - [`ErrorCode::BadFile`]: `fd` is not an open file descriptor, or it is not open for reading
///   (it is open for writing or for searching only).
/// - [`ErrorCode::InvalidDirectory`]: `fd` does not refer to a directory.
///
pub fn fdopendir(fd: c_int) -> Result<Box<DirectoryStream>, Error> {
    ::syslog::trace!("fdopendir(): fd={fd}");

    let mut st: sys_stat::stat = sys_stat::stat::default();
    stat::fstat(fd, &mut st)?;
    if (st.st_mode & S_IFMT) != S_IFDIR {
        let reason: &str = "not a directory";
        ::syslog::warn!("fdopendir(): {reason} (fd={fd}, st_mode={:#o})", st.st_mode);
        return Err(Error::new(ErrorCode::InvalidDirectory, reason));
    }

    // Some file systems open a directory for writing or for searching only, which cannot be read.
    let flags: c_int = fcntl::fcntl(fd, F_GETFL, None)?;
    let access_mode: c_int = flags & O_ACCMODE;
    if access_mode != O_RDONLY && access_mode != O_RDWR {
        let reason: &str = "not open for reading";
        ::syslog::warn!("fdopendir(): {reason} (fd={fd}, flags={flags:#x})");
        return Err(Error::new(ErrorCode::BadFile, reason));
    }

    // POSIX leaves unspecified whether the stream sets FD_CLOEXEC, but forbids it to clear the flag.
    let fd_flags: c_int = fcntl::fcntl(fd, F_GETFD, None)?;
    if fd_flags & FD_CLOEXEC == 0 {
        fcntl::fcntl(fd, F_SETFD, Some(fd_flags | FD_CLOEXEC))?;
    }

    Ok(Box::new(DirectoryStream::new(fd)))
}
