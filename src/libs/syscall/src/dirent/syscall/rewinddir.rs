// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    dirent::DirectoryStream,
    unistd,
};
use ::sys::error::Error;
use ::sysapi::unistd::file_seek::SEEK_SET;

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Resets the position of a directory stream to the beginning of the directory.
///
/// The directory is rewound by seeking its file descriptor to position zero, which makes the
/// following reads list the current contents of the directory. The entries that the stream has
/// buffered are discarded in any case, so the stream never returns entries of the old position.
///
/// # Parameters
///
/// - `dirp`: Directory stream to rewind.
///
/// # Returns
///
/// Upon successful completion, empty result is returned. Upon failure, an error is returned
/// instead.
///
pub fn rewinddir(dirp: &mut DirectoryStream) -> Result<(), Error> {
    dirp.clear();
    unistd::lseek(dirp.fd(), 0, SEEK_SET)?;
    Ok(())
}
