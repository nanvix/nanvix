// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    dirent::DirectoryStream,
    fcntl,
    safe::OpenFlags,
};
use ::alloc::boxed::Box;
use ::sys::error::Error;
use ::sysapi::ffi::c_int;

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Opens a directory stream.
///
/// The descriptor of the stream is opened with `O_CLOEXEC`, as POSIX requires for the descriptor of
/// a directory stream, so it is close-on-exec from the moment it is allocated.
pub fn opendir(dirname: &str) -> Result<Box<DirectoryStream>, Error> {
    let flags: c_int = OpenFlags::read_only()
        .set_directory(true)
        .set_close_on_exec(true)
        .into();
    let fd: c_int = fcntl::open(dirname, flags, 0)?;
    let dir: DirectoryStream = DirectoryStream::new(fd);
    Ok(Box::new(dir))
}
