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
/// Rewinds the directory stream `dirp` to the first entry of its directory. The stream then lists
/// the current contents of the directory, as a stream that `opendir()` opens anew would.
///
/// The position of a directory lives in its open file description, which vfsd keeps for every file
/// system. Seeking the descriptor of the stream to offset zero resets that position, and makes the
/// next read list the directory afresh.
///
/// # Parameters
///
/// - `dirp`: Directory stream to rewind.
///
/// # Returns
///
/// On success, empty result is returned. On failure, an error is returned instead.
///
pub fn rewinddir(dirp: &mut DirectoryStream) -> Result<(), Error> {
    ::syslog::trace!("rewinddir(): dirp.fd={}", dirp.fd());

    // Drop the entries read ahead, which predate the rewind.
    dirp.clear();

    unistd::lseek(dirp.fd(), 0, SEEK_SET)?;

    Ok(())
}
