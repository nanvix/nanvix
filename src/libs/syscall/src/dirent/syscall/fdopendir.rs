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
        file_control_request::F_GETFL,
    },
    ffi::c_int,
    sys_stat::{
        self,
        file_type::S_ISDIR,
    },
};

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Opens a directory stream for the directory that the open file descriptor `fd` refers to.
///
/// The stream takes ownership of `fd`, so closing the stream with `closedir()` closes it. The
/// stream starts at the position that the directory has when it is opened.
///
/// # Parameters
///
/// - `fd`: File descriptor of the directory, open for reading.
///
/// # Returns
///
/// Upon successful completion, the directory stream is returned. Upon failure, an error is
/// returned instead, and `fd` is left open.
///
/// # Errors
///
/// - [`ErrorCode::BadFile`]: `fd` is not a valid file descriptor open for reading.
/// - [`ErrorCode::InvalidDirectory`]: `fd` does not refer to a directory.
///
pub fn fdopendir(fd: c_int) -> Result<Box<DirectoryStream>, Error> {
    let mut buf: sys_stat::stat = sys_stat::stat::default();
    stat::fstat(fd, &mut buf)?;
    if !S_ISDIR(buf.st_mode) {
        return Err(Error::new(ErrorCode::InvalidDirectory, "not a directory"));
    }

    // A search-only (`O_SEARCH`) descriptor cannot list the directory.
    let access_mode: c_int = fcntl::fcntl(fd, F_GETFL, None)? & O_ACCMODE;
    if access_mode != O_RDONLY && access_mode != O_RDWR {
        return Err(Error::new(ErrorCode::BadFile, "directory not open for reading"));
    }

    Ok(Box::new(DirectoryStream::new(fd)))
}
